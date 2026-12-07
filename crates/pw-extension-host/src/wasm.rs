//! The Wasmtime-backed loader and the guest side of ABI version 2.
//!
//! Only compiled with the `wasm` feature. Nothing here trusts a number that
//! came out of guest memory: every pointer and length is checked, every
//! payload is capped before it is allocated, and every call is given a fresh
//! fuel budget so a loop always ends in a trap.

use pw_core::events::AppEvent;
use pw_extension_api::{Extension, ExtensionContext, ExtensionError, Manifest, OverlayDescriptor};
use pw_extension_sdk::wasm_abi;
use std::sync::OnceLock;
use wasmtime::{
    Caller, Engine, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TypedFunc,
};

/// How much Wasm fuel one entry into the guest gets.
///
/// Fuel is charged per executed instruction, so an infinite loop always ends.
/// A call that allocates the event buffer, calls the guest and frees it
/// resets the budget at each step, which is deliberate: the bound is "this
/// step cannot hang", not "this extension call may use N instructions
/// total". Twenty million instructions is tens of milliseconds of generated
/// code, far more than a mapping or an overlay needs.
pub const FUEL_PER_CALL: u64 = 20_000_000;

/// The most linear memory one guest may address, in bytes.
pub const MAX_GUEST_MEMORY_BYTES: usize = 64 * 1024 * 1024;

/// The most log text one call may add, in bytes.
pub const MAX_LOG_BYTES_PER_CALL: usize = 256 * 1024;

/// The most overlay items the host will draw from one extension.
pub const MAX_OVERLAY_ITEMS: usize = 65_536;

const LOG_MESSAGE_LIMIT: usize = 64 * 1024;

/// One Wasm extension: its store, its instance and the functions resolved
/// from it.
pub struct WasmExtension {
    manifest: Manifest,
    store: Store<WasmState>,
    memory: Memory,
    funcs: GuestFuncs,
    activated: bool,
}

impl std::fmt::Debug for WasmExtension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmExtension")
            .field("id", &self.manifest.id)
            .field("activated", &self.activated)
            .finish()
    }
}

#[derive(Clone)]
struct GuestFuncs {
    abi_version: TypedFunc<(), i32>,
    alloc: TypedFunc<i32, i32>,
    free: TypedFunc<(i32, i32), ()>,
    manifest_write: TypedFunc<(i32, i32), i32>,
    activate: TypedFunc<(), i32>,
    deactivate: TypedFunc<(), i32>,
    on_event: TypedFunc<(i32, i32), i32>,
    overlay_write: TypedFunc<(i32, i32), i32>,
}

struct WasmState {
    logs: Vec<String>,
    log_bytes: usize,
    limits: StoreLimits,
}

impl WasmState {
    fn new() -> Self {
        Self {
            logs: Vec::new(),
            log_bytes: 0,
            limits: StoreLimitsBuilder::new()
                .memory_size(MAX_GUEST_MEMORY_BYTES)
                .memories(1)
                .tables(1)
                .instances(1)
                .build(),
        }
    }
}

fn engine() -> Result<&'static Engine, ExtensionError> {
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    match ENGINE.get_or_init(|| {
        let mut config = wasmtime::Config::new();
        // Every instruction costs fuel, so `set_fuel` before a call bounds it.
        config.consume_fuel(true);
        Engine::new(&config).map_err(|error| error.to_string())
    }) {
        Ok(engine) => Ok(engine),
        Err(error) => Err(ExtensionError::Failed(format!(
            "this Wasmtime build cannot create an engine: {error}"
        ))),
    }
}

