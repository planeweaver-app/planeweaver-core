//! The wgpu renderer.
//!
//! This crate executes a [`pw_viewer::DrawList`]. It is the only place in the
//! system that talks to a GPU, and it is shared by every target: the desktop
//! client runs it on Vulkan/Metal/DXGI, the web client runs it on WebGPU or
//! WebGL2.
//!
//! # The fog is a texture, not geometry
//!
//! The fog of war is uploaded as an `R8` texture of one texel per grid cell
//! and sampled over the map rectangle in the fragment shader. That is what
//! keeps the cost of the fog independent of how many cells are revealed: a
//! 200x200 grid costs one draw call and one small texture, whether it is
//! fully hidden or fully revealed.
//!
//! The alternative — drawing one quad per visible cell — costs 40,000 draw
//! calls on a large map and was the reason the previous generation of this
//! tool could not keep up with a projector.
//!
//! # The fog texture is pre-smoothed, and the GPU samples it bilinearly
//!
//! The texture is not the raw grid. It is [`pw_core::fog::FogGrid::alpha_texture`]:
//! one texel per cell, **smoothed** with the cubic B-spline kernel, so that
//! the fog's edge is a smooth ramp rather than a staircase.
//!
//! Why it has to be: the grid is binary, so the fog's edge is a hard step
//! between cells. A GPU samples a linear-filtered texture with bilinear
//! interpolation, which turns that step into a ramp whose *slope* changes
//! at every cell boundary — and the eye reads the slope changes as a
//! staircase along the edge. The legacy application has no such edge: its
//! brush antialiased the stroke as it painted it.
//!
//! The pre-smoothed texture removes the step before the GPU ever sees it:
//! the mask's edge is a smooth four-cell ramp, not a hard edge, so the
//! bilinear sample of it is smooth too. A test in `pw-core` asserts the
//! shape of that ramp, and the images in `tools/fog-measure` show the
//! staircase and its absence side by side.
//!
//! The smoothing happens **when the fog changes**, not per frame: the
//! texture is rebuilt after a brush stroke, and the camera moving costs
//! nothing. The alternative — filtering in the fragment shader — would cost
//! four or sixteen texture taps on every pixel of the fog, every frame,
//! and would not work on WebGL2 without writing the taps by hand.
//!
//! # The fog's opacity is decided by the viewer, not by the backend
//!
//! The fog is drawn at **half opacity in the DM's own view** and **opaque
//! in the player view**. The existing Dungeon Revealer does exactly this
//! (`fogOpacity={0.5}` in the DM's view, `fogOpacity={1}` in the player
//! view), and it is not a style choice: a DM who cannot see through their
//! own fog cannot plan an encounter, and a player who can see through the
//! fog sees a map they were not shown.
//!
//! The shared viewer decides it, so a backend cannot get it wrong by
//! forgetting a rule. A backend multiplies the fog's coverage by the alpha
//! in [`pw_viewer::DrawItem::Fog`]'s colour and has nothing left to
//! decide.
//!
//! # The renderer
//!
//! [`gpu::Renderer`] executes a draw list on a wgpu device. It is one
//! pipeline and one shader: every item in a draw list is an
//! axis-aligned rectangle in screen space, so the vertex stage makes a
//! quad and the fragment stage decides what to put in it from a per-item
//! uniform. The draw list is the only thing that varies.
//!
//! A test renders a map with fog on the machine's own GPU and writes the
//! frame out as a PNG, which is how the renderer is checked without a
//! window: the image is the evidence.
//!
//! # Colour: the file's bytes, in the file's space
//!
//! A map's pixels are uploaded **as they are in the file** and composited in
//! that same space: `gpu::TEXTURE_FORMAT` is `Rgba8Unorm`, so sampling does
//! not decode sRGB, and every target (`gpu::READBACK_FORMAT` for a `--dump`
//! or the players' frame, `gpu::present::PRESENT_FORMAT` for the DM's GPUI
//! frame, and the fallback shell's swapchain) is a `*Unorm` format, so
//! writing does not encode. A pixel of the map therefore leaves the renderer
//! as the byte that entered it, and a 50% token over it is the 50% a person
//! computing in the file's own space would predict.
//!
//! This is one decision spread over several links, and getting one link
//! wrong double-encodes the frame: an `*Srgb` texture with an `*Srgb` target
//! gives the right flat colours but blends in linear light; an `*Srgb`
//! target with an `*Unorm` texture lightens everything, which is what the
//! fallback shell did for a long time. `tests/colour_chain.rs` checks the
//! formats and the arithmetic without a GPU, and the tests in
//! `tests/present_path.rs` check the pixels with one.
//!
//! # A label is a rectangle of a coverage atlas
//!
//! Text is rasterised once per (label, size) into a growable `R8` atlas of
//! coverage and drawn as a quad that samples its own rectangle, the same
//! shape as the fog. The glyphs come from a bundled font rather than the
//! system, because the web client has no font database (ADR 0002) and a
//! label must look the same on every machine. The shader applies the draw
//! item's colour, so the atlas holds coverage only and one rasterised label
//! serves every colour it is drawn in.
//!
//! # WebGL2
//!
//! On the web the backend may be WebGL2 rather than WebGPU. WebGL2 has no
//! compute shaders and no storage buffers, so the shaders here are written
//! against the WebGL2 limits: no compute pass, no storage buffers, and
//! uniform buffers sized under the 16 KiB guaranteed minimum.

