//! The host-side API that Planeweaver extensions are written against.
//!
//! # The boundary, in two crates
//!
//! A third-party extension is a WebAssembly module, and it is compiled
//! against [`pw_extension_sdk`], which has no host dependencies. This crate is
//! the **host** half: the in-process [`Extension`] trait, the context a host
//! gives an extension, and the error type. It re-exports the SDK's payload
//! types so a first-party extension written in Rust names one set of types,
//! not two.
//!
//! Keeping the halves separate is not tidiness. `pw-core` enables `uuid`'s
//! `v4`, and `uuid` refuses to build for `wasm32-unknown-unknown` without a
//! randomness source. A guest that depended on this crate would fail to build
//! for the target it exists to serve — which is exactly what happened before
//! the split.
//!
//! # Why the boundary is WebAssembly
//!
//! A Rust trait object cannot be passed across a `dylib` boundary: the
//! compiler makes no promise that two separately compiled copies of the same
//! crate agree on layout, so a plugin built against a different patch release
//! of the host's dependencies is undefined behaviour, not a link error. The
//! usual Rust plugin solution — `abi_stable` — fixes that by pinning a
//! versioned C ABI, at the cost of the plugin having to speak C.
//!
//! Planeweaver takes the other route: **extensions are WebAssembly modules**,
//! loaded by Wasmtime and reached only through the small, explicit ABI in
//! [`pw_extension_sdk`]. That buys three things at once:
//!
//! * a genuinely stable boundary, because the ABI is a handful of integers
//!   and byte buffers rather than Rust types,
//! * a sandbox, because a Wasmtime store can be given a fuel limit and a
//!   restricted set of host functions, so a misbehaving extension cannot
//!   read the user's files or wedge the app,
//! * one extension format for the desktop, the web and the server, since the
//!   same module runs in all three.
//!
//! First-party extensions that ship inside the app may use the in-process
//! [`Extension`] trait below instead; it is a superset of the Wasm ABI and
//! costs nothing extra to maintain.
//!
//! # What an extension may do
//!
//! The host hands extensions capabilities explicitly. An extension gets only
//! what its manifest asks for, and the host refuses anything it cannot
//! grant:
//!
//! | Capability | Grants |
//! |---|---|
//! | [`Capability::DataEvents`] | receive [`AppEvent`]s |
//! | [`Capability::RenderOverlay`] | contribute draw items to the projection |
//! | [`Capability::UiPanel`] | add a panel to the UI |
//! | [`Capability::Commands`] | register commands the user can invoke |
//! | [`Capability::Network`] | make HTTP requests, through a host broker |
//!
//! No extension can reach into the host's memory, spawn a thread, write a
//! file or open a socket on its own. Everything is a host function the host
//! chose to expose.

use pw_core::events::AppEvent;
use pw_core::hlc::Hlc;
use std::collections::BTreeMap;

pub use pw_extension_sdk::wasm_abi;
pub use pw_extension_sdk::{
    Capability, CommandDescriptor, Manifest, OverlayDescriptor, OverlayItem, PanelDescriptor,
    ABI_VERSION, API_VERSION,
};

/// What the host gives an extension to work with.
///
/// Implementations live in `pw-extension-host`; this trait is what an
/// in-process extension programs against. A Wasm guest reaches a subset of
/// it through host functions, which is why the guest SDK does not name this
/// trait at all.
pub trait ExtensionContext {
    /// Log a message. The host decides where it goes.
    fn log(&mut self, message: &str);

    /// Hand an event to the host, which re-emits it to other extensions and
    /// records it in the session log.
    fn emit(&mut self, event: AppEvent);

    /// The current time on the host's clock.
    fn now(&mut self) -> Hlc;

    /// Ask the host to make an outbound HTTP request.
    ///
    /// The host brokers the request, so the extension never holds a socket
    /// and the user can see which extensions talk to the network.
    fn http_get(&mut self, url: &str) -> Result<Vec<u8>, ExtensionError>;
}

/// An in-process extension.
///
/// Every call that can run extension-chosen code returns a [`Result`].
/// Before ABI version 2, `on_event` and `overlay` returned `()` and
/// `Option<_>`, so a Wasm trap, a fuel exhaustion or a malformed payload had
/// nowhere to go: the host could only log it and pretend the extension had
/// nothing to say. A failing extension is an expected event, not an
/// exceptional one, so it is reported to the caller that can disable it.
pub trait Extension: Send {
    /// The extension's manifest.
    fn manifest(&self) -> &Manifest;

    /// Called once when the extension is enabled.
    fn activate(&mut self, context: &mut dyn ExtensionContext) -> Result<(), ExtensionError>;

    /// Called once when the extension is disabled or the app shuts down.
    fn deactivate(&mut self);

    /// Called for every event the extension asked for.
    fn on_event(
        &mut self,
        event: &AppEvent,
        context: &mut dyn ExtensionContext,
    ) -> Result<(), ExtensionError>;

    /// Called when the projection is about to be drawn.
    ///
    /// `Ok(None)` means "nothing to draw"; an error means the extension
    /// failed and the host should stop trusting this overlay.
    fn overlay(&mut self) -> Result<Option<OverlayDescriptor>, ExtensionError>;