impl WasmExtension {
    /// Instantiate `module` and check that it is the extension `manifest`
    /// describes.
    ///
    /// Nothing is activated here. The host calls
    /// [`Extension::activate`] only when the user enables the extension.
    pub fn load(
        manifest: &Manifest,
        module_path: &std::path::Path,
    ) -> Result<Self, ExtensionError> {
        let bytes = std::fs::read(module_path).map_err(|error| {
            ExtensionError::Failed(format!(
                "cannot read module {}: {error}",
                module_path.display()
            ))
        })?;
        let engine = engine()?;
        let module = Module::new(engine, &bytes).map_err(|error| {
            ExtensionError::Failed(format!(
                "{} is not a loadable Wasm module: {}",
                module_path.display(),
                abbreviate(&error.to_string(), 400)
            ))
        })?;

        let mut store = Store::new(engine, WasmState::new());
        store
            .set_fuel(FUEL_PER_CALL)
            .map_err(|error| ExtensionError::Failed(format!("cannot set fuel: {error}")))?;
        store.limiter(|state| &mut state.limits);

        let mut linker: Linker<WasmState> = Linker::new(engine);
        linker
            .func_wrap(
                wasm_abi::HOST_MODULE,
                wasm_abi::HOST_LOG,
                |mut caller: Caller<'_, WasmState>, ptr: i32, len: i32| {
                    receive_log(&mut caller, ptr, len);
                },
            )
            .map_err(|error| ExtensionError::Failed(format!("cannot define host_log: {error}")))?;

        let instance = linker.instantiate(&mut store, &module).map_err(|error| {
            ExtensionError::Failed(format!("cannot instantiate the extension: {error}"))
        })?;
        let memory = instance
            .get_memory(&mut store, wasm_abi::GUEST_MEMORY)
            .ok_or_else(|| ExtensionError::MissingExport("memory".into()))?;
        let funcs = resolve_funcs(&instance, &mut store)?;

        let mut extension = Self {
            manifest: manifest.clone(),
            store,
            memory,
            funcs: funcs.clone(),
            activated: false,
        };

        let guest_abi = extension.call0(funcs.abi_version.clone(), "pw_abi_version")?;
        if guest_abi != pw_extension_sdk::ABI_VERSION as i32 {
            let hint = if guest_abi == 1 {
                " (ABI version 1 returned a length without a pointer, so no host could read it)"
            } else {
                ""
            };
            return Err(ExtensionError::AbiMismatch {
                extension: manifest.id.clone(),
                guest: guest_abi,
                host: pw_extension_sdk::ABI_VERSION,
                hint: hint.to_string(),
            });
        }

