//! A token's label must be readable on a bright battle map *and* on the
//! players' opaque black fog, and this is the proof in pixels.
//!
//! The measurement is the difference between two frames of the same scene,
//! with and without the label: the control frame is the exact background
//! the label sits on (map, fog, grid and token all included), so a pixel
//! that changes is a pixel the label's ink changed. `ink` is the number of
//! pixels in the label's box whose strongest channel moved by at least
//! [`INK_DELTA`]; a treatment that draws black on black changes none of
//! them, however the draw list looks.
//!
//! The same measurement is run on a frame built the old way — one black
//! label, no halo — to show that the test catches the failure it was
//! written for: on the fog it finds nothing to read.
//!
//! The frames are written to `$CARGO_TARGET_DIR/inspect/label-contrast/`
//! (`target/` when the variable is unset) so the result can be looked at as
//! well as counted, and the directory is removed when the test passes. A test
//! must not leave a repository-local target behind.

use std::path::{Path, PathBuf};

use pw_core::grid::{Cell, GridSpec};
use pw_core::hlc::Hlc;
use pw_core::map::{AssetRef, Layer, LayerKind, MapDocument};
use pw_core::projection::{Camera, Projection, Viewport};
use pw_core::token::{Token, TokenSize};
use pw_core::Point;
use pw_render::gpu::{AssetImage, AssetSource, Renderer};
use pw_viewer::{
    DrawItem, DrawList, Rgba, ViewOptions, Viewer, TOKEN_LABEL_COLOR, TOKEN_LABEL_HALO,
    TOKEN_LABEL_SIZE,
};

/// The frame is square, because the projection is.
const SIZE: u32 = 700;

/// A pixel counts as ink when its strongest channel moved this far from the
/// control frame. Below it is antialiasing, above it is a glyph or its halo.
const INK_DELTA: u32 = 24;

/// A bright battle map: what the label has to survive at the light end.
const BRIGHT_TONE: u8 = 232;

/// The token's position, chosen so the label (ten pixels below it) lands
/// well inside the map and, for the fog scenes, well inside the fog.
const TOKEN_AT: Point = Point { x: 350.0, y: 300.0 };

/// A device on this machine's GPU, if it has one.
///
/// The label is checked by rendering, so a machine without a GPU cannot run
/// this test. That is reported rather than hidden: a test that quietly
/// passes without rendering anything would be no proof at all.
fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .ok()?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("planeweaver-label-contrast"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .ok()?;
    Some((device, queue))
}

fn projection() -> Projection {
    Projection::new(
        Camera {
            center: Point::new(350.0, 350.0),
            zoom: 1.0,
        },
        Viewport {
            width: SIZE as f32,
            height: SIZE as f32,
            device_pixel_ratio: 1.0,
        },
    )
}

/// A map with a bright image, a labelled token, and the fog either fully
/// revealed (the bright map shows) or fully shrouded (the players see the
/// opaque fog).
fn scene(revealed: bool) -> MapDocument {
    let mut map = MapDocument::new("label-contrast", GridSpec::new(70, 700, 700));
    map.layers.push(Layer::new(
        uuid::Uuid::nil(),
        "battle map",
        LayerKind::MapImage {
            asset: AssetRef::new("bright-map"),
        },
    ));
    if revealed {
        let at = Hlc::new(1, 0, [0; 16]);
        for y in 0..700 {
            for x in 0..700 {
                map.fog.reveal(Cell::new(x, y), at);
            }
        }
    }
    let mut token = Token::new(uuid::Uuid::nil(), TOKEN_AT, TokenSize::ONE);
    token.label = "Goblin".into();
    // The players' pass has to draw the token for its label to be measured.
    token.visible_to_players = true;
    map.tokens.push(token);
    map
}

/// An asset source that always hands back the bright battle map.
struct BrightMap;

