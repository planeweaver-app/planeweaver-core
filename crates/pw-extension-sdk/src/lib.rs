//! The guest side of the Planeweaver extension ABI.
//!
//! A WebAssembly extension depends on **this** crate and on nothing else from
//! the host. It contains the payload types, the wire contract and the
//! exported symbols, and it has no dependency on `pw-core`, `uuid`, a clock,
//! a store or a GPU. That matters in practice: `pw-core` enables `uuid`'s
//! `v4`, and `uuid` refuses to build for `wasm32-unknown-unknown` without a
//! randomness source, so a guest SDK that reached the host's domain model
//! could not be built for the target it exists to serve.
//!
//! # The shape of a guest
//!
//! ```ignore
//! use pw_extension_sdk::{Guest, OverlayDescriptor, ABI_VERSION};
//!
//! struct MyExtension;
//!
//! impl Guest for MyExtension {
//!     fn manifest_json(&self) -> &'static str { include_str!("../manifest.json") }
//!     fn overlay_json(&mut self) -> Option<String> {
//!         serde_json::to_string(&OverlayDescriptor { /* ... */ }).ok()
//!     }
//! }
//!
//! pw_extension_sdk::export_guest!(MyExtension, MyExtension);
//! ```
//!
//! The macro emits the exports the host requires. A guest that writes them by
//! hand is still a valid module; the macro exists so the symbol names and the
//! buffer protocol cannot drift between the two sides.
//!
//! # Two version numbers
//!
//! * [`API_VERSION`] is the *payload* version, carried in `manifest.json` as
//!   `api_version`. The host refuses a different major version.
//! * [`ABI_VERSION`] is the *wire* version, returned by the guest's
//!   `pw_abi_version` export. The host requires an exact match because the
//!   calling convention changed between 1 and 2.
//!
//! Version 1 is the aspirational ABI described in ADR 0006: `pw_manifest`
//! and `pw_overlay` return a length with no pointer, so no host can read the
//! bytes. Version 2 is the first ABI a host can actually drive. A version 1
//! module is reported, not guessed at.
//!
//! # Wire format
//!
//! All payloads are UTF-8 JSON with no NUL terminator. Every pointer and
//! length is a 32-bit linear-memory address or byte count; guest memory is
//! `wasm32` linear memory. A negative return is an error.
//!
//! ## Guest exports
//!
//! | Symbol | Wasm signature | Meaning |
//! |---|---|---|
//! | `memory` | memory | the guest's linear memory |
//! | `pw_abi_version` | `() -> i32` | [`ABI_VERSION`], exactly |
//! | `pw_alloc` | `(len: i32) -> i32` | allocate `len` bytes; `0` on failure |
//! | `pw_free` | `(ptr: i32, len: i32)` | release a block from `pw_alloc` |
//! | `pw_manifest_write` | `(ptr: i32, cap: i32) -> i32` | the manifest JSON |
//! | `pw_activate` | `() -> i32` | activate; `0` is success |
//! | `pw_deactivate` | `() -> i32` | deactivate; the result is logged |
//! | `pw_on_event` | `(ptr: i32, len: i32) -> i32` | one `AppEvent` as JSON |
//! | `pw_overlay_write` | `(ptr: i32, cap: i32) -> i32` | the overlay JSON |
//!
//! ## Buffer protocol
//!
//! `pw_manifest_write` and `pw_overlay_write` answer with the number of bytes
//! the payload needs. They write those bytes only when `ptr != 0` and
//! `cap >= length`. The host therefore calls each function twice:
//!
//! 1. with `(0, 0)` to learn the length, rejecting anything over
//!    [`MAX_MANIFEST_BYTES`] or [`MAX_OVERLAY_BYTES`];
//! 2. with a buffer obtained from `pw_alloc`, then writes the payload and
//!    checks that the second answer equals the first.
//!
//! A zero-length answer means "nothing to draw" for `pw_overlay_write`; it is
//! an error for `pw_manifest_write`, because a manifest is never empty. The
//! host frees a buffer it allocated through `pw_alloc` with `pw_free` after
//! the write. The guest does not free it.
//!
//! ## Negative statuses
//!
//! | Constant | Value | Meaning |
//! |---|---|---|
//! | [`STATUS_INVALID_ARGUMENT`] | `-1` | bad pointer, length or state |
//! | [`STATUS_SERIALIZE`] | `-2` | the guest could not produce its JSON |
//! | [`STATUS_TOO_LARGE`] | `-3` | the payload does not fit a `i32` length |
//! | [`STATUS_NO_MEMORY`] | `-4` | `pw_alloc` could not allocate |
//!
//! ## Host exports
//!
//! Version 2 exports exactly one host function, in the import module
//! `"host"`:
//!
//! | Symbol | Wasm signature | Meaning |
//! |---|---|---|
//! | `host_log` | `(ptr: i32, len: i32)` | log one UTF-8 message |
//!
//! `host_emit_event`, `host_now`, `host_http_get` and the host buffer reads
//! from ADR 0006 belong to the next stage; they are not exported yet, so a
//! guest that imports them fails to instantiate with a missing-import error
//! instead of silently getting a stub.