        let guest_manifest = extension.read_manifest()?;
        if guest_manifest != *manifest {
            return Err(ExtensionError::InvalidPayload(manifest_mismatch(
                manifest,
                &guest_manifest,
            )));
        }
        Ok(extension)
    }

    /// The manifest the host read from `manifest.json`, already checked
    /// against the one the module returned.
    pub fn validated_manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The overlay JSON exactly as the guest wrote it, or `None` for "nothing
    /// to draw".
    ///
    /// [`Extension::overlay`] parses this; the raw form exists so a test can
    /// compare bytes instead of a round-tripped value.
    pub fn overlay_json(&mut self) -> Result<Option<Vec<u8>>, ExtensionError> {
        let write = self.funcs.overlay_write.clone();
        let result = self.read_payload(
            write,
            pw_extension_sdk::MAX_OVERLAY_BYTES,
            "pw_overlay_write",
        );
        self.flush_logs(None);
        result.map(|bytes| if bytes.is_empty() { None } else { Some(bytes) })
    }

    fn read_manifest(&mut self) -> Result<Manifest, ExtensionError> {
        let write = self.funcs.manifest_write.clone();
        let bytes = self.read_payload(
            write,
            pw_extension_sdk::MAX_MANIFEST_BYTES,
            "pw_manifest_write",
        )?;
        if bytes.is_empty() {
            return Err(ExtensionError::InvalidPayload(
                "pw_manifest_write returned an empty manifest".into(),
            ));
        }
        serde_json::from_slice(&bytes).map_err(|error| {
            ExtensionError::InvalidPayload(format!(
                "the module's manifest is not valid JSON: {error}"
            ))
        })
    }

    /// Read one guest payload through the two-call buffer protocol.
    ///
    /// The guest answers with the length it needs. The host refuses a length
    /// over `max` before allocating, allocates through the guest, writes the
    /// payload and checks the second answer. Every pointer is treated as
    /// hostile: a negative or out-of-bounds one becomes an error from
    /// `memory.read`, never a panic.
    fn read_payload(
        &mut self,
        write: TypedFunc<(i32, i32), i32>,
        max: usize,
        what: &str,
    ) -> Result<Vec<u8>, ExtensionError> {
        let len = self.call2(write.clone(), 0, 0, what)?;
        if len < 0 {
            return Err(status_error(what, len));
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let len = len as usize;
        if len > max {
            return Err(ExtensionError::InvalidPayload(format!(
                "{what} asked for {len} bytes, but the limit is {max}"
            )));
        }

        let ptr = self.call1(self.funcs.alloc.clone(), len as i32, "pw_alloc")?;
        if ptr <= 0 {
            return Err(ExtensionError::Failed(format!(
                "pw_alloc returned {ptr} for a {len}-byte payload"
            )));
        }
        let result = (|| -> Result<Vec<u8>, ExtensionError> {
            let written = self.call2(write, ptr, len as i32, what)?;
            if written < 0 {
                return Err(status_error(what, written));
            }
            if written as usize != len {
                return Err(ExtensionError::InvalidPayload(format!(
                    "{what} answered {written} bytes after being given {len}"
                )));
            }
            let mut buffer = vec![0u8; len];
            self.memory
                .read(&self.store, ptr as usize, &mut buffer)
                .map_err(|error| {
                    ExtensionError::InvalidPayload(format!(
                        "{what} wrote at {ptr}..{}, outside the guest's memory: {error}",
                        ptr as usize + len
                    ))
                })?;
            Ok(buffer)
        })();
        // The host owns the allocation, so it releases it even when the
        // guest's write failed. A bad `pw_free` is not worth losing the
        // original error over.
        let _ = self.call_void2(self.funcs.free.clone(), ptr, len as i32, "pw_free");
        result
    }

    fn write_event(&mut self, event: &AppEvent) -> Result<i32, ExtensionError> {
        let json = serde_json::to_vec(event).map_err(|error| {
            ExtensionError::Failed(format!("cannot serialize the event: {error}"))
        })?;
        if json.len() > pw_extension_sdk::MAX_EVENT_BYTES {
            return Err(ExtensionError::Failed(format!(
                "the event is {} bytes; the limit is {}",
                json.len(),
                pw_extension_sdk::MAX_EVENT_BYTES
            )));
        }
        let len = json.len() as i32;
        let ptr = self.call1(self.funcs.alloc.clone(), len, "pw_alloc")?;
        if ptr <= 0 {
            return Err(ExtensionError::Failed(format!(
                "pw_alloc returned {ptr} for a {len}-byte event"
            )));
        }
        let result = (|| -> Result<i32, ExtensionError> {
            self.memory
                .write(&mut self.store, ptr as usize, &json)
                .map_err(|error| {
                    ExtensionError::Failed(format!("cannot write the event at {ptr}: {error}"))
                })?;
            self.call2(self.funcs.on_event.clone(), ptr, len, "pw_on_event")
        })();
        let _ = self.call_void2(self.funcs.free.clone(), ptr, len, "pw_free");
        result
    }

    fn call0(&mut self, func: TypedFunc<(), i32>, what: &str) -> Result<i32, ExtensionError> {
        self.reset_fuel(what)?;
        func.call(&mut self.store, ())
            .map_err(|error| call_error(what, error))
    }

    fn call1(
        &mut self,
        func: TypedFunc<i32, i32>,
        arg: i32,
        what: &str,
    ) -> Result<i32, ExtensionError> {
        self.reset_fuel(what)?;
        func.call(&mut self.store, arg)
            .map_err(|error| call_error(what, error))
    }

    fn call2(
        &mut self,
        func: TypedFunc<(i32, i32), i32>,
        first: i32,
        second: i32,
        what: &str,
    ) -> Result<i32, ExtensionError> {
        self.reset_fuel(what)?;
        func.call(&mut self.store, (first, second))
            .map_err(|error| call_error(what, error))
    }

    fn call_void2(
        &mut self,
        func: TypedFunc<(i32, i32), ()>,
        first: i32,
        second: i32,
        what: &str,
    ) -> Result<(), ExtensionError> {
        self.reset_fuel(what)?;
        func.call(&mut self.store, (first, second))
            .map_err(|error| call_error(what, error))
    }

    fn reset_fuel(&mut self, what: &str) -> Result<(), ExtensionError> {
        self.store.set_fuel(FUEL_PER_CALL).map_err(|error| {
            ExtensionError::Failed(format!("cannot reset fuel before {what}: {error}"))
        })
    }

    /// Deliver the messages the guest logged during the last call.
    ///
    /// A log is best-effort: the guest cannot make the host fail by writing
    /// an oversized line or an invalid string.
    fn flush_logs(&mut self, mut context: Option<&mut dyn ExtensionContext>) {
        let state = self.store.data_mut();
        for line in state.logs.drain(..) {
            match context.as_deref_mut() {
                Some(context) => context.log(&line),
                None => tracing::info!(extension = %self.manifest.id, "{line}"),
            }
        }
        state.log_bytes = 0;
        if state.logs.capacity() > 16 * 1024 {
            state.logs.shrink_to(16 * 1024);
        }
    }
}

