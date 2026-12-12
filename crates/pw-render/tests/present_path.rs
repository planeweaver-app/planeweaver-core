//! The present path hands GPUI the same pixels the old readback path did.
//!
//! The shell cannot show a texture from this renderer's device, so the map
//! reaches it as bytes: the renderer draws into a target of its own, the
//! pixels are read back, and GPUI uploads them into its atlas. Two properties
//! of that bridge are load-bearing and are checked here in pixels, without a
//! window:
//!
//! * **The channel order.** GPUI's polychrome atlas is `Bgra8Unorm`, so the
//!   bytes have to arrive B, G, R, A. Drawing into a BGRA8 target is what
//!   removes the per-frame swap; if the order were wrong the picture would
//!   come out with red and blue exchanged.
//! * **The colour chain is untouched.** The bytes are the same bytes the RGBA
//!   path produced, with red and blue exchanged and nothing else - same
//!   values, same alpha, no gamma or sRGB conversion anywhere.
//!
//! The frame here is four solid quadrants of distinguishable colours, so a
//! swap is visible in every pixel rather than inferred from one.

use pw_core::Rect;
use pw_render::gpu::present::PresentPath;
use pw_render::gpu::{AssetSource, Renderer, READBACK_FORMAT};
use pw_viewer::{DrawItem, DrawList};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

/// A device on this machine's GPU, if it has one.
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
        label: Some("planeweaver-present-path"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .ok()?;
    Some((device, queue))
}

/// No assets: the frame is coloured rectangles only.
struct NoAssets;

impl AssetSource for NoAssets {
    fn pixels(&mut self, _asset: &pw_core::map::AssetRef) -> Option<pw_render::gpu::AssetImage> {
        None
    }
}

/// Four quadrants, each a colour whose channels differ, so a red/blue swap
/// cannot hide.
fn quadrants() -> DrawList<'static> {
    let (half_w, half_h) = (WIDTH as f32 / 2.0, HEIGHT as f32 / 2.0);
    // Every channel is a multiple of 1/255, so an 8-bit round trip is exact
    // and the assertion below can name the bytes.
    let colours = [
        (0.0, 0.0, [0.8, 0.2, 0.4]),
        (half_w, 0.0, [0.2, 0.6, 0.4]),
        (0.0, half_h, [0.4, 0.6, 0.8]),
        (half_w, half_h, [0.6, 0.4, 0.2]),
    ];
    let items = colours
        .into_iter()
        .map(|(x, y, [r, g, b])| DrawItem::Rect {
            dest: Rect::new(x, y, half_w, half_h),
            color: pw_viewer::Rgba { r, g, b, a: 1.0 },
        })
        .collect();
    DrawList {
        items,
        viewport: Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
        culled: 0,
    }
}

#[test]
fn the_present_path_is_the_rgba_path_with_red_and_blue_exchanged() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU on this machine: the present path is not checked");
        return;
    };

    let list = quadrants();
    let mut assets = NoAssets;

    // The RGBA path: what a `--dump` writes and what the old shell handed
    // GPUI before the swap.
    let mut rgba_renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
    )
    .expect("the RGBA renderer");
    let rgba = rgba_renderer
        .render_to_pixels(&list, WIDTH, HEIGHT, &mut assets)
        .expect("the RGBA frame");

    // The present path: a BGRA8 target, a reused readback buffer, no swap.
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
    )
    .expect("the renderer");
    let mut present = PresentPath::new(&renderer);
    let (bgra, _cost) = present
        .pixels(&mut renderer, &list, WIDTH, HEIGHT, &mut assets)
        .expect("the present frame");

    assert_eq!(bgra.len(), rgba.len(), "the same frame size");
    assert_eq!(present.size(), (WIDTH, HEIGHT));

    // The whole frame, pixel by pixel: every byte is the RGBA path's byte,
    // with red and blue exchanged. Nothing else differs.
    let mut swapped = rgba.clone();
    for pixel in swapped.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    assert_eq!(
        bgra, swapped,
        "the present path differs from the RGBA path beyond the channel order"
    );

    // And the order itself, stated once, so a future reader does not have to
    // work it out from the loop above: the top-left quadrant is red-dominant
    // and arrives with blue in the first byte.
    let top_left = &bgra[0..4];
    assert!(
        top_left[2] > top_left[0],
        "the first byte is blue, the third is red: {top_left:?}"
    );
    let (r, g, b, a) = (top_left[2], top_left[1], top_left[0], top_left[3]);
    assert_eq!(
        (r, g, b, a),
        (204, 51, 102, 255),
        "0.8, 0.2, 0.4 at 8 bits, opaque"
    );
}