    /// The panels this extension contributes.
    ///
    /// Infallible because the Wasm ABI has no panel symbols yet: only
    /// in-process extensions can implement it, and when the ABI grows a
    /// panel call this becomes fallible together with it.
    fn panels(&mut self) -> Vec<PanelDescriptor> {
        Vec::new()
    }

    /// The commands this extension contributes.
    fn commands(&mut self) -> Vec<CommandDescriptor> {
        Vec::new()
    }
}

/// Something went wrong in an extension.
#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("extension does not export the required symbol `{0}`")]
    MissingExport(String),
    #[error("extension returned an invalid payload: {0}")]
    InvalidPayload(String),
    #[error("extension asked for a capability it was not granted: {0:?}")]
    CapabilityNotGranted(Capability),
    #[error(
        "extension `{extension}` speaks ABI version {guest}, but this host requires {host}{hint}"
    )]
    AbiMismatch {
        extension: String,
        guest: i32,
        host: u32,
        /// Extra explanation, empty when there is nothing useful to add.
        hint: String,
    },
    #[error("extension failed: {0}")]
    Failed(String),
    #[error("the extension exceeded its time budget")]
    Timeout,
    #[error("the extension exceeded its fuel budget")]
    OutOfFuel,
}

/// One extension's failure, with the id that produced it.
///
/// A batch call (dispatch an event, collect the overlays) does not abort when
/// one extension misbehaves: the host disables that extension and keeps
/// answering with the others. This is what the caller is told.
#[derive(Debug)]
pub struct ExtensionFailure {
    pub extension: String,
    pub error: ExtensionError,
}

/// The result of asking every extension for an overlay.
#[derive(Debug, Default)]
pub struct OverlayReport {
    pub overlays: Vec<OverlayDescriptor>,
    pub failures: Vec<ExtensionFailure>,
}

impl OverlayReport {
    /// Whether every extension that was asked answered cleanly.
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty()
    }
}

/// A registry of loaded extensions, keyed by extension id.
#[derive(Default)]
pub struct ExtensionRegistry {
    entries: BTreeMap<String, RegistryEntry>,
}

/// One registered extension.
pub struct RegistryEntry {
    pub manifest: Manifest,
    pub granted: Vec<Capability>,
    /// The implementation. For Wasm extensions this is a handle the host
    /// drives through the ABI.
    pub implementation: Box<dyn Extension>,
}

impl ExtensionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an extension, refusing it if it asks for more than it was
    /// granted.
    pub fn register(
        &mut self,
        manifest: Manifest,
        granted: Vec<Capability>,
        implementation: Box<dyn Extension>,
    ) -> Result<(), ExtensionError> {
        for capability in &manifest.capabilities {
            if !granted.contains(capability) {
                return Err(ExtensionError::CapabilityNotGranted(*capability));
            }
        }
        self.entries.insert(
            manifest.id.clone(),
            RegistryEntry {
                manifest,
                granted,
                implementation,
            },
        );
        Ok(())
    }

    /// Every registered extension.
    pub fn entries(&self) -> impl Iterator<Item = &RegistryEntry> {
        self.entries.values()
    }

    /// Whether an extension with this id is loaded.
    pub fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    /// Deliver an event to every extension that asked for data events.
    ///
    /// Returns the extensions that failed, so the caller can disable them.
    pub fn dispatch_event(
        &mut self,
        event: &AppEvent,
        context: &mut dyn ExtensionContext,
    ) -> Vec<ExtensionFailure> {
        let mut failures = Vec::new();
        for (id, entry) in self.entries.iter_mut() {
            if !entry.granted.contains(&Capability::DataEvents) {
                continue;
            }
            if let Err(error) = entry.implementation.on_event(event, context) {
                failures.push(ExtensionFailure {
                    extension: id.clone(),
                    error,
                });
            }
        }
        failures
    }

    /// Collect the overlays of every extension that may render.
    pub fn collect_overlays(&mut self) -> OverlayReport {
        let mut report = OverlayReport::default();
        for (id, entry) in self.entries.iter_mut() {
            if !entry.granted.contains(&Capability::RenderOverlay) {
                continue;
            }
            match entry.implementation.overlay() {
                Ok(Some(overlay)) => report.overlays.push(overlay),
                Ok(None) => {}
                Err(error) => report.failures.push(ExtensionFailure {
                    extension: id.clone(),
                    error,
                }),
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(api_version: &str) -> Manifest {
        Manifest {
            id: "com.example.test".into(),
            name: "Test".into(),
            version: "1.0.0".into(),
            api_version: api_version.into(),
            capabilities: vec![Capability::DataEvents],
            entry: "test.wasm".into(),
            description: String::new(),
        }
    }

    #[test]
    fn a_different_major_api_version_is_incompatible() {
        assert!(manifest("1.0").is_compatible());
        assert!(manifest("1.9").is_compatible());
        assert!(!manifest("2.0").is_compatible());
        assert!(!manifest("0.9").is_compatible());
    }
}