impl Extension for WasmExtension {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn activate(&mut self, context: &mut dyn ExtensionContext) -> Result<(), ExtensionError> {
        let result = (|| -> Result<(), ExtensionError> {
            let status = self.call0(self.funcs.activate.clone(), "pw_activate")?;
            if status != 0 {
                return Err(status_error("pw_activate", status));
            }
            Ok(())
        })();
        self.flush_logs(Some(context));
        if result.is_ok() {
            self.activated = true;
        }
        result
    }

    fn deactivate(&mut self) {
        if !self.activated {
            return;
        }
        self.activated = false;
        if let Err(error) = self.call0(self.funcs.deactivate.clone(), "pw_deactivate") {
            tracing::warn!(extension = %self.manifest.id, %error, "deactivation failed");
        }
        self.flush_logs(None);
    }

    fn on_event(
        &mut self,
        event: &AppEvent,
        context: &mut dyn ExtensionContext,
    ) -> Result<(), ExtensionError> {
        let result = (|| -> Result<(), ExtensionError> {
            let status = self.write_event(event)?;
            if status != 0 {
                return Err(status_error("pw_on_event", status));
            }
            Ok(())
        })();
        self.flush_logs(Some(context));
        result
    }

    fn overlay(&mut self) -> Result<Option<OverlayDescriptor>, ExtensionError> {
        let Some(bytes) = self.overlay_json()? else {
            return Ok(None);
        };
        let overlay: OverlayDescriptor = serde_json::from_slice(&bytes).map_err(|error| {
            ExtensionError::InvalidPayload(format!(
                "the overlay is not valid JSON for an OverlayDescriptor: {error}"
            ))
        })?;
        if overlay.id.trim().is_empty() {
            return Err(ExtensionError::InvalidPayload(
                "the overlay has an empty id".into(),
            ));
        }
        if overlay.items.len() > MAX_OVERLAY_ITEMS {
            return Err(ExtensionError::InvalidPayload(format!(
                "the overlay has {} items; the limit is {MAX_OVERLAY_ITEMS}",
                overlay.items.len()
            )));
        }
        Ok(Some(overlay))
    }
}

fn resolve_funcs(
    instance: &Instance,
    store: &mut Store<WasmState>,
) -> Result<GuestFuncs, ExtensionError> {
    // Resolving each function by its concrete signature is clearer than a
    // generic helper over Wasmtime's trait zoo.

    macro_rules! require {
        ($name:expr, $params:ty, $results:ty) => {
            instance
                .get_typed_func::<$params, $results>(&mut *store, $name)
                .map_err(|error| {
                    ExtensionError::MissingExport(format!(
                        "{} ({})",
                        $name,
                        abbreviate(&error.to_string(), 200)
                    ))
                })?
        };
    }

    Ok(GuestFuncs {
        abi_version: require!(wasm_abi::GUEST_ABI_VERSION, (), i32),
        alloc: require!(wasm_abi::GUEST_ALLOC, i32, i32),
        free: require!(wasm_abi::GUEST_FREE, (i32, i32), ()),
        manifest_write: require!(wasm_abi::GUEST_MANIFEST_WRITE, (i32, i32), i32),
        activate: require!(wasm_abi::GUEST_ACTIVATE, (), i32),
        deactivate: require!(wasm_abi::GUEST_DEACTIVATE, (), i32),
        on_event: require!(wasm_abi::GUEST_ON_EVENT, (i32, i32), i32),
        overlay_write: require!(wasm_abi::GUEST_OVERLAY_WRITE, (i32, i32), i32),
    })
}

