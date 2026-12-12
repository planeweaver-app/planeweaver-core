# The ABI version 2 fixture

This is the sample extension from the Planeweaver extensions repository
(not public yet; it ships with the extension SDK's first release),
built for `wasm32-unknown-unknown` with `pw-extension-sdk`. `wasm_loader.rs`
loads `pw_ext_sample.wasm` through `pw-extension-host` and compares the
overlay bytes with `overlay.json`.

Provenance: that repository at commit `277c097`, crate
`pw-ext-sample`, built with

```sh
tools/dev/cargo.sh build --release --target wasm32-unknown-unknown -p pw-ext-sample
```

using `rustc 1.100.1` and the `wasm32-unknown-unknown` target. The release
profile there is `opt-level = "s"`, LTO, one codegen unit, stripped and
`panic = "abort"`.

| File | What it is |
|---|---|
| `pw_ext_sample.wasm` | the module the host instantiates |
| `manifest.json` | the file the host reads before the module runs |
| `overlay.json` | the exact bytes the guest returns from `pw_overlay_write` |

`overlay.json` is compared byte for byte, not parsed and re-serialized, so a
change in the guest's JSON is visible even when it means the same thing.

The same `.wasm` bytes are committed in the extensions repository, where its
own test loads them. The copy here exists so this workspace's tests do not
reach across repositories. Rebuild both from the sample source; do not edit
either binary.