impl AssetSource for BrightMap {
    fn pixels(&mut self, _asset: &AssetRef) -> Option<AssetImage> {
        let mut rgba = Vec::with_capacity(SIZE as usize * SIZE as usize * 4);
        for _ in 0..SIZE * SIZE {
            rgba.extend_from_slice(&[BRIGHT_TONE, BRIGHT_TONE, BRIGHT_TONE - 6, 255]);
        }
        Some(AssetImage {
            width: SIZE,
            height: SIZE,
            rgba,
        })
    }
}

/// What the pixels under a label said about it.
#[derive(Debug, Clone, Copy)]
struct Contrast {
    /// Pixels in the label's box that differ from the control by at least
    /// `INK_DELTA`.
    ink: u32,
    /// The strongest single-channel difference anywhere in the box.
    max_delta: u32,
    /// The darkest pixel among the ink: a dark halo has to reach here.
    min_lum: u32,
    /// The lightest pixel among the ink: the light glyphs have to reach here.
    max_lum: u32,
}

fn luminance(pixels: &[u8], index: usize) -> u32 {
    (pixels[index] as u32 + pixels[index + 1] as u32 + pixels[index + 2] as u32) / 3
}

/// Measure a frame against the control frame, in the label's box.
///
/// The box is generous around the fill label's origin — the fill is what
/// the draw list names, and the halo is one pixel outside it — so the
/// measurement covers the whole treatment and nothing else.
fn measure(frame: &[u8], control: &[u8], origin: Point) -> Contrast {
    let left = (origin.x as i32 - 120).max(0) as u32;
    let right = (origin.x as i32 + 120).min(SIZE as i32) as u32;
    let top = (origin.y as i32 - TOKEN_LABEL_HALO.ceil() as i32 - 2).max(0) as u32;
    let bottom = (origin.y as i32 + TOKEN_LABEL_SIZE.ceil() as i32 + 2).min(SIZE as i32) as u32;

    let mut ink = 0;
    let mut max_delta = 0;
    let (mut min_lum, mut max_lum) = (u32::MAX, 0);
    for y in top..bottom {
        for x in left..right {
            let index = ((y * SIZE + x) * 4) as usize;
            let delta = (0..3)
                .map(|channel| {
                    (frame[index + channel] as i32 - control[index + channel] as i32).unsigned_abs()
                })
                .max()
                .unwrap_or(0);
            max_delta = max_delta.max(delta);
            if delta >= INK_DELTA {
                ink += 1;
                let lum = luminance(frame, index);
                min_lum = min_lum.min(lum);
                max_lum = max_lum.max(lum);
            }
        }
    }
    Contrast {
        ink,
        max_delta,
        min_lum: if ink == 0 { 0 } else { min_lum },
        max_lum,
    }
}

/// The frame as the old code built it: one black label, no halo.
///
/// It is made from the viewer's own draw list, with every text item dropped
/// and the fill label put back in black, so the rest of the scene — fog,
/// grid, token — is identical to the treatment's frame.
fn without_treatment<'a>(list: &DrawList<'a>) -> DrawList<'a> {
    let mut items: Vec<DrawItem<'a>> = Vec::new();
    let mut legacy = None;
    for item in &list.items {
        match item {
            DrawItem::Text {
                text,
                origin,
                size,
                color,
                align,
            } if *color == TOKEN_LABEL_COLOR => {
                legacy = Some(DrawItem::Text {
                    text: text.clone(),
                    origin: *origin,
                    size: *size,
                    color: Rgba::BLACK,
                    align: *align,
                });
            }
            DrawItem::Text { .. } => {}
            other => items.push(other.clone()),
        }
    }
    if let Some(legacy) = legacy {
        items.push(legacy);
    }
    DrawList {
        items,
        viewport: list.viewport,
        culled: list.culled,
    }
}