fn receive_log(caller: &mut Caller<'_, WasmState>, ptr: i32, len: i32) {
    if ptr < 0 || len < 0 || len as usize > LOG_MESSAGE_LIMIT {
        return;
    }
    let Some(memory) = caller
        .get_export(wasm_abi::GUEST_MEMORY)
        .and_then(|e| e.into_memory())
    else {
        return;
    };
    let mut bytes = vec![0u8; len as usize];
    if memory.read(&*caller, ptr as usize, &mut bytes).is_err() {
        return;
    }
    let Ok(message) = String::from_utf8(bytes) else {
        return;
    };
    let state = caller.data_mut();
    if state.log_bytes + message.len() > MAX_LOG_BYTES_PER_CALL {
        return;
    }
    state.log_bytes += message.len();
    state.logs.push(message);
}

fn call_error(what: &str, error: wasmtime::Error) -> ExtensionError {
    if let Some(trap) = error.downcast_ref::<wasmtime::Trap>() {
        if matches!(trap, wasmtime::Trap::OutOfFuel) {
            return ExtensionError::OutOfFuel;
        }
        return ExtensionError::Failed(format!("{what} trapped: {trap}"));
    }
    ExtensionError::Failed(format!("{what} failed: {error}"))
}

fn status_error(what: &str, status: i32) -> ExtensionError {
    let detail = match status {
        pw_extension_sdk::STATUS_INVALID_ARGUMENT => "invalid argument",
        pw_extension_sdk::STATUS_SERIALIZE => "the guest could not serialize its payload",
        pw_extension_sdk::STATUS_TOO_LARGE => "the payload does not fit a 32-bit length",
        pw_extension_sdk::STATUS_NO_MEMORY => "the guest could not allocate",
        _ => "unexpected status",
    };
    ExtensionError::Failed(format!("{what} returned {status} ({detail})"))
}

fn manifest_mismatch(file: &Manifest, guest: &Manifest) -> String {
    let mut differences: Vec<(&str, String, String)> = Vec::new();
    let mut compare = |field: &'static str, file_value: String, guest_value: String| {
        if file_value != guest_value {
            differences.push((field, file_value, guest_value));
        }
    };
    compare("id", format!("{:?}", file.id), format!("{:?}", guest.id));
    compare(
        "name",
        format!("{:?}", file.name),
        format!("{:?}", guest.name),
    );
    compare(
        "version",
        format!("{:?}", file.version),
        format!("{:?}", guest.version),
    );
    compare(
        "api_version",
        format!("{:?}", file.api_version),
        format!("{:?}", guest.api_version),
    );
    compare(
        "capabilities",
        format!("{:?}", file.capabilities),
        format!("{:?}", guest.capabilities),
    );
    compare(
        "entry",
        format!("{:?}", file.entry),
        format!("{:?}", guest.entry),
    );
    compare(
        "description",
        format!("{:?}", file.description),
        format!("{:?}", guest.description),
    );
    match differences.as_slice() {
        [] => "the module's manifest disagrees with manifest.json".into(),
        [(field, file_value, guest_value)] => format!(
            "manifest.json and the module disagree on `{field}`: file has {file_value}, module has {guest_value}"
        ),
        many => {
            let fields: Vec<&str> = many.iter().map(|(field, _, _)| *field).collect();
            format!(
                "manifest.json and the module disagree on {}",
                fields.join(", ")
            )
        }
    }
}

fn abbreviate(text: &str, limit: usize) -> String {
    let single_line = text.replace('\n', " ");
    if single_line.chars().count() <= limit {
        return single_line;
    }
    let shortened: String = single_line.chars().take(limit).collect();
    format!("{shortened}…")
}
