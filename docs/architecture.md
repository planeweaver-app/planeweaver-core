# Architecture

Planeweaver projects a tabletop battle map onto a screen the players can see,
while the game master controls what is revealed. The projection is a pure
function of a document and a camera; this repository is that function and
everything around it that does not need a window.

## System shape

```
                        planeweaver-core
                              │
                        planeweaver-viewer
                              │
                        planeweaver-render        (wgpu)
                         │            │
              pw-desktop (GPUI)   pw-web (wasm)
                         │            │
                         │      planeweaver-backend-client
                         │            │
                         │        planeweaver-api
                         │            │
                         └──────── pw-backend (server)
```

Every box left of the server is built from these crates. `pw-desktop`,
`pw-web` and `pw-backend` live in their own repositories and consume this one
from git, pinned to an exact revision.

## The rules

1. **The domain is pure.** `planeweaver-core` depends on `serde`,
   `serde_json`, `uuid` and `thiserror`. Nothing else: no UI toolkit, no GPU,
   no filesystem, no network. It builds for `wasm32-unknown-unknown`, which is
   what lets the same code run in the desktop client, the browser, a plugin
   sandbox and on a phone.
2. **The draw list is the boundary.** `planeweaver-viewer` produces what to
   draw; it does not know what draws it. `planeweaver-render` executes it on a
   GPU and is the only crate that touches one.
3. **The server is optional.** The desktop client has no compile-time
   dependency on it and never blocks on a network round trip. The client
   reaches it only through the sync crate's `Backend` trait.
4. **Capabilities degrade, they do not fail.** Capture, casting and the
   extension host are optional subsystems; a failure makes a feature
   unavailable, never the application.
5. **The extension boundary is two halves.** The guest SDK has no host
   dependencies and is Apache-2.0; the host API and loader are AGPL and live
   with the application.

## Where the code is

| Crate | Responsibility |
|---|---|
| `planeweaver-core` | what a map, a fog, a token and a revision are; the merge rules |
| `planeweaver-viewer` | document + camera → draw list; culling; the players' view |
| `planeweaver-render` | executing a draw list on wgpu |
| `planeweaver-store` | the store layout, documents, notes, assets |
| `planeweaver-legacy` | reading the old application's campaigns |
| `planeweaver-api` | the wire format |
| `planeweaver-backend-client` | the queue, the push, the pull, the merge |
| `planeweaver-extension-sdk` | guest DTOs and the wire ABI |
| `planeweaver-extension-api` | host traits, context, registry |
| `planeweaver-extension-host` | loading and supervising extensions |

## The fog

The fog is a per-cell grid at the resolution the map recommends (up to 4096
cells across), with two bits of state per cell and a 16-bit stamp index into a
small table of the timestamps the grid has used. Only one side touched a cell
means that side wins; both touched it means the later hybrid logical timestamp
wins. The rule is commutative, idempotent and associative, and the tests
assert all three.

## Rendering

`planeweaver-render` uploads the fog as a pre-smoothed texture with one texel
per cell and rebuilds only the bands that changed. It draws into an offscreen
target; a shell that owns its own surface (GPUI on the desktop) copies the
frame once. That copy is measured and accepted, and it is why the same draw
list reaches a window, a canvas and a phone without a second renderer.