/// The path has to survive a resize: a window drag changes the size every
/// frame, and the target and staging buffer are rebuilt once.
#[test]
fn the_present_path_follows_a_resize() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU on this machine: the present path is not checked");
        return;
    };
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
    )
    .expect("the renderer");
    let mut present = PresentPath::new(&renderer);
    let mut assets = NoAssets;

    for (width, height) in [(16, 16), (WIDTH, HEIGHT), (33, 7), (16, 16)] {
        let list = DrawList {
            items: vec![DrawItem::Rect {
                dest: Rect::new(0.0, 0.0, width as f32, height as f32),
                color: pw_viewer::Rgba {
                    r: 0.25,
                    g: 0.5,
                    b: 0.75,
                    a: 1.0,
                },
            }],
            viewport: Rect::new(0.0, 0.0, width as f32, height as f32),
            culled: 0,
        };
        let (pixels, _cost) = present
            .pixels(&mut renderer, &list, width, height, &mut assets)
            .expect("a frame at this size");
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        assert_eq!(present.size(), (width, height));
        // Every pixel is the same colour, whatever the row pitch.
        let first = &pixels[0..4];
        for pixel in pixels.as_chunks::<4>().0 {
            assert_eq!(pixel, first, "a {width}x{height} frame has one colour");
        }
    }
}

// ---------------------------------------------------------------------------
// The colour chain in pixels
//
// The three tests below are the ones that need a GPU: they render through the
// present path and look at the bytes. The format decisions they rest on are
// checked without a GPU in `tests/colour_chain.rs`, so CI still covers the
// logic; run these with
//
//     cargo test -p pw-render --test present_path -- --ignored
// ---------------------------------------------------------------------------

/// A one-pixel asset, so a whole frame is one known colour.
struct Solid(u8, u8, u8);

impl AssetSource for Solid {
    fn pixels(&mut self, _asset: &pw_core::map::AssetRef) -> Option<pw_render::gpu::AssetImage> {
        Some(pw_render::gpu::AssetImage {
            width: 1,
            height: 1,
            rgba: vec![self.0, self.1, self.2, 255],
        })
    }
}

fn full_frame<'a>(items: Vec<DrawItem<'a>>) -> DrawList<'a> {
    DrawList {
        items,
        viewport: Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
        culled: 0,
    }
}

fn map_item() -> DrawItem<'static> {
    DrawItem::Image {
        asset: pw_core::map::AssetRef::new("solid"),
        dest: Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
        opacity: 1.0,
        tint: None,
        clip: None,
        rotation: 0.0,
        shape: pw_viewer::ImageShape::Square,
    }
}

/// Render one frame through the present path, at the test's size.
fn present<'a>(items: Vec<DrawItem<'a>>, assets: &mut dyn AssetSource) -> Option<Vec<u8>> {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU on this machine: the present path is not checked");
        return None;
    };
    let mut renderer = Renderer::new(device, queue, READBACK_FORMAT).expect("the renderer");
    let mut path = PresentPath::new(&renderer);
    let list = full_frame(items);
    let (bytes, _cost) = path
        .pixels(&mut renderer, &list, WIDTH, HEIGHT, assets)
        .expect("the present frame");
    Some(bytes)
}

