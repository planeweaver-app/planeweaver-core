//! What the loader does with a module that misbehaves.
//!
//! The committed fixture is the sample from the extensions repository, built
//! for `wasm32-unknown-unknown` with the guest SDK. The other modules are
//! small WAT programs written here: a loop, a trap, a lie about a payload's
//! length and a manifest that disagrees with the file. Each one must become
//! an error, not a panic or a hang, and the host must still answer the next
//! call.

#![cfg(feature = "wasm")]

use pw_core::events::AppEvent;
use pw_extension_api::{Capability, ExtensionContext, ExtensionError, Manifest, OverlayDescriptor};
use pw_extension_host::{ExtensionHost, ExtensionState, WasmExtension};
use std::path::{Path, PathBuf};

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

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample")
}

fn fixture_manifest() -> Manifest {
    let bytes = std::fs::read(fixture().join("manifest.json")).expect("the fixture manifest");
    serde_json::from_slice(&bytes).expect("a valid fixture manifest")
}

fn manifest_with_id(id: &str) -> Manifest {
    let mut manifest = fixture_manifest();
    manifest.id = id.into();
    manifest.entry = "module.wasm".into();
    manifest
}

fn write_extension(root: &Path, name: &str, manifest: &Manifest, module: &[u8]) -> PathBuf {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("manifest.json"),
        serde_json::to_vec_pretty(manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(directory.join(manifest.entry.as_str()), module).unwrap();
    directory
}

fn escape_wat(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// A module that answers the whole ABI with the given payloads.
///
/// The host queries `(0, 0)` first, so the write functions copy their payload
/// to address 0 on the first call. The sources live at 4096 and 8192 and the
/// allocator hands out 16384, so the probe never overwrites what it is about
/// to copy.
fn guest_wat(abi: i32, manifest: &str, overlay: Option<&str>) -> String {
    // The lengths are the bytes the guest's memory holds, not the escaped
    // bytes of the WAT string literal that seeds it.
    let manifest_len = manifest.len();
    let manifest = escape_wat(manifest);
    let overlay_len = overlay.map(str::len);
    let overlay = overlay.map(escape_wat);
    let overlay_data = overlay
        .as_ref()
        .map(|json| format!("  (data (i32.const 8192) \"{json}\")\n"))
        .unwrap_or_default();
    let overlay_write = match overlay_len {
        Some(len) => {
            format!("local.get 0 i32.const 8192 i32.const {len} memory.copy i32.const {len}")
        }
        None => "i32.const 0".into(),
    };
    format!(
        r#"(module
  (memory (export "memory") 4)
  (data (i32.const 4096) "{manifest}")
{overlay_data}  (func (export "pw_abi_version") (result i32) i32.const {abi})
  (func (export "pw_alloc") (param i32) (result i32) i32.const 16384)
  (func (export "pw_free") (param i32 i32))
  (func (export "pw_manifest_write") (param i32 i32) (result i32)
    local.get 0 i32.const 4096 i32.const {manifest_len} memory.copy
    i32.const {manifest_len})
  (func (export "pw_activate") (result i32) i32.const 0)
  (func (export "pw_deactivate") (result i32) i32.const 0)
  (func (export "pw_on_event") (param i32 i32) (result i32) i32.const 0)
  (func (export "pw_overlay_write") (param i32 i32) (result i32) {overlay_write})
)"#
    )
}

fn module(wat: &str) -> Vec<u8> {
    wat::parse_str(wat).expect("the test module is valid WAT")
}

#[test]
fn the_committed_fixture_loads_and_its_overlay_is_byte_identical() {
    let directory = fixture();
    let manifest = fixture_manifest();
    let module_path = directory.join(&manifest.entry);
    let expected = std::fs::read(directory.join("overlay.json")).expect("the overlay fixture");

    let mut extension = WasmExtension::load(&manifest, &module_path).expect("the fixture loads");
    let bytes = extension
        .overlay_json()
        .expect("the fixture answers")
        .expect("the fixture has an overlay");
    assert_eq!(
        bytes, expected,
        "the guest's overlay bytes must be the committed ones, not a re-serialization"
    );

    let mut host = ExtensionHost::new(&directory);
    let loaded = host.load(&directory).expect("the host loads the fixture");
    assert_eq!(loaded, manifest);
    let mut context = NoopContext;
    host.enable(&loaded.id, loaded.capabilities.clone(), &mut context)
        .expect("the fixture asks for nothing unusual");
    assert_eq!(host.enabled().len(), 1);

    let overlay = host
        .overlay(&loaded.id)
        .expect("the loaded extension answers")
        .expect("the fixture has an overlay");
    let parsed: OverlayDescriptor = serde_json::from_slice(&expected).unwrap();
    assert_eq!(overlay, parsed);

    host.disable_all();
    assert!(host.enabled().is_empty());
}

#[test]
fn the_manifest_the_host_reads_is_the_one_the_module_returns() {
    let directory = fixture();
    let manifest = fixture_manifest();
    let module_path = directory.join(&manifest.entry);
    let extension = WasmExtension::load(&manifest, &module_path).unwrap();
    assert_eq!(extension.validated_manifest(), &manifest);
}

#[test]
fn an_infinite_loop_is_out_of_fuel_and_the_host_keeps_working() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.loop");
    let wat = r#"(module
  (memory (export "memory") 1)
  (func (export "pw_abi_version") (result i32) i32.const 2)
  (func (export "pw_alloc") (param i32) (result i32) i32.const 1024)
  (func (export "pw_free") (param i32 i32))
  (func (export "pw_manifest_write") (param i32 i32) (result i32)
    (loop $forever (br $forever))
    (unreachable))
  (func (export "pw_activate") (result i32) i32.const 0)
  (func (export "pw_deactivate") (result i32) i32.const 0)
  (func (export "pw_on_event") (param i32 i32) (result i32) i32.const 0)
  (func (export "pw_overlay_write") (param i32 i32) (result i32) i32.const 0)
)"#;
    let directory = write_extension(temp.path(), "loop", &manifest, &module(wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    assert!(
        matches!(error, ExtensionError::OutOfFuel),
        "expected OutOfFuel, got {error}"
    );
    assert!(host.last_error(&manifest.id).is_none());

    // The loop did not wedge the host: the next extension loads and answers.
    let loaded = host
        .load(fixture())
        .expect("the host still loads extensions");
    assert!(host.overlay(&loaded.id).unwrap().is_some());
}

#[test]
fn a_trap_is_reported_and_the_host_keeps_working() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.trap");
    let wat = r#"(module
  (memory (export "memory") 1)
  (func (export "pw_abi_version") (result i32) i32.const 2)
  (func (export "pw_alloc") (param i32) (result i32) i32.const 1024)
  (func (export "pw_free") (param i32 i32))
  (func (export "pw_manifest_write") (param i32 i32) (result i32) unreachable)
  (func (export "pw_activate") (result i32) i32.const 0)
  (func (export "pw_deactivate") (result i32) i32.const 0)
  (func (export "pw_on_event") (param i32 i32) (result i32) i32.const 0)
  (func (export "pw_overlay_write") (param i32 i32) (result i32) i32.const 0)
)"#;
    let directory = write_extension(temp.path(), "trap", &manifest, &module(wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    assert!(
        error.to_string().contains("trapped"),
        "expected a trap report, got {error}"
    );

    let loaded = host
        .load(fixture())
        .expect("the host still loads extensions");
    assert!(host.overlay(&loaded.id).unwrap().is_some());
}

#[test]
fn an_abi_version_1_module_is_refused_with_an_explanation() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.v1");
    let wat = guest_wat(1, &serde_json::to_string(&manifest).unwrap(), None);
    let directory = write_extension(temp.path(), "v1", &manifest, &module(&wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("ABI version 1") && message.contains("without a pointer"),
        "expected the version 1 explanation, got {message}"
    );
}

#[test]
fn a_missing_export_is_named() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.missing");
    let wat = guest_wat(2, &serde_json::to_string(&manifest).unwrap(), None)
        .replace("  (func (export \"pw_free\") (param i32 i32))\n", "");
    let directory = write_extension(temp.path(), "missing", &manifest, &module(&wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    assert!(
        error.to_string().contains("pw_free"),
        "expected the missing symbol, got {error}"
    );
}

#[test]
fn a_payload_length_over_the_limit_is_refused_before_allocating() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.huge");
    let wat = r#"(module
  (memory (export "memory") 1)
  (func (export "pw_abi_version") (result i32) i32.const 2)
  (func (export "pw_alloc") (param i32) (result i32) i32.const 1024)
  (func (export "pw_free") (param i32 i32))
  (func (export "pw_manifest_write") (param i32 i32) (result i32) i32.const 100000000)
  (func (export "pw_activate") (result i32) i32.const 0)
  (func (export "pw_deactivate") (result i32) i32.const 0)
  (func (export "pw_on_event") (param i32 i32) (result i32) i32.const 0)
  (func (export "pw_overlay_write") (param i32 i32) (result i32) i32.const 0)
)"#;
    let directory = write_extension(temp.path(), "huge", &manifest, &module(wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    assert!(
        error.to_string().contains("limit"),
        "expected a limit report, got {error}"
    );
}

#[test]
fn a_manifest_the_module_disagrees_with_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.file");
    let mut guest_manifest = manifest.clone();
    guest_manifest.id = "com.example.module".into();
    let wat = guest_wat(2, &serde_json::to_string(&guest_manifest).unwrap(), None);
    let directory = write_extension(temp.path(), "mismatch", &manifest, &module(&wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("disagree on `id`") && message.contains("com.example.module"),
        "expected the field and the module's value, got {message}"
    );

    let loaded = host
        .load(fixture())
        .expect("the host still loads extensions");
    assert!(host.overlay(&loaded.id).unwrap().is_some());
}

#[test]
fn a_manifest_that_is_not_json_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.garbage");
    let wat = guest_wat(2, "{ this is not json", None);
    let directory = write_extension(temp.path(), "garbage", &manifest, &module(&wat));

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    assert!(
        error.to_string().contains("not valid JSON"),
        "expected an invalid-JSON report, got {error}"
    );
}

#[test]
fn an_overlay_that_is_not_an_overlay_is_reported_and_disables_the_extension() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.bad-overlay");
    let wat = guest_wat(
        2,
        &serde_json::to_string(&manifest).unwrap(),
        Some("{ not an overlay }"),
    );
    let directory = write_extension(temp.path(), "bad-overlay", &manifest, &module(&wat));

    let mut host = ExtensionHost::new(temp.path());
    let loaded = host.load(&directory).expect("the manifest itself is valid");
    let error = host.overlay(&loaded.id).unwrap_err();
    assert!(
        error.to_string().contains("not valid JSON"),
        "expected an invalid-overlay report, got {error}"
    );
    let state = host
        .entries()
        .find(|(entry, _, _)| entry.id == loaded.id)
        .map(|(_, state, _)| state);
    assert_eq!(state, Some(ExtensionState::Failed));
    assert!(host.last_error(&loaded.id).is_some());

    // The failure is contained: another extension still answers.
    let good = host.load(fixture()).unwrap();
    let overlay = host.overlay(&good.id).unwrap().unwrap();
    assert_eq!(overlay.id, "com.planeweaver.extensions.sample.overlay");
}