/// The fill label's origin: the item named `TOKEN_LABEL_COLOR`, which is
/// also the origin every halo quad is placed around.
fn fill_origin(list: &DrawList<'_>) -> Point {
    list.items
        .iter()
        .find_map(|item| match item {
            DrawItem::Text { origin, color, .. } if *color == TOKEN_LABEL_COLOR => Some(*origin),
            _ => None,
        })
        .expect("the viewer emits the label's glyphs")
}

fn render(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    list: &DrawList<'_>,
    assets: &mut dyn AssetSource,
) -> Vec<u8> {
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
    )
    .expect("the renderer");
    renderer
        .render_to_pixels(list, SIZE, SIZE, assets)
        .expect("the frame's pixels")
}

fn output_directory() -> PathBuf {
    // Honour the build's target directory: a test that wrote into the
    // checkout's `target/` recreated a repository-local target even when the
    // build itself used a shared one.
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("inspect/label-contrast")
}

fn save_png(path: &Path, pixels: &[u8]) {
    let mut png = image::RgbImage::new(SIZE, SIZE);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let start = ((y * SIZE + x) * 4) as usize;
            png.put_pixel(
                x,
                y,
                image::Rgb([pixels[start], pixels[start + 1], pixels[start + 2]]),
            );
        }
    }
    png.save(path).expect("the png");
}

/// Save the label's box magnified, so a reader can see the treatment.
fn save_crop(path: &Path, pixels: &[u8], origin: Point, scale: u32) {
    let left = (origin.x as i32 - 45).max(0) as u32;
    let top = (origin.y as i32 - 5).max(0) as u32;
    let width = 90.min(SIZE - left);
    let height = 30.min(SIZE - top);
    let mut crop = image::RgbImage::new(width * scale, height * scale);
    for y in 0..height {
        for x in 0..width {
            let start = (((top + y) * SIZE + left + x) * 4) as usize;
            let colour = image::Rgb([pixels[start], pixels[start + 1], pixels[start + 2]]);
            for dy in 0..scale {
                for dx in 0..scale {
                    crop.put_pixel(x * scale + dx, y * scale + dy, colour);
                }
            }
        }
    }
    crop.save(path).expect("the crop");
}