/// BGRA at a pixel, as (r, g, b, a).
fn bgra(bytes: &[u8], x: u32, y: u32) -> (u8, u8, u8, u8) {
    let start = ((y * WIDTH + x) * 4) as usize;
    let p = &bytes[start..start + 4];
    (p[2], p[1], p[0], p[3])
}

/// The map is presented at the bytes in its file: no decode, no encode, so a
/// byte survives the whole chain.
#[test]
#[ignore = "needs a GPU: renders through the present path"]
fn the_present_path_shows_a_map_at_the_files_own_bytes() {
    let mut assets = Solid(244, 241, 232);
    let Some(bytes) = present(vec![map_item()], &mut assets) else {
        return;
    };
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            assert_eq!(
                bgra(&bytes, x, y),
                (244, 241, 232, 255),
                "the map's own byte at {x},{y}"
            );
        }
    }
}

/// A half-opacity token over a known grey is the half a person computes in
/// sRGB, not the lighter linear-light one (which would be 205, 93, 93 over
/// this grey).
#[test]
#[ignore = "needs a GPU: renders through the present path"]
fn a_half_opacity_token_blends_in_the_files_space() {
    let mut assets = Solid(128, 128, 128);
    let items = vec![
        map_item(),
        DrawItem::Rect {
            dest: Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
            color: pw_viewer::Rgba {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 0.5,
            },
        },
    ];
    let Some(bytes) = present(items, &mut assets) else {
        return;
    };
    let (r, g, b, a) = bgra(&bytes, WIDTH / 2, HEIGHT / 2);
    assert!(a >= 254, "the frame is opaque, got {a}");
    assert!(
        (191..=192).contains(&r),
        "half of 255 and 128 in sRGB is 191.5, got {r}"
    );
    assert!(matches!(g, 63 | 64), "half of 0 and 128, got {g}");
    assert!(matches!(b, 63 | 64), "half of 0 and 128, got {b}");
}

/// The fog's edge is still a ramp, at the DM's half opacity, once it has been
/// through the present path: the pre-smoothed texture's intermediate coverage
/// survives as intermediate pixels, and the shroud is a half veil rather than
/// a black rectangle or a linear-light grey.
#[test]
#[ignore = "needs a GPU: renders through the present path"]
fn the_present_path_keeps_the_fogs_smooth_edge() {
    use pw_core::fog::FogGrid;
    use pw_core::grid::Cell;
    use pw_core::hlc::Hlc;

    // A coarse fog so the four-cell ramp is many screen pixels wide.
    let mut fog = FogGrid::new(16, 16);
    let at = Hlc::new(1, 0, [0; 16]);
    for y in 0..16 {
        for x in 0..8 {
            fog.reveal(Cell::new(x, y), at);
        }
    }

    let mut assets = Solid(244, 241, 232);
    let items = vec![
        map_item(),
        DrawItem::Fog {
            grid: &fog,
            dest: Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32),
            rotation: 0.0,
            color: pw_viewer::Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.5,
            },
        },
    ];
    let Some(bytes) = present(items, &mut assets) else {
        return;
    };

    let y = HEIGHT / 2;
    let row: Vec<u8> = (0..WIDTH).map(|x| bgra(&bytes, x, y).0).collect();

    // The clear side, then the shrouded side: 244 at full light and 122 at the
    // DM's half veil.
    assert_eq!(
        row[2],
        244,
        "the uncovered map must be the file's byte: {:?}",
        &row[..8]
    );
    assert!(
        (121..=123).contains(&row[WIDTH as usize - 3]),
        "the half-opacity shroud over 244 is 122: {:?}",
        &row[WIDTH as usize - 8..]
    );

    // And a ramp between them, not a step: the fog's smooth edge is a
    // decision, and this fails if the bilinear sample of the pre-smoothed
    // texture ever becomes a hard boundary.
    let intermediate = row
        .iter()
        .filter(|value| (124..=242).contains(*value))
        .count();
    assert!(
        intermediate >= 4,
        "the fog's edge must stay smooth, got {intermediate} intermediate pixels: {row:?}"
    );
}
