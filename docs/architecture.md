# Architecture

## The problem, restated

Dungeon Revealer Desktop is an Electron application: a TypeScript/React shell
around a WebGL canvas, with fog of war, asset management, a player view and
casting to a television. It works, and it works well, but it carries a
runtime (Node + Chromium) that weighs hundreds of megabytes, cannot be
compiled to the small targets a projector or a phone wants, and makes the
"offline-first" claim a matter of hoping the disk does not fill up.

Planeweaver is the same product with three differences that follow from
choosing Rust and keeping the domain and the projection out of any UI
framework:

1. **The projection is a pure function.** A document plus a camera produces a
   list of things to draw. Nothing about it depends on a UI framework, a
   window, a GPU API or a thread model.
2. **The backend is optional and separable.** It is a different binary
   speaking a versioned protocol. The desktop client has no compile-time
   dependency on it and never blocks on it.
3. **The extension boundary is explicit and sandboxed.** Extensions are
   WebAssembly modules reached through a small host ABI, so the core binary
   never needs to be modified to add one.

## System shape

```
                    ┌───────────────────────────────────────┐
                    │            pw-core                    │
                    │  maps, fog (CRDT), projection, tokens, │
                    │  hybrid logical clocks, merge rules   │
                    └───────────────┬───────────────────────┘
                                    │
                    ┌───────────────▼───────────────────────┐
                    │            pw-viewer                  │
                    │  document + camera -> draw list       │
                    └───────────────┬───────────────────────┘
                                    │
        ┌───────────────────────────┼───────────────────────────┐
        │                           │                           │
┌───────▼────────┐        ┌─────────▼─────────┐       ┌────────▼─────────┐
│   pw-render    │        │     pw-render     │       │    pw-render     │
│  (wgpu/Vulkan) │        │  (wgpu/WebGPU)    │       │ (wgpu/WebGL2)    │
└───────┬────────┘        └─────────┬─────────┘       └────────┬─────────┘
        │                           │                           │
┌───────▼────────┐        ┌─────────▼─────────┐                │
│  pw-desktop    │        │      pw-web       │                │
│  (GPUI chrome) │        │  (wasm shell)     │                │
└───────┬────────┘        └─────────┬─────────┘                │
        │                           │                           │
        │                    ┌──────▼─────────┐                │
        │                    │ pw-backend-    │                │
        │                    │ client (sync)  │                │
        │                    └──────┬─────────┘                │
        │                           │                          │
┌───────▼───────────────────────────▼──────────────────────────▼───────┐
│                         pw-backend (separate binary)                 │
│              documents, assets, sessions, real-time feed             │
└───────────────────────────────────────────────────────────────────────┘
```

The three renderers at the top right are the same crate. The difference
between them is the wgpu backend that is available, not the drawing code.

## The shell is GPUI, the projection is not

GPUI owns its own wgpu device and presents its own surface, so the map
reaches it by a round trip through the CPU: `pw-render` draws the frame into
a `Bgra8Unorm` target and the shell copies it once into the image GPUI
uploads. The present path writes GPUI's byte order directly and reuses its
target, so a frame's own work is 0.85 ms for a pan and 1.28 ms for a stroke
at 2560x1440; frames land on one vblank (163 fps on a 165 Hz panel) and a
still window presents 0 frames and 0 CPU in 10 s. The maintainer accepted
what is left - GPUI's own atlas upload, about 3.3 ms a frame at 1440p - and
GPUI is the desktop's only shell:
`cargo build -p pw-desktop` and `planeweaver` with no arguments open it, with
`gpui-kit`'s own components for the chrome. See
[ADR 0013](adr/0013-gpui-is-the-only-shell.md) and
`tools/gpui-shell/RESULTS-frame-path.md` for the measurements.

The projection does not move: it is still `pw-core` + `pw-viewer` +
`pw-render`, and the draw list is still the contract. ADR 0001's core
decision stands. The web shell's toolkit is undecided and is not inherited
from the desktop client; only the projection is shared.

The player window deliberately has no chrome pass, because the players'
picture is the map and never the DM's controls.

## The draw-list contract

`pw-viewer` turns a `MapDocument` and a `Projection` into a `DrawList`:

```rust
pub enum DrawItem {
    Image { asset, dest, opacity, tint, clip },
    Fog { grid, dest, color },
    Rect { dest, color },
    Marker { dest, color },
    GridLines { dest, cell_size, origin, color },
    Text { text, origin, size, color, align },
}
```

A few properties of this contract carry most of the weight:

**The fog is a texture, not geometry.** A `Fog` item carries the whole grid;
the backend uploads it as an `R8` texture of one texel per cell and samples
it over the destination rectangle. The cost of the fog is one draw call and
one small texture whether the map is fully hidden or fully revealed. A
200x200 grid is 40,000 cells; drawing a quad per visible cell would be 40,000
draw calls. There is a test in `pw-render` that asserts the draw-call count
does not grow with the number of revealed cells, because this is exactly the
kind of property that silently regresses.

**The fog is borrowed, not copied.** The draw list is rebuilt whenever the
camera moves, and at the measured resolution of 4096 cells across a
7000-pixel map the fog grid is four megabytes of state. `DrawItem::Fog`
holds a reference into the document, so the borrow is enforced by the type
system rather than by a caller being careful. A test asserts that the grid
in the draw list is the document's own grid.

**The fog's dirty region is a contract with the caller.** The renderer holds
a borrowed grid and cannot clear anything on it, so `FogGrid` reports what
changed as a bounded list of rectangles: up to **32 horizontal bands**, each
the bounding rectangle of the cells that changed in its rows. The bound is
the most `write_texture` calls one fog frame may make; the bookkeeping is a
few hundred bytes beside megabytes of grid. A change that covers three
quarters of the grid is coalesced back into one rectangle, and a whole-grid
change (a whole-grid operation such as shroud-all, or the first materialisation
of a published snapshot) is one rectangle from the start, because 32 strips of
the same total size are pure overhead. `dirty_region()`
remains the union for a backend that uploads in one piece, such as the
caster. The difference is measured: a coalesced 5%–95% flick on a 4096×4096
fog cost **213 ms** with one bounding rectangle and **18 ms** with 30 bands;
on a 2100×1400 fog the same flick went from **37 ms** to **4.0 ms**. The
cost follows the brush at about **14 ns a cell** rather than the map's
bounding box. The regional upload also writes the smoothing margin, so a
change no longer leaves a stale two-texel ring on the GPU.

The other half of the contract belongs to the caller: **clear the region
after a frame that actually presented the fog**. If it does not, the region
stays dirty and every later frame rebuilds and uploads it again. That is not
hypothetical. Before the region was cut into bands, `mark_dirty` unioned
every touched cell, so a diagonal stroke's bounding box was the whole map; a
missing `clear_dirty()` then made every later frame re-smooth and re-upload
all 16,777,216 cells, at **238.8 ms a frame**. With the contract kept, a
frame during the same drag costs **0.52 ms**, a frame after the stroke ends
costs 0.06–0.4 ms and happens only on a redraw, and an idle window presents
**zero frames**. The `painting_performance` benchmark in `pw-desktop` keeps
the whole-map rebuild next to the drag, so the regression becomes visible if
the caller ever stops clearing.

**The fog's storage follows the explored area.** Two bits of state per cell,
plus a 16-bit index into a small table of distinct timestamps, with the
indices held in chunks that are allocated on demand. A 4096×4096-cell map
at 25% explored costs 12 megabytes; a dense timestamp per cell would have
cost 112 megabytes, and a `BTreeMap` of them cost 1.1 gigabytes.

**The brush is measured in fog texels.** The existing application passes its
brush size unconverted to the fog canvas's 2D context, so the unit is a
texel of that canvas, not a map pixel. The fog grid sits on the same
lattice, which makes a brush of N texels N cells — and keeps the smallest
brush the application offers, one texel, exactly one cell.

**The renderer is one drawing pipeline and one shader.** Every item in a
draw list is an axis-aligned rectangle in screen space, so the vertex stage
makes a quad and the fragment stage decides what to put in it from a
per-item uniform: an image, the fog, a solid rectangle, the grid lines. The
draw list is the only thing that varies, which keeps the cost of a frame in
one place. (A readback variant of the pipeline exists for `--dump`, which
writes a frame to a file.) The fog is the only item that samples a texture
of its own — the pre-smoothed alpha texture, one texel per cell — and it is
uploaded only in the rectangles the grid reports as changed.

**Culling happens once, in the viewer.** Items outside the visible rectangle
are dropped before the backend sees them, and the count of what was dropped
is reported in `DrawList::culled` and in `pw-render::estimate`'s frame
statistics, so a caller that wants a performance readout has the number.

**The player view is decided once.** `ViewOptions::player_view` decides what
a player may see — tokens marked not-visible-to-players are not drawn — and
it is decided in the shared viewer, not in each backend. A backend cannot
get the player view wrong by forgetting a rule. What a player sees is the
published snapshot (below), not the DM's working document; the viewer rule
decides *within* that snapshot.

**A token label reads on the map and on the fog.** A label has no single
background it can rely on: a bright battle map, a dark dungeon, or the
players' opaque fog. One colour cannot serve all three — the label used to be
black, and black on the black fog was invisible. The viewer draws the label
as **the token's own label colour on a dark halo**: the same `Text` item at
the eight one-pixel neighbour offsets in black, then the line itself in the
token's `label_color`. It is all in the viewer, because the draw list already
carries a colour and an alignment and the glyph atlas is keyed by
`(text, size)`, so the halo costs eight quads and no extra rasterisation. The
DM and player views get the same treatment; the fog's opacity is still the
view's, and a token the players may not see is drawn at half opacity for the
DM and left out of their list.