use serde::{Deserialize, Serialize};

/// The version of the extension *payload* schema (the manifest's
/// `api_version`).
pub const API_VERSION: &str = "1.0";

/// The version of the *wire* ABI, returned by `pw_abi_version`.
///
/// The host requires this exact value. It is separate from [`API_VERSION`]
/// because the calling convention and the payload schema can move
/// independently.
pub const ABI_VERSION: u32 = 2;

/// The largest manifest JSON the host will request from a guest.
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// The largest overlay JSON the host will request from a guest.
pub const MAX_OVERLAY_BYTES: usize = 4 * 1024 * 1024;

/// The largest event JSON the host will hand to a guest.
pub const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// `pw_alloc` could not allocate.
pub const STATUS_NO_MEMORY: i32 = -4;
/// The payload does not fit in a 32-bit length.
pub const STATUS_TOO_LARGE: i32 = -3;
/// The guest could not produce valid JSON.
pub const STATUS_SERIALIZE: i32 = -2;
/// A pointer, length or state argument was invalid.
pub const STATUS_INVALID_ARGUMENT: i32 = -1;

/// What an extension asks the host for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Receive data events.
    DataEvents,
    /// Contribute overlay draw items to the projection.
    RenderOverlay,
    /// Add a panel to the application UI.
    UiPanel,
    /// Register user-invocable commands.
    Commands,
    /// Make outbound HTTP requests, brokered by the host.
    Network,
}

impl Capability {
    /// Whether granting this capability can reach the network or the
    /// filesystem. The UI uses this to ask the user first.
    pub fn is_privileged(&self) -> bool {
        matches!(self, Capability::Network)
    }
}

/// An extension's manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Globally unique id, e.g. `"com.example.encounter-timer"`.
    pub id: String,
    /// Name shown in the extensions list.
    pub name: String,
    /// The extension's own version.
    pub version: String,
    /// The version of the extension API it was built against.
    pub api_version: String,
    /// What the extension wants.
    pub capabilities: Vec<Capability>,
    /// Where to find the extension module, relative to the manifest.
    pub entry: String,
    /// Optional description shown in the UI.
    #[serde(default)]
    pub description: String,
}

impl Manifest {
    /// Whether the host can load this extension.
    pub fn is_compatible(&self) -> bool {
        let (major, _) = split_version(&self.api_version);
        let (host_major, _) = split_version(API_VERSION);
        major == host_major
    }
}

fn split_version(version: &str) -> (u32, u32) {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    (major, minor)
}