use pw_core::fog::{CellRegion, FogGrid, FogTexture};
pub mod gpu;

use pw_viewer::{DrawItem, DrawList};

/// Errors from the renderer.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("the graphics device could not be created: {0}")]
    Device(String),
    #[error("the shader could not be compiled: {0}")]
    Shader(String),
    #[error("the asset {0} could not be loaded")]
    AssetMissing(String),
    #[error("the bundled label font could not be parsed: {0}")]
    Font(String),
    #[error("the renderer is not ready")]
    NotReady,
}

/// Statistics about the last frame, used by the performance overlay and by
/// the tests that guard the "projecting must stay fast" requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameStats {
    /// Draw calls issued.
    pub draw_calls: u32,
    /// Items that were culled before reaching the GPU.
    pub culled: u32,
    /// Milliseconds spent building the draw list.
    pub build_micros: u64,
}

/// Counts the work a draw list implies, without touching a GPU.
///
/// This exists so the performance guard rails can run in a normal unit test,
/// on any machine, without a display.
pub fn estimate(draw_list: &DrawList) -> FrameStats {
    let mut draw_calls = 0u32;
    for item in &draw_list.items {
        match item {
            DrawItem::Image { .. } => draw_calls += 1,
            DrawItem::Fog { .. } => draw_calls += 1,
            DrawItem::Rect { .. } => draw_calls += 1,
            DrawItem::Marker { .. } => draw_calls += 1,
            DrawItem::SelectionRing { .. } => draw_calls += 1,
            DrawItem::GridLines { .. } => draw_calls += 1,
            DrawItem::Ping { .. } => draw_calls += 1,
            DrawItem::Line { .. } => draw_calls += 1,
            DrawItem::Circle { .. } => draw_calls += 1,
            DrawItem::Dot { .. } => draw_calls += 1,
            DrawItem::Text { .. } => draw_calls += 1,
        }
    }
    FrameStats {
        draw_calls,
        culled: draw_list.culled as u32,
        build_micros: 0,
    }
}

/// The number of texels the fog texture needs for a grid of this size.
pub fn fog_texture_size(columns: u32, rows: u32) -> (u32, u32) {
    (columns.max(1), rows.max(1))
}

/// The fog texture, as the backend uploads it.
///
/// The bytes are the **pre-smoothed** alpha texture, one byte per cell: 0
/// where the cell is revealed, 255 where it is shrouded. See the crate
/// documentation for why the raw grid will not do.
pub struct FogUpload<'a> {
    /// The texture's width, in texels.
    pub width: u32,
    /// The texture's height, in texels.
    pub height: u32,
    /// The texture's bytes.
    pub bytes: &'a [u8],
    /// The cells that changed since the last upload, if any.
    ///
    /// The caller clears them from the document once the texture has been
    /// rebuilt, so the next upload knows what is left to do.
    pub dirty: Option<CellRegion>,
    /// The rectangles to upload, one per changed band, when `dirty` is
    /// set.
    ///
    /// A backend that can address a texture in pieces uploads each of
    /// these; uploading the whole `dirty` rectangle is still correct but
    /// pays for a diagonal stroke's bounding box. Each rectangle already
    /// includes the smoothing margin, so it is the extent to write, not the
    /// extent to recompute; two neighbouring bands' rectangles overlap by
    /// the margin, which is harmless because they write the same bytes.
    pub dirty_regions: Vec<CellRegion>,
}

