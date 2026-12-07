//! Loads and supervises Planeweaver extensions.
//!
//! The host owns the lifecycle: it finds extension directories, reads and
//! validates their manifest, instantiates the module, decides which
//! capabilities to grant, and keeps the extension alive for as long as the
//! user has it enabled.
//!
//! # Loading
//!
//! [`ExtensionHost::load`] is the real entry point:
//!
//! 1. read `manifest.json` from the extension's directory and parse it;
//! 2. refuse an incompatible `api_version`, an entry that escapes the
//!    directory, a missing module or a duplicate id;
//! 3. instantiate the module in a Wasmtime store ([`WasmExtension`], behind
//!    the `wasm` feature);
//! 4. check `pw_abi_version`, then read the guest's own manifest through the
//!    buffer ABI and refuse it if it disagrees with the file.
//!
//! The manifest is read by the host *before* any guest code runs, so the user
//! can see what an extension asks for before it gets a store. The guest
//! manifest is checked afterwards so a module cannot claim one thing in its
//! file and do another.
//!
//! # Sandboxing
//!
//! A Wasm extension runs in a Wasmtime store with:
//!
//! * a **fuel limit** per call, so an infinite loop always ends in a trap
//!   reported as [`ExtensionError::OutOfFuel`] instead of a hang,
//! * a **linear-memory limit**, so a grow loop cannot exhaust the machine,
//! * only the host functions the ABI defines (`host_log` in version 2), with
//!   no ambient access to the filesystem, the network or the clock,
//! * every pointer and length the guest returns checked before it is used,
//!   and every payload size capped before it is allocated.
//!
//! The host never `panic!`s on an extension's behalf: a trap, an out-of-fuel
//! loop, a missing export or malformed JSON becomes an [`ExtensionError`],
//! the extension is marked [`ExtensionState::Failed`] with a reason, and the
//! application carries on.
//!
//! # The `wasm` feature
//!
//! Wasmtime is optional and off by default. Without it, `load` validates the
//! manifest and then returns a clear error saying this build has no loader.
//! The desktop asks for it with its own `wasm-extensions` feature.

use pw_extension_api::{
    Capability, Extension, ExtensionContext, ExtensionError, ExtensionFailure, Manifest,
    OverlayDescriptor,
};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[cfg(feature = "wasm")]
mod wasm;

#[cfg(feature = "wasm")]
pub use wasm::WasmExtension;

/// The largest `manifest.json` file the host will read, in bytes.
pub const MAX_MANIFEST_FILE_BYTES: u64 = 256 * 1024;

/// The largest module file the host will load, in bytes.
pub const MAX_MODULE_BYTES: u64 = 32 * 1024 * 1024;

/// How an extension is stored on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionSource {
    /// The directory the extension was found in.
    pub directory: PathBuf,
    /// The module file.
    pub module: PathBuf,
}

/// The host's view of an extension's lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionState {
    /// Found and loaded, but not enabled.
    Disabled,
    /// Enabled and running.
    Enabled,
    /// Failed to load or crashed; the reason is shown in the UI.
    Failed,
}

/// One directory's outcome from [`ExtensionHost::load_all`].
#[derive(Debug)]
pub struct LoadReport {
    /// The directory the load was attempted from.
    pub directory: PathBuf,
    /// The manifest on success, the reason on failure.
    pub result: Result<Manifest, ExtensionError>,
}

/// The supervisor.
pub struct ExtensionHost {
    /// Where extensions are looked for.
    pub directory: PathBuf,
    /// Loaded extensions, by id.
    loaded: BTreeMap<String, HostEntry>,
}

/// One extension the host knows about.
pub struct HostEntry {
    pub manifest: Manifest,
    pub state: ExtensionState,
    pub implementation: Box<dyn Extension>,
    /// The last error, if the extension failed.
    pub last_error: Option<String>,
}