/// A panel an extension contributes to the UI.
///
/// The host owns the layout; the extension only describes what to draw. This
/// keeps extensions from breaking the layout, which is the usual failure mode
/// of plugin UIs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelDescriptor {
    /// Identifier the host uses to keep the panel's state between frames.
    pub id: String,
    /// Title shown on the panel.
    pub title: String,
    /// Preferred width in logical pixels.
    #[serde(default = "default_panel_width")]
    pub width: f32,
    /// Sort key; lower comes first.
    #[serde(default)]
    pub order: i32,
}

fn default_panel_width() -> f32 {
    280.0
}

/// An overlay an extension contributes to the projection.
///
/// Overlays are drawn by the same pipeline as the map, in map-image space,
/// so they pan and zoom with the map and can be handed to a TV the same way
/// the map is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayDescriptor {
    pub id: String,
    /// Draw items in map-image pixel space.
    pub items: Vec<OverlayItem>,
}

/// A single overlay draw item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OverlayItem {
    /// A circle.
    Circle {
        center: [f32; 2],
        radius: f32,
        color: [f32; 4],
    },
    /// A line.
    Line {
        from: [f32; 2],
        to: [f32; 2],
        width: f32,
        color: [f32; 4],
    },
    /// A rectangle.
    Rect {
        origin: [f32; 2],
        size: [f32; 2],
        color: [f32; 4],
    },
    /// A text run.
    Text {
        origin: [f32; 2],
        text: String,
        size: f32,
        color: [f32; 4],
    },
}

/// A command an extension registers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandDescriptor {
    pub id: String,
    pub title: String,
    /// Optional keyboard shortcut, in the host's own notation.
    #[serde(default)]
    pub shortcut: Option<String>,
}

/// The guest symbols the host looks for, as constants.
pub mod wasm_abi {
    /// The guest symbols the host requires in ABI version 2.
    pub const GUEST_ABI_VERSION: &str = "pw_abi_version";
    pub const GUEST_ALLOC: &str = "pw_alloc";
    pub const GUEST_FREE: &str = "pw_free";
    pub const GUEST_MANIFEST_WRITE: &str = "pw_manifest_write";
    pub const GUEST_ACTIVATE: &str = "pw_activate";
    pub const GUEST_DEACTIVATE: &str = "pw_deactivate";
    pub const GUEST_ON_EVENT: &str = "pw_on_event";
    pub const GUEST_OVERLAY_WRITE: &str = "pw_overlay_write";
    pub const GUEST_MEMORY: &str = "memory";

    /// The host symbol a guest may import.
    pub const HOST_LOG: &str = "host_log";
    /// The import module every host symbol lives in.
    pub const HOST_MODULE: &str = "host";

    /// Every guest symbol version 2 requires.
    pub const REQUIRED_GUEST_EXPORTS: &[&str] = &[
        GUEST_ABI_VERSION,
        GUEST_ALLOC,
        GUEST_FREE,
        GUEST_MANIFEST_WRITE,
        GUEST_ACTIVATE,
        GUEST_DEACTIVATE,
        GUEST_ON_EVENT,
        GUEST_OVERLAY_WRITE,
    ];

    /// The symbols version 1 used and version 2 replaces.
    ///
    /// Kept as constants so an error message can explain what happened to a
    /// module built against the old document.
    pub const V1_GUEST_MANIFEST: &str = "pw_manifest";
    pub const V1_GUEST_OVERLAY: &str = "pw_overlay";
}

/// The trait a Wasm guest implements.
///
/// The macro [`export_guest!`] turns one implementation into the module's
/// exports. The methods return the same status integers the wire uses; `0`
/// means success.
pub trait Guest {
    /// The manifest JSON, byte-for-byte what `manifest.json` contains.
    ///
    /// The host compares the two and refuses a module whose manifest
    /// disagrees with the file it was loaded from.
    fn manifest_json(&self) -> &'static str;

    /// Called once when the host enables the extension.
    fn activate(&mut self) -> i32 {
        0
    }