/// Rebuild the fog texture if the fog changed, and return what to upload.
///
/// The renderer keeps one [`FogTexture`] per map and hands it back here
/// every frame. Only the cells that changed are recomputed, which is what
/// keeps painting fast on a large map: a brush stroke rebuilds a few
/// hundred cells, not the whole grid.
///
/// The fog's dirty rectangles are *not* cleared here — the caller owns the
/// document, and clears them once the upload has happened.
pub fn fog_upload<'a>(grid: &FogGrid, texture: &'a mut FogTexture) -> FogUpload<'a> {
    let regions: Vec<CellRegion> = grid.dirty_regions().collect();
    if !regions.is_empty() {
        texture.update_regions(grid, regions.iter().copied());
    }
    let dirty_regions = regions
        .iter()
        .map(|region| texture.affected_region(*region))
        .collect();
    let (width, height) = texture.size();
    FogUpload {
        width,
        height,
        bytes: texture.bytes(),
        dirty: grid.dirty_region(),
        dirty_regions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::events::AppEvent;
    use pw_core::fog::EdgeSmoothing;
    use pw_core::grid::GridSpec;
    use pw_core::map::MapDocument;
    use pw_core::projection::{Camera, Projection, Viewport};
    use pw_viewer::{ViewOptions, Viewer};

    fn projection() -> Projection {
        Projection::new(
            Camera {
                center: pw_core::Point::new(700.0, 700.0),
                zoom: 1.0,
            },
            Viewport {
                width: 1920.0,
                height: 1080.0,
                device_pixel_ratio: 1.0,
            },
        )
    }

    #[test]
    fn a_large_fog_grid_costs_one_draw_call() {
        // A 7000-pixel map gets the recommended fog resolution, which is
        // the existing application's own fog canvas size: 4096 texels
        // across, sixteen million cells.
        let mut map = MapDocument::new("Big", GridSpec::new(35, 7000, 7000));
        map.layers.push(pw_core::map::Layer::new(
            uuid::Uuid::new_v4(),
            "map",
            pw_core::map::LayerKind::MapImage {
                asset: pw_core::map::AssetRef::new("deadbeef"),
            },
        ));
        assert_eq!(map.fog.cell_count(), 4096 * 4096);

        let viewer = Viewer::new(ViewOptions::default());
        let list = viewer.build(&map, &projection());
        let stats = estimate(&list);

        // One for the map image, one for the grid, one for the fog. The fog
        // must not scale with the number of cells: sixteen million of them
        // still cost exactly one draw call.
        assert_eq!(stats.draw_calls, 3);
    }

    #[test]
    fn the_fog_texture_is_one_texel_per_cell() {
        // The renderer samples the fog texture over the map rectangle, so
        // it needs one texel per cell — not the compact one-bit-per-cell
        // form, which is for storage and for the repaint list.
        let map = MapDocument::new("Big", GridSpec::new(35, 7000, 7000));
        let texture = map.fog.alpha_texture();
        assert_eq!(texture.len(), map.fog.cell_count());
        assert_eq!(
            fog_texture_size(map.fog.columns(), map.fog.rows()),
            (4096, 4096)
        );
    }

    #[test]
    fn the_fog_texture_is_smoothed_at_its_edge() {
        // A hard edge must not survive into the texture: the renderer
        // samples it with bilinear filtering, and a hard edge becomes a
        // staircase there.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        for y in 0..700 {
            for x in 0..350 {
                map.fog.reveal(
                    pw_core::grid::Cell::new(x, y),
                    pw_core::hlc::Hlc::new(1, 0, [0; 16]),
                );
            }
        }
        let texture = map.fog.alpha_texture();
        let row = 300 * 700;
        let intermediates = texture[row..row + 700]
            .iter()
            .filter(|value| **value > 0 && **value < 255)
            .count();
        assert!(
            intermediates >= 2,
            "the fog's edge must be smoothed, got {intermediates} intermediate values"
        );
    }

    #[test]
    fn the_draw_list_culls_what_is_off_screen() {
        let mut map = MapDocument::new("Big", GridSpec::new(35, 7000, 7000));
        for index in 0..50 {
            map.tokens.push(pw_core::token::Token::new(
                uuid::Uuid::new_v4(),
                pw_core::Point::new(index as f32 * 10.0, index as f32 * 10.0),
                pw_core::token::TokenSize::ONE,
            ));
        }
        let viewer = Viewer::new(ViewOptions::default());
        let list = viewer.build(&map, &projection());
        assert!(
            list.culled > 0,
            "tokens far from the viewport must be culled"
        );
    }

    #[test]
    fn the_player_view_hides_tokens_the_players_may_not_see() {
        let mut map = MapDocument::new("Big", GridSpec::new(70, 700, 700));
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::new_v4(),
            pw_core::Point::new(700.0, 700.0),
            pw_core::token::TokenSize::ONE,
        );
        token.visible_to_players = false;
        token.label = "Secret".into();
        map.tokens.push(token);

        let gm = Viewer::new(ViewOptions {
            player_view: false,
            ..Default::default()
        });
        let player = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        });

        let gm_list = gm.build(&map, &projection());
        let player_list = player.build(&map, &projection());

        // The gamemaster sees the label; the player view does not draw the
        // token at all.
        //
        // The gamemaster's label is not necessarily **one** text run: the
        // viewer draws a halo behind a token's label, and how many runs that
        // takes is the viewer's business. What this test pins is that the
        // label is in the DM's list and that the player's list has no text
        // from the hidden token.
        let gm_text = gm_list
            .items
            .iter()
            .filter(|item| matches!(item, pw_viewer::DrawItem::Text { .. }))
            .count();
        let player_text = player_list
            .items
            .iter()
            .filter(|item| matches!(item, pw_viewer::DrawItem::Text { .. }))
            .count();
        assert!(gm_text > 0, "the gamemaster must see the label");
        assert_eq!(player_text, 0);
    }

    #[test]
    fn the_fog_opacity_reaches_the_renderer_from_the_view() {
        // The renderer has nothing to decide about the fog's opacity: the
        // viewer puts it in the draw list, and a backend that honours the
        // colour's alpha is correct by construction.
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));

        let alpha = |options: ViewOptions| {
            let viewer = Viewer::new(options);
            let list = viewer.build(&map, &projection());
            list.items
                .iter()
                .find_map(|item| match item {
                    pw_viewer::DrawItem::Fog { color, .. } => Some(color.a),
                    _ => None,
                })
                .expect("the fog is in the draw list")
        };

        assert_eq!(alpha(ViewOptions::default()), pw_viewer::DM_FOG_OPACITY);
        assert_eq!(
            alpha(ViewOptions {
                player_view: true,
                ..Default::default()
            }),
            pw_viewer::PLAYER_FOG_OPACITY
        );
    }

    #[test]
    fn the_fog_upload_is_one_texel_per_cell() {
        let map = MapDocument::new("Big", GridSpec::new(35, 7000, 7000));
        let mut texture = FogTexture::new(&map.fog, EdgeSmoothing::Full);
        let upload = fog_upload(&map.fog, &mut texture);
        assert_eq!(upload.width, 4096);
        assert_eq!(upload.height, 4096);
        assert_eq!(upload.bytes.len(), 4096 * 4096);
        assert!(upload.dirty.is_none());
    }

    #[test]
    fn the_fog_upload_rebuilds_only_what_changed() {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let mut texture = FogTexture::new(&map.fog, EdgeSmoothing::Full);
        // Clear the dirty region the initial build left behind.
        map.fog.clear_dirty();

        map.fog.reveal(
            pw_core::grid::Cell::new(10, 10),
            pw_core::hlc::Hlc::new(1, 0, [0; 16]),
        );

        let upload = fog_upload(&map.fog, &mut texture);
        let dirty = upload.dirty.expect("a cell changed");
        assert!(dirty.min_x <= 10 && dirty.max_x >= 10);
        assert!(dirty.min_y <= 10 && dirty.max_y >= 10);

        // The rebuilt texture must match a full rebuild of the same grid.
        let full = FogTexture::new(&map.fog, EdgeSmoothing::Full);
        assert_eq!(upload.bytes, full.bytes());
    }

    #[test]
    fn events_are_serialisable_for_extension_delivery() {
        let event = AppEvent::DocumentOpened {
            document: uuid::Uuid::nil(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("DocumentOpened"));
    }
}