#[test]
fn an_extension_with_a_bad_manifest_file_is_refused_before_its_module_runs() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("bad-file");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("manifest.json"), "{ \"id\": 7 }").unwrap();
    std::fs::write(directory.join("module.wasm"), b"\0asm").unwrap();

    let mut host = ExtensionHost::new(temp.path());
    let error = host.load(&directory).unwrap_err();
    assert!(
        error.to_string().contains("not a valid manifest"),
        "expected a manifest report, got {error}"
    );
    // Nothing was inserted, and the host is still usable.
    assert!(host.entries().next().is_none());
    assert!(host.load(fixture()).is_ok());
}

#[test]
fn the_loader_grants_nothing_until_enable_is_called() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_with_id("com.example.overlay");
    let wat = guest_wat(
        2,
        &serde_json::to_string(&manifest).unwrap(),
        Some("{\"id\":\"x\",\"items\":[]}"),
    );
    let directory = write_extension(temp.path(), "overlay", &manifest, &module(&wat));

    let mut host = ExtensionHost::new(temp.path());
    let loaded = host.load(&directory).unwrap();
    assert_eq!(loaded.capabilities, vec![Capability::RenderOverlay]);
    // Loaded but disabled: an overlay is still requested by id, and the
    // guest answers, but nothing is enabled or granted yet.
    assert!(host.enabled().is_empty());
}