**The fog texture is pre-smoothed, and the GPU samples it bilinearly.** The
grid is binary, so the fog's edge is a hard step between cells; a GPU's
bilinear sampling turns that into a ramp whose slope changes at every cell
boundary, and the eye reads the slope changes as a staircase along the
edge. The legacy application has no such edge, because its brush
antialiased the stroke as it painted it.

So the fog texture the renderer uploads is `FogGrid::alpha_texture`: one
texel per cell, smoothed with the cubic B-spline kernel, so the mask's edge
is a smooth four-cell ramp before the GPU ever sees it. A test asserts the
shape of that ramp, and the images in `tools/fog-measure` show the
staircase and its absence side by side. The smoothing happens **when the
fog changes**, so a camera move costs nothing, and the GPU needs no extra
taps — which matters on WebGL2, where there is no cubic filtering.

**The fog's opacity is decided there too.** The DM's own view draws the fog
at **half opacity**, so the DM sees the whole map through their own fog; the
player view draws it **opaque**, so a player sees nothing they have not been
shown. The existing application does exactly this — `fogOpacity={0.5}` in the
DM's view, `fogOpacity={1}` in the player view — and it is not a style
choice: a DM who cannot see through their own fog cannot plan an encounter,
and a translucent fog in the player view leaks the map.
`ViewOptions::fog_opacity` derives the value from `player_view`, so the
backend only has to multiply the fog's coverage by the alpha it is given.

## The players' copy is a snapshot, not the working document

The DM edits one document. What the players see is a **snapshot** of it,
taken when the DM publishes: `PublishedFog` holds a bit per cell and the
revision it was taken at, and `published_tokens` holds the token list as it
was. Publishing takes both snapshots together. It is not an edit — it does
not move the document's revision — and neither snapshot is mergeable,
because the players' view is what the DM published, not a second thing
anybody edits. The decision is [ADR 0009](adr/0009-published-player-view.md).

The player window draws the published snapshot, with the fog opaque and only
the tokens the players may see, through the map's own `PlayerView` and its own
window aspect. A stroke the DM is still painting, or a token being dragged,
does not move on the projector until the next publish. The DM's in-window
players' preview uses the same published snapshot and the same player camera,
so it is the players' picture rather than a translucent re-render of the DM's
working fog; the DM's own camera never reaches it.

The session file carries both snapshots, and a restart restores both. That is
the half of the rule the first implementation missed: restoring only the
working fog and republishing it at startup put a stroke saved mid-paint, and
a token dragged but never published, on the players' screen after a relaunch.
A session written before the token snapshot existed has no token snapshot;
it keeps the old rule and shows the working state once at startup, which is
why the fix is invisible to old campaigns.

## The capture abstraction

`pw-capture` defines one trait:

```rust
pub trait CaptureBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn probe(&self) -> Result<Capabilities, CaptureError>;
    fn displays(&self) -> Result<Vec<Display>, CaptureError>;
    fn capture(&self, display: DisplayId) -> Result<CapturedFrame, CaptureError>;
}
```

and a `CaptureRegistry` that holds the platform's candidates in priority
order, probes them, keeps the first that works, and — if a backend fails at
runtime — **demotes it and tries the next one**. There are four tests
covering exactly that behaviour, including the case where every backend
fails, which returns an error rather than panicking.

The priority order on Linux is: X11 when the session is X11; on Wayland,
`ext-image-copy-capture-v1` first, then `zwlr_screencopy_manager_v1`, then
the XDG portal. The order is by capability, not preference: a compositor
that implements a capture protocol directly is used before the portal,
because it needs no consent dialog. On niri that order settles itself: niri
advertises `zwlr_screencopy_manager_v1` at version 3 and does **not**
advertise `ext_image_capture_source_manager_v1`, so `wayland-wlr` is chosen,
with no dialog. niri's portal PipeWire node is DMA-BUF only, so the portal
path yields no CPU pixels there. The `ext-image-copy-capture-v1` backend is
listed first but its copy path is not written yet; it probes the global and
reports `NotSupported`, so the registry moves on to one that works.

The Wayland `zwlr_screencopy_manager_v1` and portal backends are implemented.
The Windows, X11 and macOS backends are still stubs: their enumeration
reports that it is not implemented, and the Windows and X11 probes claim
capability before that — the shape ADR 0004's niri correction warns against.
A backend that fails is demoted either way, so the registry's failure
behaviour is real even where a platform's capture is not.