impl ExtensionHost {
    /// A host that looks in `directory`.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            loaded: BTreeMap::new(),
        }
    }

    /// Load one extension directory.
    ///
    /// The manifest is always read and validated. With the `wasm` feature the
    /// module is then instantiated and its own manifest checked; without it,
    /// this returns an error that says the build has no loader.
    ///
    /// Loading does not activate the extension: [`load`](Self::load) leaves
    /// it [`ExtensionState::Disabled`], and [`enable`](Self::enable) calls
    /// `pw_activate` once the user has approved its capabilities.
    pub fn load(&mut self, directory: impl AsRef<Path>) -> Result<Manifest, ExtensionError> {
        let directory = directory.as_ref();
        let (manifest, module) = read_manifest(directory)?;
        if self.loaded.contains_key(&manifest.id) {
            return Err(ExtensionError::Failed(format!(
                "an extension with the id `{}` is already loaded",
                manifest.id
            )));
        }
        let implementation = self.instantiate(&manifest, &module)?;
        let id = manifest.id.clone();
        self.loaded.insert(
            id,
            HostEntry {
                manifest: manifest.clone(),
                state: ExtensionState::Disabled,
                implementation,
                last_error: None,
            },
        );
        Ok(manifest)
    }

    fn instantiate(
        &self,
        manifest: &Manifest,
        module: &Path,
    ) -> Result<Box<dyn Extension>, ExtensionError> {
        #[cfg(feature = "wasm")]
        {
            Ok(Box::new(WasmExtension::load(manifest, module)?))
        }
        #[cfg(not(feature = "wasm"))]
        {
            let _ = module;
            Err(ExtensionError::Failed(format!(
                "this build has no Wasm loader, so extension `{}` cannot be instantiated; \
                 rebuild with `--features wasm` (or `wasm-extensions` on the desktop)",
                manifest.id
            )))
        }
    }

    /// Load every extension directory under [`directory`](Self::directory).
    ///
    /// A directory that fails does not stop the others: each outcome is
    /// returned, and the host keeps answering with whatever loaded.
    pub fn load_all(&mut self) -> Vec<LoadReport> {
        let directories = Self::discover(&self.directory);
        directories
            .into_iter()
            .map(|directory| {
                let result = self.load(&directory);
                LoadReport { directory, result }
            })
            .collect()
    }

    /// Register an in-process extension. The host checks the manifest before
    /// accepting it, so an incompatible extension is rejected rather than
    /// crashing at its first call.
    pub fn register(
        &mut self,
        manifest: Manifest,
        implementation: Box<dyn Extension>,
    ) -> Result<(), ExtensionError> {
        if !manifest.is_compatible() {
            return Err(ExtensionError::Failed(format!(
                "extension {} targets API version {}, but this host speaks {}",
                manifest.id,
                manifest.api_version,
                pw_extension_api::API_VERSION
            )));
        }
        self.loaded.insert(
            manifest.id.clone(),
            HostEntry {
                manifest,
                state: ExtensionState::Disabled,
                implementation,
                last_error: None,
            },
        );
        Ok(())
    }

    /// The extensions that are currently enabled.
    pub fn enabled(&self) -> Vec<&Manifest> {
        self.loaded
            .values()
            .filter(|entry| entry.state == ExtensionState::Enabled)
            .map(|entry| &entry.manifest)
            .collect()
    }

    /// Every extension the host knows about, loaded or failed.
    pub fn entries(&self) -> impl Iterator<Item = (&Manifest, ExtensionState, Option<&str>)> {
        self.loaded
            .values()
            .map(|entry| (&entry.manifest, entry.state, entry.last_error.as_deref()))
    }

    /// The last error an extension produced, if any.
    pub fn last_error(&self, id: &str) -> Option<&str> {
        self.loaded.get(id)?.last_error.as_deref()
    }

    /// Enable an extension, granting it the capabilities the user approved.
    pub fn enable(
        &mut self,
        id: &str,
        granted: Vec<Capability>,
        context: &mut dyn ExtensionContext,
    ) -> Result<(), ExtensionError> {
        let entry = self
            .loaded
            .get_mut(id)
            .ok_or_else(|| ExtensionError::Failed(format!("no extension with id {id}")))?;

        for capability in &entry.manifest.capabilities {
            if !granted.contains(capability) {
                let error = ExtensionError::CapabilityNotGranted(*capability);
                entry.state = ExtensionState::Failed;
                entry.last_error = Some(format!("capability {capability:?} was refused"));
                return Err(error);
            }
        }

        match entry.implementation.activate(context) {
            Ok(()) => {
                entry.state = ExtensionState::Enabled;
                entry.last_error = None;
                Ok(())
            }
            Err(error) => {
                entry.state = ExtensionState::Failed;
                entry.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Disable an extension and let it clean up.
    pub fn disable(&mut self, id: &str) {
        if let Some(entry) = self.loaded.get_mut(id) {
            entry.implementation.deactivate();
            entry.state = ExtensionState::Disabled;
        }
    }

    /// Disable everything, which is what happens at shutdown.
    pub fn disable_all(&mut self) {
        for entry in self.loaded.values_mut() {
            if entry.state == ExtensionState::Enabled {
                entry.implementation.deactivate();
                entry.state = ExtensionState::Disabled;
            }
        }
    }

    /// Ask one extension for its overlay.
    ///
    /// A failure is recorded on the entry and returned to the caller; the
    /// host does not panic and keeps the other extensions working.
    pub fn overlay(&mut self, id: &str) -> Result<Option<OverlayDescriptor>, ExtensionError> {
        let entry = self
            .loaded
            .get_mut(id)
            .ok_or_else(|| ExtensionError::Failed(format!("no extension with id {id}")))?;
        match entry.implementation.overlay() {
            Ok(overlay) => Ok(overlay),
            Err(error) => {
                entry.state = ExtensionState::Failed;
                entry.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Deliver an event to every enabled extension that asked for data
    /// events, returning the ones that failed.
    pub fn dispatch_event(
        &mut self,
        event: &pw_core::events::AppEvent,
        context: &mut dyn ExtensionContext,
    ) -> Vec<ExtensionFailure> {
        let mut failures = Vec::new();
        for (id, entry) in self.loaded.iter_mut() {
            if entry.state != ExtensionState::Enabled
                || !entry
                    .manifest
                    .capabilities
                    .contains(&Capability::DataEvents)
            {
                continue;
            }
            if let Err(error) = entry.implementation.on_event(event, context) {
                entry.state = ExtensionState::Failed;
                entry.last_error = Some(error.to_string());
                failures.push(ExtensionFailure {
                    extension: id.clone(),
                    error,
                });
            }
        }
        failures
    }

    /// Find extension directories in `directory`.
    ///
    /// A module is a `.wasm` file named by a `manifest.json` in the same
    /// directory. The manifest is read by the host rather than by the module,
    /// so the user can see what an extension asks for before any of it runs.
    pub fn discover(directory: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return Vec::new();
        };
        let mut found: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter(|path| path.join("manifest.json").is_file())
            .collect();
        found.sort();
        found
    }
}

/// Read and validate a manifest, then resolve its module inside `directory`.
fn read_manifest(directory: &Path) -> Result<(Manifest, PathBuf), ExtensionError> {
    let path = directory.join("manifest.json");
    let metadata = std::fs::metadata(&path).map_err(|error| {
        ExtensionError::Failed(format!("cannot read {}: {error}", path.display()))
    })?;
    if !metadata.is_file() {
        return Err(ExtensionError::Failed(format!(
            "{} is not a file",
            path.display()
        )));
    }
    if metadata.len() > MAX_MANIFEST_FILE_BYTES {
        return Err(ExtensionError::InvalidPayload(format!(
            "{} is {} bytes; the manifest limit is {} bytes",
            path.display(),
            metadata.len(),
            MAX_MANIFEST_FILE_BYTES
        )));
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        ExtensionError::Failed(format!("cannot read {}: {error}", path.display()))
    })?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|error| {
        ExtensionError::InvalidPayload(format!(
            "{} is not a valid manifest: {error}",
            path.display()
        ))
    })?;
    validate_manifest(&manifest)?;
    let module = resolve_entry(directory, &manifest.entry)?;
    Ok((manifest, module))
}

fn validate_manifest(manifest: &Manifest) -> Result<(), ExtensionError> {
    if manifest.id.trim().is_empty() {
        return Err(ExtensionError::InvalidPayload(
            "the manifest has an empty `id`".into(),
        ));
    }
    if manifest.name.trim().is_empty() {
        return Err(ExtensionError::InvalidPayload(format!(
            "extension `{}` has an empty `name`",
            manifest.id
        )));
    }
    if manifest.version.trim().is_empty() {
        return Err(ExtensionError::InvalidPayload(format!(
            "extension `{}` has an empty `version`",
            manifest.id
        )));
    }
    if !manifest.is_compatible() {
        return Err(ExtensionError::Failed(format!(
            "extension {} targets API version {}, but this host speaks {}",
            manifest.id,
            manifest.api_version,
            pw_extension_api::API_VERSION
        )));
    }
    Ok(())
}

/// Turn `entry` into a module path that cannot escape the extension
/// directory.
fn resolve_entry(directory: &Path, entry: &str) -> Result<PathBuf, ExtensionError> {
    let entry_path = Path::new(entry);
    if entry.trim().is_empty() {
        return Err(ExtensionError::InvalidPayload(
            "the manifest has an empty `entry`".into(),
        ));
    }
    let mut components = entry_path.components();
    let only = components.next();
    if components.next().is_some()
        || !matches!(only, Some(Component::Normal(_)))
        || entry_path.is_absolute()
    {
        return Err(ExtensionError::InvalidPayload(format!(
            "the manifest entry `{entry}` must be one file name in the extension's directory"
        )));
    }
    let is_wasm = entry_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("wasm"));
    if !is_wasm {
        return Err(ExtensionError::InvalidPayload(format!(
            "the manifest entry `{entry}` is not a .wasm module"
        )));
    }

    let module = directory.join(entry_path);
    let metadata = std::fs::metadata(&module).map_err(|error| {
        ExtensionError::Failed(format!("cannot read module {}: {error}", module.display()))
    })?;
    if !metadata.is_file() {
        return Err(ExtensionError::Failed(format!(
            "{} is not a file",
            module.display()
        )));
    }
    if metadata.len() > MAX_MODULE_BYTES {
        return Err(ExtensionError::Failed(format!(
            "{} is {} bytes; the module limit is {} bytes",
            module.display(),
            metadata.len(),
            MAX_MODULE_BYTES
        )));
    }

    // A symlink inside the directory can still point outside it. Compare the
    // canonical paths so the module that runs is the file the manifest names.
    let directory = std::fs::canonicalize(directory).map_err(|error| {
        ExtensionError::Failed(format!("cannot resolve {}: {error}", directory.display()))
    })?;
    let module = std::fs::canonicalize(&module).map_err(|error| {
        ExtensionError::Failed(format!("cannot resolve {}: {error}", module.display()))
    })?;
    if !module.starts_with(&directory) {
        return Err(ExtensionError::Failed(format!(
            "module {} resolves outside the extension directory {}",
            module.display(),
            directory.display()
        )));
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::events::AppEvent;
    use pw_extension_api::ExtensionContext;

    struct NoopContext;

    impl ExtensionContext for NoopContext {
        fn log(&mut self, _message: &str) {}
        fn emit(&mut self, _event: AppEvent) {}
        fn now(&mut self) -> pw_core::hlc::Hlc {
            pw_core::hlc::Hlc::ZERO
        }
        fn http_get(&mut self, _url: &str) -> Result<Vec<u8>, ExtensionError> {
            Err(ExtensionError::Failed("no network".into()))
        }
    }

    struct TestExtension {
        manifest: Manifest,
    }

    impl Extension for TestExtension {
        fn manifest(&self) -> &Manifest {
            &self.manifest
        }
        fn activate(&mut self, _context: &mut dyn ExtensionContext) -> Result<(), ExtensionError> {
            Ok(())
        }
        fn deactivate(&mut self) {}
        fn on_event(
            &mut self,
            _event: &AppEvent,
            _context: &mut dyn ExtensionContext,
        ) -> Result<(), ExtensionError> {
            Ok(())
        }
        fn overlay(
            &mut self,
        ) -> Result<Option<pw_extension_api::OverlayDescriptor>, ExtensionError> {
            Ok(None)
        }
    }

    fn manifest(id: &str, api_version: &str, capabilities: Vec<Capability>) -> Manifest {
        Manifest {
            id: id.into(),
            name: id.into(),
            version: "1.0.0".into(),
            api_version: api_version.into(),
            capabilities,
            entry: "module.wasm".into(),
            description: String::new(),
        }
    }

    /// Write a manifest and, optionally, a dummy module into a fresh
    /// directory under `temp`.
    fn extension_dir(temp: &tempfile::TempDir, manifest: &str, module: bool) -> PathBuf {
        let directory = temp.path().join("ext");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("manifest.json"), manifest).unwrap();
        if module {
            std::fs::write(directory.join("module.wasm"), b"\0asm").unwrap();
        }
        directory
    }

    fn valid_manifest(api_version: &str, entry: &str) -> String {
        format!(
            r#"{{
                "id": "com.example.test",
                "name": "Test",
                "version": "1.0.0",
                "api_version": "{api_version}",
                "capabilities": [],
                "entry": "{entry}"
            }}"#
        )
    }

    #[test]
    fn an_incompatible_api_version_is_refused() {
        let mut host = ExtensionHost::new("/tmp/does-not-exist");
        let extension = TestExtension {
            manifest: manifest("com.example.old", "0.9", vec![]),
        };
        assert!(host
            .register(extension.manifest.clone(), Box::new(extension))
            .is_err());
        assert!(host.enabled().is_empty());
    }

    #[test]
    fn an_extension_that_asks_for_more_than_it_was_granted_is_refused() {
        let mut host = ExtensionHost::new("/tmp/does-not-exist");
        let extension = TestExtension {
            manifest: manifest("com.example.greedy", "1.0", vec![Capability::Network]),
        };
        host.register(extension.manifest.clone(), Box::new(extension))
            .unwrap();

        let mut context = NoopContext;
        let result = host.enable("com.example.greedy", vec![], &mut context);
        assert!(result.is_err());
        assert!(host.enabled().is_empty());
    }

    #[test]
    fn an_extension_is_enabled_and_then_disabled() {
        let mut host = ExtensionHost::new("/tmp/does-not-exist");
        let extension = TestExtension {
            manifest: manifest("com.example.good", "1.0", vec![Capability::UiPanel]),
        };
        host.register(extension.manifest.clone(), Box::new(extension))
            .unwrap();

        let mut context = NoopContext;
        host.enable("com.example.good", vec![Capability::UiPanel], &mut context)
            .unwrap();
        assert_eq!(host.enabled().len(), 1);

        host.disable_all();
        assert!(host.enabled().is_empty());
    }

    #[test]
    fn discovering_from_a_missing_directory_finds_nothing() {
        assert!(ExtensionHost::discover(Path::new("/tmp/pw-definitely-missing")).is_empty());
    }

    #[test]
    fn a_missing_manifest_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(temp.path()).unwrap_err();
        assert!(
            error.to_string().contains("cannot read"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn invalid_manifest_json_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let directory = extension_dir(&temp, "{ not json", false);
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(&directory).unwrap_err();
        assert!(
            error.to_string().contains("not a valid manifest"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn an_incompatible_manifest_api_is_reported_before_the_module_runs() {
        let temp = tempfile::tempdir().unwrap();
        let directory = extension_dir(&temp, &valid_manifest("2.0", "module.wasm"), true);
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(&directory).unwrap_err();
        assert!(
            error.to_string().contains("targets API version 2.0"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn an_entry_that_escapes_the_directory_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let directory = extension_dir(&temp, &valid_manifest("1.0", "../evil.wasm"), false);
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(&directory).unwrap_err();
        assert!(
            error.to_string().contains("one file name"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn an_entry_that_is_not_a_wasm_file_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let directory = extension_dir(&temp, &valid_manifest("1.0", "module.txt"), false);
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(&directory).unwrap_err();
        assert!(
            error.to_string().contains("not a .wasm module"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_missing_module_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let directory = extension_dir(&temp, &valid_manifest("1.0", "module.wasm"), false);
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(&directory).unwrap_err();
        assert!(
            error.to_string().contains("cannot read module"),
            "unexpected error: {error}"
        );
    }

    #[cfg(not(feature = "wasm"))]
    #[test]
    fn without_the_feature_load_says_so() {
        let temp = tempfile::tempdir().unwrap();
        let directory = extension_dir(&temp, &valid_manifest("1.0", "module.wasm"), true);
        let mut host = ExtensionHost::new(temp.path());
        let error = host.load(&directory).unwrap_err();
        assert!(
            error.to_string().contains("no Wasm loader"),
            "unexpected error: {error}"
        );
    }
}
