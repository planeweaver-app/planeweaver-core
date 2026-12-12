English · [Español](README.es.md) · [中文](README.zh-CN.md)

# planeweaver-core

The part of Planeweaver that decides what a session *is*.

A table needs one document: the map, the fog of war, the tokens, the
characters, the notes. It needs one rule about who may see what, and one
projection that turns that document into a picture. This repository is
those three things, and nothing else — no window, no IO, no GPU, no
framework.

That is what makes the rest of the platform possible. The desktop client
projects the document onto a second screen; the browser client renders it
to a canvas; the phone asks for it; the server stores it. They all agree,
because they are all reading the same model, and they agree about the fog
because the fog's rules live here rather than in each client.

![The Planeweaver platform: the game master's laptop, the projector, each player's phone and an online session, all over one core](docs/media/platform.png)

## The model, in plain language

**The document is the table.** A `MapDocument` holds the map's size and
grid, the fog, the tokens, the layers, the characters and the notes, and
a revision that says what state it is at.

**The fog is a grid, not a picture.** Every cell holds two bits of state —
unmodified, revealed or shrouded — and the touched cells hold an index
into a small table of timestamps. A 4096×4096-cell fog at 25% explored
costs 12 MB; a dense timestamp per cell would have cost 112 MB, and a
map of them cost 1.1 GB. The fog is drawn as one texture and sampled
over the map, so its cost does not grow with how much of it is revealed.

![The DM's map: the whole map, seen through half-opaque fog](docs/media/dm-view.png)

**The players' copy is a published snapshot.** When the game master
publishes, the fog's revealed cells become one bit per cell and the
tokens become a list, both stamped with the revision they were taken at.
The players' view reads that snapshot and nothing else. A stroke still
being painted, or a token being dragged, is not in it.

![The players' picture: the published snapshot, the fog opaque and the unexplored map solid black](docs/media/players-view.png)

**The projection is a pure function.** A document and a camera produce a
draw list: a list of rectangles, images, grid lines, text and one fog
item. The list knows nothing about wgpu, WebGPU or WebGL2, so the same
function drives every client. The decision about what a player may see
is made here, once, in the viewer, and not in each backend — a backend
cannot get the players' view wrong by forgetting a rule.

**The merge rules are here too.** The fog is a CRDT: a cell that one
device revealed and another shrouded resolves to revealed, and the
resolution is order-independent, so two devices that edited the same
session apart merge to the same state. The timestamps are hybrid logical
clocks, which is what lets the offline-first client merge without a
server arbitrating.

## The crates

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

The crate boundaries, the dependency rules that keep them from tangling and
the decisions behind them are in
[`docs/architecture.md`](docs/architecture.md).

## Building

Stable Rust, no GPU for the portable crates:

```sh
cargo test --workspace
cargo check -p planeweaver-core -p planeweaver-viewer \
    -p planeweaver-api -p planeweaver-extension-sdk --target wasm32-unknown-unknown
```

`planeweaver-render`'s GPU tests are `#[ignore]`d; they need a device.

## Status

This is the core of a product that is still being built. The desktop client
([`planeweaver-desktop`](https://github.com/planeweaver-app/planeweaver-desktop))
runs on it today; the browser client, the mobile companions and the server do
not exist yet.

## Licence

AGPL-3.0-or-later, except `planeweaver-extension-sdk`, which is Apache-2.0 so
that a third-party extension is not forced into copyleft by linking it. See
[`docs/licensing.md`](docs/licensing.md).

The artwork is CC BY 4.0; the name and icon carry a
[trademark policy](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md).
The battle map in the pictures is the *Spooky Mausoleum* by DiceGrimorium and
is not covered by this licence.

Security reports go through GitHub's private vulnerability reporting; see
[`SECURITY.md`](SECURITY.md).