    /// Called once when the host disables the extension.
    fn deactivate(&mut self) -> i32 {
        0
    }

    /// Called for each event the extension asked for, as `AppEvent` JSON.
    fn on_event(&mut self, _event_json: &[u8]) -> i32 {
        0
    }

    /// The overlay JSON, or `None` for "nothing to draw".
    fn overlay_json(&mut self) -> Option<String> {
        None
    }
}

/// Log one message through the host, from a guest.
///
/// Outside `wasm32` this is a no-op so a guest crate's own tests can call it.
#[cfg(target_arch = "wasm32")]
pub fn log(message: &str) {
    #[link(wasm_import_module = "host")]
    extern "C" {
        fn host_log(ptr: i32, len: i32);
    }
    if message.len() <= i32::MAX as usize {
        // SAFETY: the host promises the slice stays valid for the call and
        // only reads it; it is this module's own memory.
        unsafe { host_log(message.as_ptr() as i32, message.len() as i32) }
    }
}

/// Log one message through the host, from a guest.
#[cfg(not(target_arch = "wasm32"))]
pub fn log(_message: &str) {}

// ---------------------------------------------------------------------------
// Runtime helpers used by `export_guest!`. They are public because the macro
// expands in the guest crate, and hidden from the documentation because they
// are not part of the contract a guest author should call.
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn __rt_write(ptr: usize, cap: usize, bytes: &[u8]) -> i32 {
    let Ok(len) = i32::try_from(bytes.len()) else {
        return STATUS_TOO_LARGE;
    };
    if ptr == 0 || cap == 0 || cap < len as usize {
        return len;
    }
    // SAFETY: the host promises that `ptr` points to at least `cap` writable
    // bytes in this module's memory, and `len <= cap`. Only the guest's own
    // allocator produced the pointer.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
    }
    len
}

#[doc(hidden)]
pub fn __rt_alloc(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let layout = match std::alloc::Layout::from_size_align(len, 1) {
        Ok(layout) => layout,
        Err(_) => return 0,
    };
    // SAFETY: `layout` has a non-zero size, which `alloc` requires.
    let ptr = unsafe { std::alloc::alloc(layout) };
    if ptr.is_null() {
        0
    } else {
        ptr as usize
    }
}

#[doc(hidden)]
pub fn __rt_free(ptr: usize, len: usize) {
    if ptr == 0 || len == 0 {
        return;
    }
    let Ok(layout) = std::alloc::Layout::from_size_align(len, 1) else {
        return;
    };
    // SAFETY: `ptr` came from `__rt_alloc` with the same length, and the host
    // calls this exactly once per allocation.
    unsafe { std::alloc::dealloc(ptr as *mut u8, layout) };
}