#[test]
fn load_all_keeps_the_good_extension_when_another_directory_fails() {
    let temp = tempfile::tempdir().unwrap();
    let good = temp.path().join("a-good");
    std::fs::create_dir_all(&good).unwrap();
    for file in ["manifest.json", "pw_ext_sample.wasm"] {
        std::fs::copy(fixture().join(file), good.join(file)).unwrap();
    }

    let manifest = manifest_with_id("com.example.loop");
    let wat = r#"(module
  (memory (export "memory") 1)
  (func (export "pw_abi_version") (result i32) i32.const 2)
  (func (export "pw_alloc") (param i32) (result i32) i32.const 1024)
  (func (export "pw_free") (param i32 i32))
  (func (export "pw_manifest_write") (param i32 i32) (result i32)
    (loop $forever (br $forever))
    (unreachable))
  (func (export "pw_activate") (result i32) i32.const 0)
  (func (export "pw_deactivate") (result i32) i32.const 0)
  (func (export "pw_on_event") (param i32 i32) (result i32) i32.const 0)
  (func (export "pw_overlay_write") (param i32 i32) (result i32) i32.const 0)
)"#;
    write_extension(temp.path(), "b-loop", &manifest, &module(wat));

    let mut host = ExtensionHost::new(temp.path());
    let reports = host.load_all();
    assert_eq!(reports.len(), 2, "both directories are reported");
    let good_report = reports
        .iter()
        .find(|report| report.directory.ends_with("a-good"))
        .unwrap();
    assert_eq!(
        good_report.result.as_ref().unwrap().id,
        "com.planeweaver.extensions.sample"
    );
    let bad_report = reports
        .iter()
        .find(|report| report.directory.ends_with("b-loop"))
        .unwrap();
    assert!(matches!(bad_report.result, Err(ExtensionError::OutOfFuel)));

    assert!(host
        .overlay("com.planeweaver.extensions.sample")
        .unwrap()
        .is_some());
}
