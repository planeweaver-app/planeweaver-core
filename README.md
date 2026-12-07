English · [Español](README.es.md) · [中文](README.zh-CN.md)

# planeweaver-core

The shared Rust core of [Planeweaver](https://github.com/planeweaver-app/planeweaver-core):
the domain model, the draw list, the wgpu renderer, the local store and the
extension boundary. The desktop client, the server's WebAssembly client and
the mobile companions all build on these crates.

| Crate | What it is |
|---|---|
| `planeweaver-core` | map documents, fog of war, projection, tokens, clocks and merge rules. No UI, no IO, no GPU. |
| `planeweaver-viewer` | document + camera → a backend-agnostic draw list |
| `planeweaver-render` | the wgpu executor for a draw list |
| `planeweaver-store` | local persistence: notes, documents, content-addressed assets |
| `planeweaver-legacy` | one-way importer for Dungeon Revealer Desktop data |
| `planeweaver-api` | versioned wire types shared with the server |
| `planeweaver-backend-client` | the offline-first sync engine |
| `planeweaver-extension-sdk` | the WebAssembly guest SDK |
| `planeweaver-extension-api` | the host extension API |
| `planeweaver-extension-host` | the extension loader and supervisor |

The package names are `planeweaver-*`; the library names are `pw_*`, so the
crates are used as `pw_core`, `pw_viewer` and so on.

## Building

Stable Rust, no GPU for the portable crates:

```sh
cargo test --workspace
cargo check -p planeweaver-core -p planeweaver-viewer \
    -p planeweaver-api -p planeweaver-extension-sdk --target wasm32-unknown-unknown
```

`planeweaver-render`'s GPU tests are `#[ignore]`d; they need a device.

## Licence

AGPL-3.0-or-later, except `planeweaver-extension-sdk`, which is Apache-2.0 so
that a third-party extension is not forced into copyleft by linking it. See
[`docs/licensing.md`](docs/licensing.md).

The artwork is CC BY 4.0; the name and icon carry a
[trademark policy](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md).