/// Emit the ABI version 2 exports for a [`Guest`] implementation.
///
/// `$ty` is the implementing type and `$init` an expression that constructs
/// it. The guest is constructed lazily on first use and kept for the life of
/// the module, so activation state survives between calls.
///
/// ```ignore
/// pw_extension_sdk::export_guest!(MyExtension, MyExtension::default());
/// ```
#[macro_export]
macro_rules! export_guest {
    ($ty:ty, $init:expr) => {
        static __PW_GUEST: ::std::sync::Mutex<::core::option::Option<$ty>> =
            ::std::sync::Mutex::new(::core::option::Option::None);

        fn __pw_guest() -> ::std::sync::MutexGuard<'static, ::core::option::Option<$ty>> {
            let mut guard = match __PW_GUEST.lock() {
                ::core::result::Result::Ok(guard) => guard,
                // A guest panic poisons the mutex. The module has already
                // trapped; the next call must still answer instead of
                // panicking the host.
                ::core::result::Result::Err(poisoned) => poisoned.into_inner(),
            };
            if guard.is_none() {
                *guard = ::core::option::Option::Some($init);
            }
            guard
        }

        #[no_mangle]
        pub extern "C" fn pw_abi_version() -> i32 {
            $crate::ABI_VERSION as i32
        }

        #[no_mangle]
        pub extern "C" fn pw_alloc(len: usize) -> usize {
            $crate::__rt_alloc(len)
        }

        #[no_mangle]
        pub extern "C" fn pw_free(ptr: usize, len: usize) {
            $crate::__rt_free(ptr, len)
        }

        #[no_mangle]
        pub extern "C" fn pw_manifest_write(ptr: usize, cap: usize) -> i32 {
            let guard = __pw_guest();
            match guard.as_ref() {
                ::core::option::Option::Some(guest) => {
                    $crate::__rt_write(ptr, cap, guest.manifest_json().as_bytes())
                }
                ::core::option::Option::None => $crate::STATUS_INVALID_ARGUMENT,
            }
        }

        #[no_mangle]
        pub extern "C" fn pw_activate() -> i32 {
            match __pw_guest().as_mut() {
                ::core::option::Option::Some(guest) => guest.activate(),
                ::core::option::Option::None => $crate::STATUS_INVALID_ARGUMENT,
            }
        }

        #[no_mangle]
        pub extern "C" fn pw_deactivate() -> i32 {
            match __pw_guest().as_mut() {
                ::core::option::Option::Some(guest) => guest.deactivate(),
                ::core::option::Option::None => $crate::STATUS_INVALID_ARGUMENT,
            }
        }

        #[no_mangle]
        pub extern "C" fn pw_on_event(ptr: usize, len: usize) -> i32 {
            // SAFETY: the host writes `len` bytes at `ptr` before the call and
            // keeps them valid for its duration. A zero-length event is an
            // empty slice, not a null-pointer slice.
            let event: &[u8] = if len == 0 {
                &[]
            } else {
                unsafe { ::core::slice::from_raw_parts(ptr as *const u8, len as usize) }
            };
            match __pw_guest().as_mut() {
                ::core::option::Option::Some(guest) => guest.on_event(event),
                ::core::option::Option::None => $crate::STATUS_INVALID_ARGUMENT,
            }
        }

        #[no_mangle]
        pub extern "C" fn pw_overlay_write(ptr: usize, cap: usize) -> i32 {
            let json = match __pw_guest().as_mut() {
                ::core::option::Option::Some(guest) => guest.overlay_json(),
                ::core::option::Option::None => return $crate::STATUS_INVALID_ARGUMENT,
            };
            match json {
                ::core::option::Option::Some(json) => $crate::__rt_write(ptr, cap, json.as_bytes()),
                ::core::option::Option::None => 0,
            }
        }
    };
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

    #[test]
    fn network_is_the_only_privileged_capability() {
        assert!(Capability::Network.is_privileged());
        assert!(!Capability::UiPanel.is_privileged());
        assert!(!Capability::RenderOverlay.is_privileged());
    }

    #[test]
    fn the_wire_version_is_pinned() {
        assert_eq!(ABI_VERSION, 2);
        assert_eq!(API_VERSION, "1.0");
    }

    #[test]
    fn the_buffer_protocol_reports_length_before_writing() {
        let bytes = b"hello";
        assert_eq!(__rt_write(0, 0, bytes), 5);
        let mut buffer = [0u8; 5];
        assert_eq!(__rt_write(buffer.as_mut_ptr() as usize, 5, bytes), 5);
        assert_eq!(&buffer, bytes);
        // A short buffer still answers what it needs, and writes nothing.
        let mut short = [0u8; 2];
        assert_eq!(__rt_write(short.as_mut_ptr() as usize, 2, bytes), 5);
        assert_eq!(&short, &[0, 0]);
    }

    #[test]
    fn the_allocator_round_trips() {
        let ptr = __rt_alloc(16);
        assert_ne!(ptr, 0);
        __rt_free(ptr, 16);
    }
}