#[test]
fn a_label_reads_on_a_bright_map_and_on_the_opaque_fog() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU on this machine: the label's pixels were not checked");
        return;
    };

    let directory = output_directory();
    std::fs::create_dir_all(&directory).expect("the inspect directory");
    let mut assets = BrightMap;

    // (a) The light end: the whole map revealed, so the label sits on the
    // bright battle map with no fog over it. The players' view is used,
    // because unrevealed fog is opaque there; revealed fog is transparent
    // in both views.
    let bright = scene(true);
    let player = Viewer::new(ViewOptions {
        player_view: true,
        ..Default::default()
    });
    let list = player.build(&bright, &projection());
    let origin = fill_origin(&list);

    let mut unlabelled = bright.clone();
    unlabelled.tokens[0].label.clear();
    let control_list = player.build(&unlabelled, &projection());

    let frame = render(&device, &queue, &list, &mut assets);
    let control = render(&device, &queue, &control_list, &mut assets);
    let bright_contrast = measure(&frame, &control, origin);
    save_png(&directory.join("bright.png"), &frame);
    save_png(&directory.join("bright-control.png"), &control);
    save_crop(&directory.join("bright-crop-6x.png"), &frame, origin, 6);

    // (b) The dark end: nothing revealed, the players' view, so the label
    // sits on the opaque black fog. This is the frame the dumped projection
    // lost the label in.
    let fog = scene(false);
    let list = player.build(&fog, &projection());
    let mut unlabelled = fog.clone();
    unlabelled.tokens[0].label.clear();
    let control_list = player.build(&unlabelled, &projection());

    let frame = render(&device, &queue, &list, &mut assets);
    let control = render(&device, &queue, &control_list, &mut assets);
    let fog_contrast = measure(&frame, &control, origin);
    save_png(&directory.join("fog.png"), &frame);
    save_png(&directory.join("fog-control.png"), &control);
    save_crop(&directory.join("fog-crop-6x.png"), &frame, origin, 6);

    // The same measurement on the old treatment, to show it was the
    // treatment and not the scene: one black label, no halo.
    let legacy_list = without_treatment(&list);
    let legacy = render(&device, &queue, &legacy_list, &mut assets);
    let legacy_contrast = measure(&legacy, &control, origin);
    save_png(&directory.join("fog-before.png"), &legacy);
    save_crop(
        &directory.join("fog-before-crop-6x.png"),
        &legacy,
        origin,
        6,
    );

    // (c) The DM's own view over the same fog, at the half opacity
    // `ViewOptions::player_view` gives it. The treatment is unconditional,
    // so this is the same code path; the pixels prove the DM's view gets it
    // too and that the fog's opacity is still the viewer's decision.
    let dm = Viewer::new(ViewOptions::default());
    let list = dm.build(&fog, &projection());
    let control_list = dm.build(&unlabelled, &projection());
    let frame = render(&device, &queue, &list, &mut assets);
    let control = render(&device, &queue, &control_list, &mut assets);
    let dm_contrast = measure(&frame, &control, origin);
    save_png(&directory.join("dm-fog.png"), &frame);
    save_crop(&directory.join("dm-fog-crop-6x.png"), &frame, origin, 6);

    eprintln!("label box origin {origin:?}");
    for (case, contrast) in [
        ("bright map (players)", bright_contrast),
        ("opaque fog (players)", fog_contrast),
        ("half fog (DM)", dm_contrast),
        ("opaque fog, old black label", legacy_contrast),
    ] {
        eprintln!(
            "{case}: ink {} px, max delta {}, ink luminance {}..={}",
            contrast.ink, contrast.max_delta, contrast.min_lum, contrast.max_lum
        );
    }
    eprintln!("frames in {}", directory.display());

    // Both extremes carry ink: the bright map through the dark halo, the
    // fog through the light glyphs. A black-on-black label has none, as
    // the old treatment's number above shows.
    assert!(
        bright_contrast.ink >= 80,
        "the label has only {} ink pixels on the bright map",
        bright_contrast.ink
    );
    assert!(
        fog_contrast.ink >= 80,
        "the label has only {} ink pixels on the opaque fog",
        fog_contrast.ink
    );
    assert!(
        dm_contrast.ink >= 80,
        "the label has only {} ink pixels in the DM's view",
        dm_contrast.ink
    );
    for (case, contrast) in [
        ("bright map", bright_contrast),
        ("opaque fog", fog_contrast),
        ("DM half fog", dm_contrast),
    ] {
        assert!(
            contrast.max_delta >= 100,
            "the label's strongest change on the {case} is only {}",
            contrast.max_delta
        );
    }

    // The halo is what carries the bright map: some ink must be dark.
    assert!(
        bright_contrast.min_lum <= 60,
        "the label has no dark halo on the bright map: darkest ink is {}",
        bright_contrast.min_lum
    );
    // And the light glyphs are what carry the black fog.
    assert!(
        fog_contrast.max_lum >= 180,
        "the label's glyphs are not light on the fog: lightest ink is {}",
        fog_contrast.max_lum
    );

    // The test has teeth: the old treatment changed nothing at all on the
    // fog, which is why the label vanished there.
    assert!(
        legacy_contrast.ink <= 5 && legacy_contrast.max_delta < INK_DELTA,
        "a plain black label should be invisible on the black fog, but it \
         has {} ink pixels and a delta of {}",
        legacy_contrast.ink,
        legacy_contrast.max_delta
    );

    // Leave nothing behind. A failing run keeps the frames, which is when a
    // person wants to look at them.
    std::fs::remove_dir_all(&directory).expect("the inspect directory is removed");
}