`Capabilities::requires_user_consent` exists because of the portal: it shows
a dialog, so capture cannot start unattended. The capability is there so the
application can say so; the desktop window's capture commands
(`--list-displays`, `--capture`) use the registry directly and report its
error, and no panel asks for consent yet.

## The casting abstraction

`pw-cast` defines the casting vocabulary: `Receiver`, `CastSession` (push a
frame), `ReceiverDiscovery` (find receivers) and the error and frame types.
It has no sender and no `tvpipe` dependency; the `CastSession` trait is the
boundary an in-process caster would implement, and no crate implements it
today.

The sender that ships is `tools/planeweaver-cast`, in its own cargo
workspace with its own lockfile, because `tvpipe` must not enter the main
workspace's lockfile. It renders the players' published view headlessly with
`pw-render`, uses `pw_cast::Receiver` for the receiver model, and hands the
frames to `tvpipe`, which speaks Cast Streaming and AirPlay mirroring. It was
verified against a real Google TV / Chromecast endpoint; the Apple TV path is
`tvpipe`'s, and it has not been verified on an Apple TV. The application
window does not cast yet.

The design decision that matters: **casting pushes rendered frames, it does
not capture the screen**. The application already has the pixels, so the
casting path has no dependency on the portal, on PipeWire, on X11, on
Direct3D or on ScreenCaptureKit, and it behaves the same on every platform.
It also means the television receives the *projection*, not a picture of a
window that happens to contain it.

## The extension boundary

`pw-extension-api` is the host half of the extension boundary; the guest half
is `pw-extension-sdk`, which has no `pw-core` and no `uuid` and therefore
builds for `wasm32-unknown-unknown`. The reasoning is in
[`adr/0006-extension-abi.md`](adr/0006-extension-abi.md): a Rust trait object
cannot cross a `dylib` boundary safely, so extensions are WebAssembly modules
reached through a documented function ABI and an explicit grant list. The
calling convention is [ADR 0012](adr/0012-wasm-loader-and-abi-v2.md).

`pw-extension-host` loads a directory with a `manifest.json` and a `.wasm`
entry. It reads and validates the manifest *before* any guest code runs,
instantiates the module behind the off-by-default `wasm` feature, checks the
guest's ABI version and manifest, and drives it through a Wasmtime store with
a fuel budget and a memory cap. A trap, an infinite loop, a missing export or
a malformed payload is an error with a reason; the extension is marked
failed and the host keeps answering. The desktop exposes it as
`planeweaver --list-extensions DIR`, and a build without the feature still
validates manifests and says it cannot instantiate modules.

## The backend boundary

`pw-api` holds the wire types. `pw-backend-client` holds the `Backend` trait
and the `SyncEngine`, which owns a queue of pending changes.

The rule the whole thing rests on: **the desktop client never depends on the
backend service**. It is not a precondition, it is not a startup check, and
no code path waits on it. The client crate is a dependency; the service is
not. A client with no backend configured has no `Backend`
implementation at all; `SyncEngine::offline()` is the normal configuration
for a user who never signs in. When a backend is unreachable, the queue grows
and nothing else changes. `SyncState` (`LocalOnly`, `Online`, `Offline`,
`Paused`) is what the UI shows, so the degradation is visible rather than
silent.

## Data flow

```
  user edits ──▶ MapDocument (pw-core) ──▶ pw-store (session JSON + assets)
                       │                            │
                       │                            ▼
                       │                     pw-backend-client queue
                       ▼                            │
                  pw-viewer ──▶ DrawList            │
                       │                            │
                       ▼                            ▼
                   pw-render                  pw-backend (optional)
```

The document is the single source of truth. The store persists it, the
backend mirrors it, the viewer reads it. No component holds state the others
cannot reconstruct.

**What is stored today is narrower than that.** The desktop client writes the
whole document — fog, tokens and both published snapshots — as JSON beside
the map, through `pw_store::serialize_map`; `pw-store` also owns the store
layout and the content-addressed asset helpers. The SQLite document table and
the `pending_changes` queue are not written yet (roadmap M1.2). The backend
is a trait and an in-memory queue, with no service behind it (roadmap M2.1).
The diagram is the intended shape; the session file is the path that works
now.

## What is deliberately absent

- **No account system in the client.** Authentication is a backend concern;
  the client stores an opaque token if the user signs in and behaves as
  local-only if they do not.
- **No shared mutable state with the backend.** The backend is a store and a
  transport, not a co-ordinator of client state.
- **No framework types in the domain.** `pw-core` depends on `serde`,
  `serde_json`, `uuid` and `thiserror` and nothing else, which is what makes
  it usable from a WebAssembly sandbox, a plugin sandbox and a phone without
  conditional compilation at every call site.
