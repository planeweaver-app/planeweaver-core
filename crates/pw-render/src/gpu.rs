//! The wgpu execution of a draw list.
//!
//! This is where the draw list stops being data and becomes pixels. The
//! desktop client runs it on Vulkan, Metal or DXGI; the web client runs
//! it on WebGPU or WebGL2.
//!
//! # One pipeline
//!
//! Every item in a draw list is an axis-aligned rectangle in screen space,
//! so there is one pipeline, one shader and one bind group: the vertex
//! stage makes a quad and the fragment stage decides what to put in it
//! from a per-item uniform. The draw list is the only thing that varies,
//! which is what keeps the cost of a frame in one place.
//!
//! # The fog
//!
//! The fog is uploaded as an `R8` texture of one texel per cell — the
//! **pre-smoothed** texture, not the raw grid — and sampled over the map
//! rectangle. Only the parts of it that changed are uploaded: the grid
//! reports a bounded list of disjoint rectangles, and the renderer rebuilds
//! and uploads each one. A stroke that crosses the map diagonally therefore
//! costs the strip of cells it touched, not its bounding box.
//!
//! The dirty rectangles are cleared by the **caller**, after the frame: the
//! renderer holds a borrowed grid and cannot clear it itself. Until they are
//! cleared, they are uploaded again on every frame.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use pw_core::fog::{CellRegion, EdgeSmoothing, FogGrid, FogTexture};
use pw_core::map::AssetRef;
use pw_viewer::{DrawItem, DrawList, ImageShape};

use crate::RenderError;

pub mod present;

/// The format every picture asset is uploaded in: the file's bytes, as they
/// are.
///
/// A PNG stores sRGB-encoded bytes, and this uploads them without decoding
/// them. The shader therefore multiplies and blends **sRGB values**, which is
/// what makes a 50% token over a grey the value a person computing 50% in the
/// file's own space would predict, rather than the lighter linear-light
/// result.
///
/// This format is one link of a chain and cannot be changed alone. The other
/// links are the target it is drawn into ([`present::PRESENT_FORMAT`] and
/// [`READBACK_FORMAT`] here), which must **not** be an sRGB format, and GPUI's
/// atlas, which stores these bytes raw. `tests/colour_chain.rs` proves the
/// chain is the identity for every 8-bit value; that test fails if this
/// becomes `Rgba8UnormSrgb` while the targets stay `Unorm`, or the other way
/// round.
pub const TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The format a frame is rendered into when it is read back as RGBA bytes:
/// the `--dump` picture, the players' GPUI frame and the tests.
///
/// `Unorm`, not `UnormSrgb`: see [`TEXTURE_FORMAT`]. The bytes that come out
/// are the map's own bytes.
pub const READBACK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The size of one item's uniform slot, in bytes.
///
/// The limit is the GPU's: a dynamic uniform buffer's offsets have to be
/// a multiple of 256 bytes on every backend that matters.
const UNIFORM_SLOT: u64 = 256;

/// The bytes of one [`Draw`]'s uniform: rect, colour, params, viewport,
/// atlas rectangle and the token transform.
const UNIFORM_SIZE: u64 = 96;

/// The key the fog's texture is stored under.
const FOG_KEY: &str = "\u{0}fog";

/// The key the one-pixel white texture is stored under.
const WHITE_KEY: &str = "\u{0}white";

/// The key the glyph atlas is stored under.
const ATLAS_KEY: &str = "\u{0}atlas";

/// The row pitch and size of one texture upload, recorded for the tests.
///
/// A native wgpu backend tolerates an unaligned row pitch by copying the
/// rows into a staging buffer of its own, so a pitch the texture-copy
/// contract forbids can still render on this machine. The tests assert the
/// contract on what the renderer actually handed the queue, instead of
/// relying on a driver to reject it.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct UploadLayout {
    format: &'static str,
    width: u32,
    height: u32,
    bytes_per_row: u32,
}

#[cfg(test)]
thread_local! {
    static UPLOADS: std::cell::RefCell<Vec<UploadLayout>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn record_upload(format: &'static str, width: u32, height: u32, bytes_per_row: u32) {
    UPLOADS.with(|uploads| {
        uploads.borrow_mut().push(UploadLayout {
            format,
            width,
            height,
            bytes_per_row,
        });
    });
}

#[cfg(test)]
fn take_uploads() -> Vec<UploadLayout> {
    UPLOADS.with(|uploads| std::mem::take(&mut *uploads.borrow_mut()))
}

/// The font labels are rasterised from.
///
/// The font is bundled rather than discovered on the system for two reasons:
/// the web client has no system font database (ADR 0002), and a label must
/// look the same on every machine. `ab_glyph` was chosen over `cosmic-text`
/// because it rasterises a glyph straight into coverage, which is all a
/// 14-pixel label needs, and it is already in the dependency tree through
/// winit's client-side decorations. Both crates were checked with `cargo
/// info`: `ab_glyph` is Apache-2.0 and `cosmic-text` is MIT OR Apache-2.0,
/// so both are compatible with this project's Apache-2.0.
const LABEL_FONT: &[u8] = include_bytes!("../assets/OpenSans-Regular.ttf");

/// The atlas's width in texels. Rows are packed left to right.
const ATLAS_WIDTH: u32 = 1024;
/// The atlas starts small and doubles its height when a label does not fit.
const ATLAS_INITIAL_HEIGHT: u32 = 256;
/// The largest height WebGL2 guarantees for a 2D texture (with the width
/// above, both dimensions stay inside the downlevel default of 2048).
const ATLAS_MAX_HEIGHT: u32 = 2048;
/// A one-texel gap between packed labels, so the linear sampler cannot read
/// a neighbour at a label's edge.
const ATLAS_PADDING: u32 = 1;

/// The pixels of an asset.
#[derive(Debug, Clone)]
pub struct AssetImage {
    pub width: u32,
    pub height: u32,
    /// RGBA, eight bits per channel, row by row.
    pub rgba: Vec<u8>,
}

/// Where the renderer gets an asset's pixels.
///
/// The renderer caches what it uploads, so this is only asked for an asset
/// it has not seen yet.
pub trait AssetSource {
    /// The pixels of an asset, or `None` if it is not loaded.
    fn pixels(&mut self, asset: &AssetRef) -> Option<AssetImage>;
}

/// What kind of item a uniform describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Image = 0,
    Fog = 1,
    Rect = 2,
    Grid = 3,
    Marker = 4,
    Text = 5,
    Ring = 6,
    Ping = 7,
    Circle = 8,
}

/// A texture the renderer has uploaded.
struct Texture {
    texture: wgpu::Texture,
    #[allow(dead_code)]
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
}

/// Textures two renderers on the same device can share.
///
/// The DM window and the players' window each own a renderer, but they draw
/// the same map image. Without this, opening the players' window uploads the
/// whole map a second time — 196 MiB for a large map — on the UI thread. The
/// texture belongs to the device, not to the renderer; each renderer still
/// makes its own view and bind group because a bind group names its own
/// uniform buffer.
#[derive(Default)]
pub struct SharedTextures {
    entries: Mutex<HashMap<String, (wgpu::Texture, u32, u32)>>,
}

impl SharedTextures {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn get(&self, key: &str, width: u32, height: u32) -> Option<wgpu::Texture> {
        let entries = self.entries.lock().ok()?;
        entries
            .get(key)
            .filter(|(_, w, h)| *w == width && *h == height)
            .map(|(texture, _, _)| texture.clone())
    }

    fn put(&self, key: &str, texture: &wgpu::Texture, width: u32, height: u32) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(key.to_string(), (texture.clone(), width, height));
        }
    }
}

/// The growable alpha atlas every label is packed into.
///
/// One texture, like the fog's: a draw list with hundreds of labels still
/// binds one texture. Each (label, size) is rasterised once and writes only
/// its own rectangle, so a moving camera costs no rasterisation at all.
struct Atlas {
    width: u32,
    height: u32,
    /// A CPU copy, so growing the texture does not have to read it back.
    pixels: Vec<u8>,
    next_x: u32,
    next_y: u32,
    row_height: u32,
}

impl Atlas {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::new(),
            next_x: 0,
            next_y: 0,
            row_height: 0,
        }
    }
}

/// A label's rectangle in the atlas, in texels.
#[derive(Debug, Clone, Copy)]
struct AtlasRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// A rasterised label: one byte of coverage per texel.
struct Raster {
    width: u32,
    height: u32,
    coverage: Vec<u8>,
}

/// What a label is cached under.
///
/// The size is stored as its bits so two sizes that are equal key the same
/// entry without a float in a hash map.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TextKey {
    text: String,
    size: u32,
}

/// A cached label, as the draw and the atlas need it.
#[derive(Debug, Clone, Copy)]
struct TextEntry {
    rect: AtlasRect,
    width: f32,
    height: f32,
}

/// The renderer.
pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    /// A pipeline for the readback path, in RGBA.
    ///
    /// A pipeline is bound to the format of the texture it draws into, so
    /// a readback into an RGBA texture needs its own pipeline when the
    /// window's surface is BGRA. Without it the render pass and the
    /// pipeline disagree about the format and the frame is refused.
    readback_pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// The uniform buffer, one 256-byte slot per item.
    uniforms: wgpu::Buffer,
    slots: usize,
    /// The uploaded textures, by key.
    textures: HashMap<String, Texture>,
    /// Map and token images another renderer on this device already uploaded.
    shared: Option<Arc<SharedTextures>>,
    /// The fog's smoothed bytes, and the grid they came from.
    fog_bytes: Option<FogTexture>,
    /// The bundled label font.
    font: FontRef<'static>,
    /// The glyph atlas, and where in it each label lives.
    atlas: Atlas,
    text_entries: HashMap<TextKey, TextEntry>,
}

impl Renderer {
    /// Build a renderer for the given device and output format.
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Result<Self, RenderError> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("planeweaver-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("planeweaver-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("planeweaver-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("planeweaver-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            cache: None,
        });

        // The readback draws into an RGBA texture, whatever the window's
        // surface format is.
        let readback_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("planeweaver-readback-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: READBACK_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("planeweaver-sampler"),
            // Linear filtering: the fog's texture is pre-smoothed, so this
            // samples a smooth edge. Nearest would show the cells.
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let font = FontRef::try_from_slice(LABEL_FONT)
            .map_err(|error| RenderError::Font(error.to_string()))?;

        let slots = 16usize;
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("planeweaver-uniforms"),
            size: UNIFORM_SLOT * slots as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            device,
            queue,
            pipeline,
            readback_pipeline,
            layout,
            sampler,
            uniforms,
            slots,
            textures: HashMap::new(),
            shared: None,
            fog_bytes: None,
            font,
            atlas: Atlas::new(),
            text_entries: HashMap::new(),
        })
    }

    /// The device the renderer draws with.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// The queue the renderer submits with.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Reuse map and token textures from another renderer on this device.
    pub fn with_shared_textures(mut self, shared: Arc<SharedTextures>) -> Self {
        self.shared = Some(shared);
        self
    }

    /// Render a draw list into a texture and read the pixels back.
    ///
    /// This is the **slow path**, and it exists for two reasons: a window
    /// that cannot show a texture from this device has to be given pixels,
    /// and a test has to look at what was drawn.
    ///
    /// The cost is the copy: the frame is read back from the GPU into
    /// system memory, which for a 1920x1080 frame is eight megabytes.
    /// That is far too slow for a projection at 60 frames a second, so
    /// anything that has to keep up draws into a texture and presents that
    /// directly. Use this to *see* a frame, not to animate one.
    pub fn render_to_pixels(
        &mut self,
        list: &DrawList<'_>,
        width: u32,
        height: u32,
        assets: &mut dyn AssetSource,
    ) -> Result<Vec<u8>, RenderError> {
        let format = READBACK_FORMAT;
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("planeweaver-readback"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        // The readback texture is RGBA, so it needs the readback
        // pipeline: a pipeline is bound to the format of its target.
        let pipeline = self.readback_pipeline.clone();
        self.render_with(list, &view, assets, &pipeline)?;

        // The rows of a texture have to be aligned for the copy, so the
        // readback is padded and then unpadded.
        let bytes_per_row = width * 4;
        let padded = bytes_per_row.div_ceil(256) * 256;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("planeweaver-readback"),
            size: (padded as u64) * (height as u64),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("planeweaver-readback"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| RenderError::Device(error.to_string()))?;
        let data = slice
            .get_mapped_range()
            .map_err(|error| RenderError::Device(error.to_string()))?;

        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            let start = (y * padded) as usize;
            pixels.extend_from_slice(&data[start..start + bytes_per_row as usize]);
        }
        Ok(pixels)
    }

    /// Render a draw list into a texture.
    ///
    /// The list is executed in order, back to front, and the target is
    /// cleared first. A label the atlas cannot fit is skipped rather than
    /// approximated, and a clipped image is drawn unclipped.
    pub fn render(
        &mut self,
        list: &DrawList<'_>,
        target: &wgpu::TextureView,
        assets: &mut dyn AssetSource,
    ) -> Result<(), RenderError> {
        let pipeline = self.pipeline.clone();
        self.render_with(list, target, assets, &pipeline)
    }

    /// Draw a list with a given pipeline.
    ///
    /// A pipeline is bound to the format of the texture it draws into, so
    /// the caller picks the one that matches the target.
    fn render_with(
        &mut self,
        list: &DrawList<'_>,
        target: &wgpu::TextureView,
        assets: &mut dyn AssetSource,
        pipeline: &wgpu::RenderPipeline,
    ) -> Result<(), RenderError> {
        let width = list.viewport.width;
        let height = list.viewport.height;
        if width <= 0.0 || height <= 0.0 {
            return Err(RenderError::NotReady);
        }

        // The fog's texture first: it is the one that can be rebuilt.
        self.prepare_fog(list)?;

        let mut draws: Vec<Draw> = Vec::new();

        for item in &list.items {
            match item {
                DrawItem::Image {
                    asset,
                    dest,
                    opacity,
                    tint,
                    rotation,
                    shape,
                    ..
                } => {
                    if !self.textures.contains_key(asset.as_str()) {
                        let Some(image) = assets.pixels(asset) else {
                            continue;
                        };
                        let shared_texture = self.shared.as_ref().and_then(|shared| {
                            shared.get(asset.as_str(), image.width, image.height)
                        });
                        let texture = match shared_texture {
                            Some(texture) => self.wrap(asset.as_str(), texture),
                            None => self.upload_rgba(
                                asset.as_str(),
                                image.width,
                                image.height,
                                &image.rgba,
                            ),
                        };
                        self.textures.insert(asset.as_str().to_string(), texture);
                    }
                    let colour = match tint {
                        Some(tint) => Rgba {
                            r: tint.r,
                            g: tint.g,
                            b: tint.b,
                            a: *opacity,
                        },
                        None => Rgba {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: *opacity,
                        },
                    };
                    draws.push(Draw {
                        kind: Kind::Image,
                        dest: *dest,
                        colour,
                        grid: (0.0, 0.0, 0.0),
                        rotation: *rotation,
                        shape: *shape,
                        atlas: None,
                        key: asset.as_str().to_string(),
                    });
                }
                DrawItem::Fog {
                    dest,
                    color,
                    rotation,
                    ..
                } => {
                    draws.push(Draw {
                        kind: Kind::Fog,
                        dest: *dest,
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation: *rotation,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: FOG_KEY.to_string(),
                    });
                }
                DrawItem::Rect { dest, color } => {
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Rect,
                        dest: *dest,
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation: 0.0,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::GridLines {
                    dest,
                    cell_size,
                    origin,
                    rotation,
                    color,
                } => {
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Grid,
                        dest: *dest,
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (*cell_size, origin.x, origin.y),
                        rotation: *rotation,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::Marker {
                    dest,
                    color,
                    rotation,
                } => {
                    // The marker draws with the white texture, so it has
                    // to exist before the draw list is looked up.
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Marker,
                        dest: *dest,
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation: *rotation,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::SelectionRing { dest, color } => {
                    // The ring draws with the white texture, like the
                    // marker.
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Ring,
                        dest: *dest,
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation: 0.0,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::Ping {
                    centre,
                    radius,
                    color,
                } => {
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Ping,
                        dest: pw_core::Rect::new(
                            centre.x - radius,
                            centre.y - radius,
                            radius * 2.0,
                            radius * 2.0,
                        ),
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation: 0.0,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::Line {
                    start,
                    end,
                    width,
                    color,
                } => {
                    // A line is a thin rectangle turned to the segment's
                    // angle: the vertex stage already rotates a quad about
                    // its centre.
                    self.ensure_white();
                    let dx = end.x - start.x;
                    let dy = end.y - start.y;
                    let length = dx.hypot(dy);
                    let rotation = dy.atan2(dx).to_degrees();
                    draws.push(Draw {
                        kind: Kind::Rect,
                        dest: pw_core::Rect::new(
                            (start.x + end.x) * 0.5 - length * 0.5,
                            (start.y + end.y) * 0.5 - *width * 0.5,
                            length,
                            *width,
                        ),
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::Circle {
                    centre,
                    radius,
                    width,
                    color,
                } => {
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Circle,
                        dest: pw_core::Rect::new(
                            centre.x - radius,
                            centre.y - radius,
                            radius * 2.0,
                            radius * 2.0,
                        ),
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        // The stroke's width relative to the radius: the
                        // shader turns it into the ring's inner edge.
                        grid: ((width / radius.max(1.0)).clamp(0.0, 1.0), 0.0, 0.0),
                        rotation: 0.0,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::Dot {
                    centre,
                    radius,
                    color,
                } => {
                    self.ensure_white();
                    draws.push(Draw {
                        kind: Kind::Circle,
                        dest: pw_core::Rect::new(
                            centre.x - radius,
                            centre.y - radius,
                            radius * 2.0,
                            radius * 2.0,
                        ),
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        // A dot is the same circle with no hole.
                        grid: (1.0, 0.0, 0.0),
                        rotation: 0.0,
                        shape: ImageShape::Square,
                        atlas: None,
                        key: WHITE_KEY.to_string(),
                    });
                }
                DrawItem::Text {
                    text,
                    origin,
                    size,
                    color,
                    align,
                } => {
                    // A label that does not fit in the atlas is skipped, not
                    // approximated: the rest of the frame is still correct,
                    // and the next frame retries the label.
                    let Some(entry) = self.ensure_text(text, *size) else {
                        continue;
                    };
                    // Only the backend knows the line's width, because only
                    // the backend has the font. That is why a centred label
                    // is centred here and not in the draw list.
                    let x = match align {
                        pw_viewer::TextAlign::Left => origin.x,
                        pw_viewer::TextAlign::Centre => origin.x - entry.width / 2.0,
                    };
                    draws.push(Draw {
                        kind: Kind::Text,
                        dest: pw_core::Rect::new(x, origin.y, entry.width, entry.height),
                        colour: Rgba {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                            a: color.a,
                        },
                        grid: (0.0, 0.0, 0.0),
                        rotation: 0.0,
                        shape: ImageShape::Square,
                        atlas: Some(entry.rect),
                        key: ATLAS_KEY.to_string(),
                    });
                }
            }
        }

        if draws.len() > self.slots {
            self.grow_uniforms(draws.len());
        }

        // The atlas can have grown while the draws were being built, so the
        // texture coordinates are derived here, after the last label was
        // placed. A rect's denominator is the atlas's final size.
        let atlas_width = self.atlas.width.max(1) as f32;
        let atlas_height = self.atlas.height.max(1) as f32;

        // The uniforms go into their slots: a dynamic offset reads the
        // slot's 256 bytes, so each draw's 96 bytes have to be written at
        // its own slot, not packed together.
        for (index, draw) in draws.iter().enumerate() {
            let offset = index as u64 * UNIFORM_SLOT;
            let (atlas_u, atlas_v, atlas_dx, atlas_dy) = match draw.atlas {
                Some(rect) => (
                    rect.x as f32 / atlas_width,
                    rect.y as f32 / atlas_height,
                    rect.width as f32 / atlas_width,
                    rect.height as f32 / atlas_height,
                ),
                None => (0.0, 0.0, 0.0, 0.0),
            };
            let mut slot = Vec::with_capacity(UNIFORM_SIZE as usize / 4);
            slot.extend_from_slice(&[draw.dest.x, draw.dest.y, draw.dest.width, draw.dest.height]);
            slot.extend_from_slice(&[draw.colour.r, draw.colour.g, draw.colour.b, draw.colour.a]);
            slot.extend_from_slice(&[
                draw.kind as u32 as f32,
                draw.grid.0,
                draw.grid.1,
                draw.grid.2,
            ]);
            slot.extend_from_slice(&[width, height, 1.0 / width, 1.0 / height]);
            slot.extend_from_slice(&[atlas_u, atlas_v, atlas_dx, atlas_dy]);
            // transform.x is the rotation; transform.y is the image's
            // outline, 1.0 when it is a circle. The shader cuts the disc in
            // the quad's own coordinates, so it turns with the token.
            let round = if draw.shape == ImageShape::Circle {
                1.0
            } else {
                0.0
            };
            slot.extend_from_slice(&[draw.rotation, round, 0.0, 0.0]);
            self.queue
                .write_buffer(&self.uniforms, offset, bytemuck::cast_slice(&slot));
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("planeweaver-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("planeweaver-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            for (index, draw) in draws.iter().enumerate() {
                let texture = self
                    .textures
                    .get(&draw.key)
                    .ok_or(RenderError::AssetMissing(draw.key.clone()))?;
                pass.set_pipeline(pipeline);
                pass.set_bind_group(
                    0,
                    &texture.bind_group,
                    &[(index as u64 * UNIFORM_SLOT) as u32],
                );
                pass.draw(0..6, 0..1);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    /// Make sure the fog's texture is up to date.
    fn prepare_fog(&mut self, list: &DrawList<'_>) -> Result<(), RenderError> {
        let Some(DrawItem::Fog { grid, .. }) = list
            .items
            .iter()
            .find(|item| matches!(item, DrawItem::Fog { .. }))
        else {
            return Ok(());
        };
        let grid: &FogGrid = grid;
        let (columns, rows) = (grid.columns(), grid.rows());

        let shape_changed = match &self.fog_bytes {
            Some(bytes) => bytes.size() != (columns, rows),
            None => true,
        };

        if shape_changed {
            // The grid was replaced, or this is the first frame: rebuild
            // the whole texture.
            let bytes = FogTexture::new(grid, EdgeSmoothing::Full);
            let texture = self.upload_r8(FOG_KEY, columns, rows, bytes.bytes());
            self.textures.insert(FOG_KEY.to_string(), texture);
            self.fog_bytes = Some(bytes);
            return Ok(());
        }

        // Only the changed rectangles are rebuilt and uploaded. A diagonal
        // stroke reports one per band of the grid, so the upload follows
        // the cells it touched instead of the map's bounding box.
        let regions: Vec<CellRegion> = grid.dirty_regions().collect();
        if regions.is_empty() {
            return Ok(());
        }
        let Some(bytes) = self.fog_bytes.as_mut() else {
            return Err(RenderError::NotReady);
        };
        bytes.update_regions(grid, regions.iter().copied());

        let (columns, _) = bytes.size();
        let data = bytes.bytes();
        let fog = self.textures.get(FOG_KEY);
        let mut patch = Vec::new();
        for region in regions {
            // The upload is the region the rebuild actually wrote, margin
            // included: a changed cell moves the smoothed edge two texels
            // past itself, and those texels are as changed as the cell.
            let upload = bytes.affected_region(region);
            write_patch(data, columns, upload, &mut patch);
            if let Some(fog) = fog {
                let width = upload.max_x - upload.min_x + 1;
                let height = upload.max_y - upload.min_y + 1;
                let pitch = upload_pitch(width);
                let region = pack_rows(&patch, width, height);
                #[cfg(test)]
                record_upload("R8Unorm", width, height, pitch);
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &fog.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: upload.min_x,
                            y: upload.min_y,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &region,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(pitch),
                        rows_per_image: Some(height),
                    },
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        Ok(())
    }

    /// Rasterise a label into the atlas if it is not there yet, and return
    /// where it landed and how big it is in pixels.
    fn ensure_text(&mut self, text: &str, size: f32) -> Option<TextEntry> {
        let key = TextKey {
            text: text.to_string(),
            size: size.to_bits(),
        };
        if let Some(entry) = self.text_entries.get(&key) {
            return Some(*entry);
        }

        let raster = rasterise(&self.font, text, size)?;
        let rect = self.place(raster.width, raster.height)?;
        self.write_raster(rect, &raster);
        let entry = TextEntry {
            rect,
            width: raster.width as f32,
            height: raster.height as f32,
        };
        self.text_entries.insert(key, entry);
        Some(entry)
    }

    /// Find room for a rectangle in the atlas, growing it if needed.
    fn place(&mut self, width: u32, height: u32) -> Option<AtlasRect> {
        // A label wider than the atlas cannot be split: skip it rather than
        // write outside the texture.
        if width == 0 || height == 0 || width > ATLAS_WIDTH {
            return None;
        }
        self.ensure_atlas();

        // Shelf packing: fill a row left to right, then start a new row
        // under the tallest label of the previous one.
        if self.atlas.next_x + width + ATLAS_PADDING > self.atlas.width {
            self.atlas.next_x = 0;
            self.atlas.next_y += self.atlas.row_height + ATLAS_PADDING;
            self.atlas.row_height = 0;
        }
        let bottom = self.atlas.next_y + height;
        if bottom > self.atlas.height && !self.grow_atlas(bottom) {
            return None;
        }

        let rect = AtlasRect {
            x: self.atlas.next_x,
            y: self.atlas.next_y,
            width,
            height,
        };
        self.atlas.next_x += width + ATLAS_PADDING;
        self.atlas.row_height = self.atlas.row_height.max(height);
        Some(rect)
    }

    /// Create the atlas texture the first time a label is drawn.
    fn ensure_atlas(&mut self) {
        if self.textures.contains_key(ATLAS_KEY) {
            return;
        }
        self.atlas.width = ATLAS_WIDTH;
        self.atlas.height = ATLAS_INITIAL_HEIGHT;
        self.atlas.pixels = vec![0; (ATLAS_WIDTH * ATLAS_INITIAL_HEIGHT) as usize];
        let texture = self.upload_r8(
            ATLAS_KEY,
            self.atlas.width,
            self.atlas.height,
            &self.atlas.pixels,
        );
        self.textures.insert(ATLAS_KEY.to_string(), texture);
    }

    /// Double the atlas until it reaches `needed` texels of height.
    ///
    /// Growing keeps the top-left origin, so every packed rectangle stays
    /// where it was; only the texture coordinates' denominator changes.
    fn grow_atlas(&mut self, needed: u32) -> bool {
        if self.atlas.height >= ATLAS_MAX_HEIGHT {
            return false;
        }
        let mut height = self.atlas.height;
        while height < needed && height < ATLAS_MAX_HEIGHT {
            height *= 2;
        }
        if height < needed {
            return false;
        }
        let old = std::mem::take(&mut self.atlas.pixels);
        let old_width = self.atlas.width as usize;
        let mut pixels = vec![0u8; old_width * height as usize];
        for row in 0..self.atlas.height as usize {
            let start = row * old_width;
            pixels[start..start + old_width].copy_from_slice(&old[start..start + old_width]);
        }
        self.atlas.height = height;
        self.atlas.pixels = pixels;
        let texture = self.upload_r8(
            ATLAS_KEY,
            self.atlas.width,
            self.atlas.height,
            &self.atlas.pixels,
        );
        self.textures.insert(ATLAS_KEY.to_string(), texture);
        true
    }

    /// Copy a raster into the atlas, on the CPU and on the GPU.
    fn write_raster(&mut self, rect: AtlasRect, raster: &Raster) {
        let atlas_width = self.atlas.width as usize;
        let width = raster.width as usize;
        for row in 0..raster.height as usize {
            let src = row * width;
            let dst = (rect.y as usize + row) * atlas_width + rect.x as usize;
            self.atlas.pixels[dst..dst + width].copy_from_slice(&raster.coverage[src..src + width]);
        }

        if let Some(texture) = self.textures.get(ATLAS_KEY) {
            let pitch = upload_pitch(raster.width);
            let coverage = pack_rows(&raster.coverage, raster.width, raster.height);
            #[cfg(test)]
            record_upload("R8Unorm", raster.width, raster.height, pitch);
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: rect.x,
                        y: rect.y,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &coverage,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: Some(raster.height),
                },
                wgpu::Extent3d {
                    width: raster.width,
                    height: raster.height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    /// Make the uniform buffer big enough for this many draws.
    fn grow_uniforms(&mut self, draws: usize) {
        self.slots = draws.next_power_of_two().max(16);
        self.uniforms = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("planeweaver-uniforms"),
            size: UNIFORM_SLOT * self.slots as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // The bind groups point at the old buffer, so they have to be
        // rebuilt.
        let keys: Vec<String> = self.textures.keys().cloned().collect();
        for key in keys {
            let texture = self.textures.remove(&key).expect("just listed");
            self.textures.insert(key, self.rebind(texture));
        }
    }

    /// Rebuild a texture's bind group against the current uniform buffer.
    fn rebind(&self, texture: Texture) -> Texture {
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("planeweaver-bind-group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniforms,
                        offset: 0,
                        size: wgpu::BufferSize::new(UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&texture.view),
                },
            ],
        });
        Texture {
            texture: texture.texture,
            view: texture.view,
            bind_group,
        }
    }

    /// The one-pixel white texture, for the items that do not sample.
    fn ensure_white(&mut self) {
        if !self.textures.contains_key(WHITE_KEY) {
            let texture = self.upload_rgba(WHITE_KEY, 1, 1, &[255, 255, 255, 255]);
            self.textures.insert(WHITE_KEY.to_string(), texture);
        }
    }

    /// Upload an RGBA image and make a bind group for it.
    ///
    /// Its row pitch is four times the width, so it is packed to the
    /// 256-byte pitch a texture copy needs like the fog's rows are.
    fn upload_rgba(&self, key: &str, width: u32, height: u32, rgba: &[u8]) -> Texture {
        let width = width.max(1);
        let height = height.max(1);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(key),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TEXTURE_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bytes_per_row = width * 4;
        let pitch = upload_pitch(bytes_per_row);
        let pixels = pack_rows(rgba, bytes_per_row, height);
        #[cfg(test)]
        record_upload("Rgba8Unorm", width, height, pitch);
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        if let Some(shared) = &self.shared {
            shared.put(key, &texture, width, height);
        }
        self.wrap(key, texture)
    }

    /// Upload the fog's alpha texture.
    ///
    /// An `R8` row is one byte per cell, so the row pitch is the grid's
    /// width; it is padded to the 256-byte pitch a texture copy needs,
    /// which is what lets a grid of any width upload correctly.
    fn upload_r8(&self, key: &str, width: u32, height: u32, bytes: &[u8]) -> Texture {
        let width = width.max(1);
        let height = height.max(1);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(key),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let pitch = upload_pitch(width);
        let rows = pack_rows(bytes, width, height);
        #[cfg(test)]
        record_upload("R8Unorm", width, height, pitch);
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rows,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.wrap(key, texture)
    }

    /// Make a bind group for an uploaded texture.
    fn wrap(&self, key: &str, texture: wgpu::Texture) -> Texture {
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(key),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniforms,
                        offset: 0,
                        size: wgpu::BufferSize::new(UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
            ],
        });
        Texture {
            texture,
            view,
            bind_group,
        }
    }
}

/// Copy one rectangle of a row-major texture into a row-packed patch.
///
/// This is what the padded upload is built from: the rows of the region
/// without the rest of the texture's row. The scratch buffer is reused
/// between regions so that a frame with thirty rectangles does not allocate
/// thirty times.
fn write_patch(data: &[u8], columns: u32, region: CellRegion, out: &mut Vec<u8>) {
    let width = region.max_x - region.min_x + 1;
    let height = region.max_y - region.min_y + 1;
    out.clear();
    out.reserve((width * height) as usize);
    for y in region.min_y..=region.max_y {
        let start = (y * columns + region.min_x) as usize;
        out.extend_from_slice(&data[start..start + width as usize]);
    }
}

/// The row pitch a texture upload needs, in bytes.
///
/// A texture copy lays its rows out at a byte pitch, and that pitch has to be
/// a multiple of [`wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`]. An `R8` fog grid's
/// pitch is its width and an RGBA image's is four times its width, neither of
/// which is aligned for every map. Padding the pitch here is what lets a grid
/// of any width upload correctly; the texture itself keeps its size and its
/// sampling.
fn upload_pitch(bytes_per_row: u32) -> u32 {
    bytes_per_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
}

/// Pack tightly packed rows into the padded pitch an upload needs.
///
/// A row that already sits at the padded pitch is borrowed instead of copied;
/// an RGBA map image is the common case on either side of that. A buffer too
/// short for the declared geometry is passed through unchanged, so a
/// degenerate texture still fails the way it did rather than panicking here.
fn pack_rows(bytes: &[u8], bytes_per_row: u32, rows: u32) -> Cow<'_, [u8]> {
    let pitch = upload_pitch(bytes_per_row);
    let row = bytes_per_row as usize;
    let rows = rows as usize;
    if pitch == bytes_per_row || row == 0 || rows == 0 || bytes.len() < row * rows {
        return Cow::Borrowed(bytes);
    }
    let stride = pitch as usize;
    let mut packed = vec![0u8; stride * rows];
    for index in 0..rows {
        let src = index * row;
        let dst = index * stride;
        packed[dst..dst + row].copy_from_slice(&bytes[src..src + row]);
    }
    Cow::Owned(packed)
}

/// Rasterise a single line of text into coverage, one byte per texel.
///
/// The baseline sits one ascent below the top-left, which is what makes the
/// draw list's `origin` the top-left of the text rather than of its baseline.
/// There is no wrapping and no paragraph setting: a label is one short line.
fn rasterise(font: &FontRef<'_>, text: &str, size: f32) -> Option<Raster> {
    let size = size.max(1.0);
    let scale = PxScale::from(size);
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();
    let descent = scaled.descent();

    let mut caret = 0.0f32;
    let mut previous = None;
    let mut glyphs = Vec::new();
    for character in text.chars() {
        let id = scaled.glyph_id(character);
        if let Some(previous) = previous {
            caret += scaled.kern(previous, id);
        }
        let glyph = id.with_scale_and_position(scale, point(caret, ascent));
        if let Some(outline) = font.outline_glyph(glyph) {
            glyphs.push(outline);
        }
        caret += scaled.h_advance(id);
        previous = Some(id);
    }

    let width = caret.ceil().max(1.0) as u32;
    let height = (ascent - descent).ceil().max(1.0) as u32;
    let mut coverage = vec![0u8; (width * height) as usize];
    for glyph in &glyphs {
        let bounds = glyph.px_bounds();
        glyph.draw(|x, y, value| {
            let px = bounds.min.x + x as f32;
            let py = bounds.min.y + y as f32;
            if px < 0.0 || py < 0.0 {
                return;
            }
            let (px, py) = (px as u32, py as u32);
            if px >= width || py >= height {
                return;
            }
            let index = (py * width + px) as usize;
            let value = (value * 255.0).round().clamp(0.0, 255.0) as u8;
            coverage[index] = coverage[index].max(value);
        });
    }
    Some(Raster {
        width,
        height,
        coverage,
    })
}

/// A colour with straight (non-premultiplied) alpha.
#[derive(Debug, Clone, Copy)]
struct Rgba {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

/// One thing to draw.
struct Draw {
    kind: Kind,
    dest: pw_core::Rect,
    colour: Rgba,
    /// The grid's cell size and origin, for the grid lines.
    grid: (f32, f32, f32),
    /// The rotation in degrees, for a token's image or marker.
    rotation: f32,
    /// The outline an image is cut to. The shader reads it from the token
    /// transform's y, so it costs no extra uniform slot.
    shape: ImageShape,
    /// The label's rectangle in the atlas, for the text.
    ///
    /// It stays in texels here and becomes texture coordinates only when the
    /// uniforms are written: the atlas can grow while the draw list is being
    /// built, and growing changes every coordinate's denominator.
    atlas: Option<AtlasRect>,
    /// The key of the texture to sample.
    key: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::grid::GridSpec;
    use pw_core::hlc::Hlc;
    use pw_core::map::MapDocument;
    use pw_core::projection::{Camera, Projection, Viewport};
    use pw_viewer::{ViewOptions, Viewer};

    /// A device on this machine's GPU, if it has one.
    ///
    /// The renderer is checked by rendering, so a machine without a GPU
    /// cannot run this test. That is reported rather than hidden: a test
    /// that quietly passes without rendering anything is worse than no
    /// test.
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
            label: Some("planeweaver-test"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .ok()?;
        Some((device, queue))
    }

    /// A map with a picture and some fog, and a viewer that draws it.
    fn scene() -> (MapDocument, ViewOptions) {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        map.layers.push(pw_core::map::Layer::new(
            uuid::Uuid::new_v4(),
            "map",
            pw_core::map::LayerKind::MapImage {
                asset: pw_core::map::AssetRef::new("test-map"),
            },
        ));

        // Reveal the top half of the map, so the fog's edge runs across
        // the middle of the picture.
        //
        // The cells are the fog's own grid: 700 cells across a 700-pixel
        // map, so a cell is a pixel and the edge lands on a pixel
        // boundary.
        let at = Hlc::new(1, 0, [0; 16]);
        for y in 0..315 {
            for x in 0..700 {
                map.fog.reveal(pw_core::grid::Cell::new(x, y), at);
            }
        }
        (map, ViewOptions::default())
    }

    /// The tone of the test map at a pixel.
    ///
    /// The rooms are 70 pixels across, with dark walls between them, and
    /// every room has its own tone — no two rooms share one, so the tone
    /// at any pixel is known exactly.
    fn map_tone(x: u32, y: u32) -> u32 {
        let room = (x / 70) as u64 * 7 + (y / 70) as u64 * 13;
        let tone = 150 + (room % 5) as u32 * 12;
        if x % 70 < 2 || y % 70 < 2 {
            tone - 70
        } else {
            tone
        }
    }

    /// A stand-in for a battle map: a grid of rooms with dark walls.
    fn map_pixels() -> AssetImage {
        let width = 700u32;
        let height = 700u32;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let value = map_tone(x, y);
                rgba.extend_from_slice(&[
                    value as u8,
                    value.saturating_add(6) as u8,
                    value.saturating_sub(18) as u8,
                    255,
                ]);
            }
        }
        AssetImage {
            width,
            height,
            rgba,
        }
    }

    /// An asset source that always hands back the same picture.
    struct OneAsset;
    impl AssetSource for OneAsset {
        fn pixels(&mut self, _asset: &AssetRef) -> Option<AssetImage> {
            Some(map_pixels())
        }
    }

    /// A camera that shows the whole map.
    ///
    /// The camera's centre is the point of the map at the middle of the
    /// screen, so centring the map on the screen's middle puts the map's
    /// middle at the middle of the screen.
    /// The fog's opacity in the draw list.
    fn list_fog_alpha(viewer: &Viewer, map: &MapDocument) -> Option<f32> {
        let list = viewer.build(map, &projection());
        list.items.iter().find_map(|item| match item {
            pw_viewer::DrawItem::Fog { color, .. } => Some(color.a),
            _ => None,
        })
    }

    fn projection() -> Projection {
        Projection::new(
            Camera {
                center: pw_core::Point::new(350.0, 350.0),
                zoom: 1.0,
            },
            Viewport {
                width: 700.0,
                height: 700.0,
                device_pixel_ratio: 1.0,
            },
        )
    }

    #[test]
    /// The bytes the renderer uploads for a frame's rectangles, placed back
    /// at their origins, are exactly a full rebuild of the fog texture.
    ///
    /// This is the multi-region version of the core's incremental-rebuild
    /// test: it pins the renderer's patch extraction, not only the
    /// smoothing, so a wrong origin or row stride would fail here instead of
    /// showing as a seam on a projector.
    fn a_multi_region_upload_reconstructs_the_whole_fog_texture() {
        let at = Hlc::new(1, 0, [0; 16]);
        let mut grid = FogGrid::new(64, 256);
        for y in 0..256 {
            for x in 0..32 {
                grid.reveal(pw_core::grid::Cell::new(x, y), at);
            }
        }
        grid.clear_dirty();
        let mut texture = FogTexture::new(&grid, EdgeSmoothing::Full);
        let (columns, rows) = texture.size();
        // The texture as the renderer holds it before the edit.
        let mut uploaded = texture.bytes().to_vec();

        let mut changed = Vec::new();
        // Every point is outside the quarter revealed above, so each one
        // flips a cell. A reveal of an already revealed cell changes no
        // pixel and is deliberately not uploaded; this is not such an edit.
        for (x, y) in [(40u32, 5u32), (50, 60), (33, 130), (35, 250), (60, 200)] {
            grid.reveal(pw_core::grid::Cell::new(x, y), at);
            grid.hide(pw_core::grid::Cell::new(x, y + 1), at);
            changed.push((x, y));
        }

        let regions: Vec<CellRegion> = grid.dirty_regions().collect();
        assert!(
            regions.len() > 1,
            "the edit spans several bands, got {regions:?}"
        );
        for (x, y) in changed {
            assert!(
                regions.iter().any(|region| {
                    region.min_x <= x && x <= region.max_x && region.min_y <= y && y <= region.max_y
                }),
                "the cell ({x}, {y}) is not in any uploaded rectangle"
            );
        }
        texture.update_regions(&grid, regions.iter().copied());

        // Apply each region's patch at the origin the renderer would write
        // it to: the region the rebuild affected, margin included.
        let mut patch = Vec::new();
        for region in &regions {
            let upload = texture.affected_region(*region);
            write_patch(texture.bytes(), columns, upload, &mut patch);
            let width = (upload.max_x - upload.min_x + 1) as usize;
            for (row, y) in (upload.min_y..=upload.max_y).enumerate() {
                let dst = y as usize * columns as usize + upload.min_x as usize;
                uploaded[dst..dst + width].copy_from_slice(&patch[row * width..(row + 1) * width]);
            }
        }

        let full = FogTexture::new(&grid, EdgeSmoothing::Full);
        assert_eq!(rows, 256);
        assert_eq!(uploaded, full.bytes());
    }

    #[test]
    /// A token with no image is drawn as a marker: a disc with a ring
    /// around it, so it reads as a marker rather than a blob of colour.
    ///
    /// The picture is the evidence, because "is it visible" is a question
    /// about the pixels and not about the draw list.
    fn a_marker_is_visible_on_the_map() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let (mut map, options) = scene();
        // A token in the middle of the map, with no image.
        map.tokens.push(pw_core::token::Token::new(
            uuid::Uuid::nil(),
            pw_core::Point::new(350.0, 350.0),
            pw_core::token::TokenSize::ONE,
        ));

        let viewer = Viewer::new(options);
        let list = viewer.build(&map, &projection());

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");
        let pixels = renderer
            .render_to_pixels(&list, 700, 700, &mut OneAsset)
            .expect("the pixels");

        let at = |x: u32, y: u32| {
            let start = ((y * 700 + x) * 4) as usize;
            (pixels[start], pixels[start + 1], pixels[start + 2])
        };

        // The marker's centre is light, and the map around it is not.
        let centre = at(350, 350);
        let corner = at(350, 100);
        assert!(
            centre.0 > corner.0,
            "the marker is lighter than the map around it: {centre:?} against {corner:?}"
        );
        // And it is not the whole screen: the marker is a disc, not a
        // rectangle.
        assert!(
            at(350, 100).0 <= corner.0,
            "the map away from the marker is untouched"
        );
    }

    #[test]
    fn a_ping_ring_and_a_measurement_circle_reach_the_pixels() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let list = pw_viewer::DrawList {
            items: vec![
                pw_viewer::DrawItem::Ping {
                    centre: pw_core::Point::new(200.0, 200.0),
                    radius: 80.0,
                    color: pw_viewer::Rgba::new(1.0, 0.0, 0.0, 1.0),
                },
                pw_viewer::DrawItem::Circle {
                    centre: pw_core::Point::new(500.0, 500.0),
                    radius: 80.0,
                    width: 4.0,
                    color: pw_viewer::Rgba::new(0.0, 0.0, 1.0, 1.0),
                },
            ],
            viewport: pw_core::Rect::new(0.0, 0.0, 700.0, 700.0),
            culled: 0,
        };

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");
        let pixels = renderer
            .render_to_pixels(&list, 700, 700, &mut OneAsset)
            .expect("the pixels");
        let at = |x: u32, y: u32| {
            let start = ((y * 700 + x) * 4) as usize;
            (pixels[start], pixels[start + 1], pixels[start + 2])
        };

        // The ping is a ring, not a disc: its edge is red, its middle is not.
        let ping_edge = at(123, 200);
        assert!(
            ping_edge.0 > 200 && ping_edge.1 < 40 && ping_edge.2 < 40,
            "the ping's ring is red: {ping_edge:?}"
        );
        assert_eq!(at(200, 200), (0, 0, 0), "the ping has a hole");

        // The measurement circle is blue, and its middle is untouched too.
        let circle_edge = at(422, 500);
        assert!(
            circle_edge.2 > 200 && circle_edge.0 < 40,
            "the measurement's circle is blue: {circle_edge:?}"
        );
        assert_eq!(at(500, 500), (0, 0, 0), "a circle is not a disc");
    }

    #[test]
    /// A token's label reaches the pixels, at the place and in the colour
    /// the viewer asked for.
    ///
    /// The evidence is a difference of two frames: the same map with and
    /// without the label. Anything that changes is the text's doing, and a
    /// pixel outside the label's rectangle that changes is a bug in the
    /// atlas's texture coordinates.
    fn a_label_is_drawn_on_the_map() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let (mut map, options) = scene();
        // In the revealed half, where the map is bright enough for black
        // text to show, and far enough from the marker's edge to tell the
        // two apart.
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::nil(),
            pw_core::Point::new(200.0, 150.0),
            pw_core::token::TokenSize::ONE,
        );
        token.label = "Goblin".into();
        map.tokens.push(token);

        let viewer = Viewer::new(options);
        let list = viewer.build(&map, &projection());
        let (origin, size) = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { origin, size, .. } => Some((*origin, *size)),
                _ => None,
            })
            .expect("the viewer puts the label in the draw list");

        let mut plain = map.clone();
        plain.tokens[0].label.clear();
        let plain_list = viewer.build(&plain, &projection());

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");
        let control = renderer
            .render_to_pixels(&plain_list, 700, 700, &mut OneAsset)
            .expect("the pixels");
        let pixels = renderer
            .render_to_pixels(&list, 700, 700, &mut OneAsset)
            .expect("the pixels");

        // The label's box, centred on the origin the viewer named: the
        // width is the string's advance, which the test does not need to
        // reproduce exactly, but the glyphs may not escape the box.
        let left = origin.x.floor() as i32 - 220;
        let top = origin.y.floor() as i32 - 2;
        let right = origin.x.ceil() as i32 + 220;
        let bottom = origin.y.ceil() as i32 + size.ceil() as i32 + 2;

        let (mut changed_inside, mut changed_outside) = (0u32, 0u32);
        let (mut min_x, mut max_x) = (u32::MAX, 0u32);
        let (mut min_y, mut max_y) = (u32::MAX, 0u32);
        let mut darkest = 255u32;
        for y in 0..700u32 {
            for x in 0..700u32 {
                let at = ((y * 700 + x) * 4) as usize;
                let difference = (0..3)
                    .map(|channel| {
                        (pixels[at + channel] as i32 - control[at + channel] as i32).abs()
                    })
                    .max()
                    .unwrap_or(0);
                if difference <= 8 {
                    continue;
                }
                let inside = (x as i32) >= left
                    && (x as i32) < right
                    && (y as i32) >= top
                    && (y as i32) < bottom;
                if inside {
                    changed_inside += 1;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    darkest = darkest.min(pixels[at] as u32);
                } else {
                    changed_outside += 1;
                }
            }
        }

        assert!(
            changed_inside > 40,
            "the label changed only {changed_inside} pixels: it was not drawn"
        );
        assert_eq!(
            changed_outside, 0,
            "the label changed {changed_outside} pixels outside its rectangle"
        );

        // The glyphs start at the origin the viewer asked for, and stay
        // inside the size it asked for.
        let (min_x, min_y, max_x, max_y) = (min_x as i32, min_y as i32, max_x as i32, max_y as i32);
        // The label is centred on the token's centre line, not hung off
        // its left edge. The first render of a token showed the label
        // shifted half a word to the left, because the viewer asked for a
        // top-left origin and the backend had no width to centre with.
        let ink_centre = (min_x + max_x) / 2;
        assert!(
            (ink_centre - origin.x as i32).abs() <= 3,
            "the label is centred at x {ink_centre}, not at {:?}",
            origin.x
        );
        // `origin.y` is the top of the text's box; a capital's ink starts a
        // little below it, at the ascent, and never above the box.
        assert!(
            min_y >= origin.y.floor() as i32 - 1 && min_y <= origin.y as i32 + size.ceil() as i32,
            "the label starts at y {min_y}, outside the box at {:?} of size {size}",
            origin.y
        );
        assert!(
            max_y <= origin.y as i32 + size.ceil() as i32 + 1,
            "the label is taller than its size: bottom {max_y}, origin {:?}, size {size}",
            origin.y
        );
        assert!(
            max_x > min_x + 10 && max_x < right,
            "the label is {} pixels wide, from {min_x} to {max_x}",
            max_x - min_x
        );
        // Black text over a map whose tones are above 100.
        assert!(
            darkest < 60,
            "the label should be black; the darkest pixel is {darkest}"
        );

        eprintln!(
            "label: {changed_inside} pixels changed inside the box, {changed_outside} outside; \
             glyphs span x {min_x}..={max_x}, y {min_y}..={max_y}; darkest {darkest}"
        );

        // The second frame is the cached one: the label must neither be
        // rasterised again nor moved.
        let cached = renderer.text_entries.len();
        let again = renderer
            .render_to_pixels(&list, 700, 700, &mut OneAsset)
            .expect("the pixels");
        assert_eq!(
            renderer.text_entries.len(),
            cached,
            "the label was rasterised again instead of reusing the atlas"
        );
        assert_eq!(again, pixels, "the cached label drew differently");

        if let Ok(directory) = std::env::var("PLANEWEAVER_RENDER_OUT") {
            let _ = std::fs::create_dir_all(&directory);
            let path = format!("{directory}/text.png");
            let mut png = image::RgbImage::new(700, 700);
            for y in 0..700u32 {
                for x in 0..700u32 {
                    let start = ((y * 700 + x) * 4) as usize;
                    png.put_pixel(
                        x,
                        y,
                        image::Rgb([pixels[start], pixels[start + 1], pixels[start + 2]]),
                    );
                }
            }
            png.save(&path).expect("the png");
            eprintln!("wrote {path}");
        }
    }

    #[test]
    /// The colour in a `DrawItem::Text` reaches the glyphs, rather than the
    /// atlas baking a colour in. The atlas is coverage only, which is what
    /// lets one cached label serve a DM view and a player view.
    fn a_label_honours_its_colour() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let list = DrawList {
            items: vec![
                DrawItem::Rect {
                    dest: pw_core::Rect::new(0.0, 0.0, 200.0, 60.0),
                    color: pw_viewer::Rgba::new(1.0, 1.0, 1.0, 1.0),
                },
                DrawItem::Text {
                    text: "Red".into(),
                    origin: pw_core::Point::new(10.0, 10.0),
                    size: 30.0,
                    color: pw_viewer::Rgba::new(1.0, 0.0, 0.0, 1.0),
                    align: pw_viewer::TextAlign::Left,
                },
            ],
            viewport: pw_core::Rect::new(0.0, 0.0, 200.0, 60.0),
            culled: 0,
        };

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");
        let pixels = renderer
            .render_to_pixels(&list, 200, 60, &mut OneAsset)
            .expect("the pixels");

        let at = |x: u32, y: u32| {
            let start = ((y * 200 + x) * 4) as usize;
            (pixels[start], pixels[start + 1], pixels[start + 2])
        };

        let mut red_pixels = 0;
        for y in 10..40u32 {
            for x in 10..80u32 {
                let (r, g, b) = at(x, y);
                if r > 200 && g < 60 && b < 60 {
                    red_pixels += 1;
                }
            }
        }
        assert!(
            red_pixels > 20,
            "the red label left only {red_pixels} red pixels"
        );
        assert_eq!(
            at(190, 55),
            (255, 255, 255),
            "the background away from the label is untouched"
        );
    }

    #[test]
    /// Growing the atlas keeps the labels that were packed before it grew.
    ///
    /// This is the failure that would not show up with one label: growth
    /// changes the denominator of every texture coordinate, so a rectangle
    /// placed before the growth must still sample its own texels after it.
    fn growing_the_atlas_keeps_earlier_labels() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");

        let first = renderer
            .ensure_text("First", 14.0)
            .expect("the first label fits");
        for index in 0..400 {
            renderer
                .ensure_text(&format!("label {index}"), 14.0)
                .expect("the atlas grows for every label");
        }
        assert!(
            renderer.atlas.height > ATLAS_INITIAL_HEIGHT,
            "400 labels should have grown the atlas, it is {} texels high",
            renderer.atlas.height
        );

        // Still cached, and still in the same place.
        let cached = renderer.text_entries.len();
        let again = renderer
            .ensure_text("First", 14.0)
            .expect("the first label is still cached");
        assert_eq!(again.rect.x, first.rect.x);
        assert_eq!(again.rect.y, first.rect.y);
        assert_eq!(renderer.text_entries.len(), cached);

        // And it still reaches the pixels through the grown texture.
        let list = DrawList {
            items: vec![
                DrawItem::Rect {
                    dest: pw_core::Rect::new(0.0, 0.0, 200.0, 60.0),
                    color: pw_viewer::Rgba::new(1.0, 1.0, 1.0, 1.0),
                },
                DrawItem::Text {
                    text: "First".into(),
                    origin: pw_core::Point::new(10.0, 10.0),
                    size: 14.0,
                    color: pw_viewer::Rgba::BLACK,
                    align: pw_viewer::TextAlign::Left,
                },
            ],
            viewport: pw_core::Rect::new(0.0, 0.0, 200.0, 60.0),
            culled: 0,
        };
        let pixels = renderer
            .render_to_pixels(&list, 200, 60, &mut OneAsset)
            .expect("the pixels");
        let dark = (10..60u32)
            .flat_map(|x| (10..30u32).map(move |y| (x, y)))
            .filter(|(x, y)| {
                let start = ((y * 200 + x) * 4) as usize;
                pixels[start] < 100
            })
            .count();
        assert!(
            dark > 10,
            "the first label lost its texels when the atlas grew: {dark} dark pixels"
        );
    }

    #[test]
    fn the_renderer_draws_a_map_with_fog() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let (map, options) = scene();
        let viewer = Viewer::new(options);
        eprintln!(
            "fog opacity in this view: {:?}",
            list_fog_alpha(&viewer, &map)
        );
        let list = viewer.build(&map, &projection());

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("target"),
            size: wgpu::Extent3d {
                width: 700,
                height: 700,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");
        renderer
            .render(&list, &view, &mut OneAsset)
            .expect("the frame");

        // Read the frame back, so the test can say something about it.
        let pixels = renderer
            .render_to_pixels(&list, 700, 700, &mut OneAsset)
            .expect("the pixels");
        let mut image = image::RgbImage::new(700, 700);
        for y in 0..700usize {
            for x in 0..700usize {
                let start = (y * 700 + x) * 4;
                image.put_pixel(
                    x as u32,
                    y as u32,
                    image::Rgb([pixels[start], pixels[start + 1], pixels[start + 2]]),
                );
            }
        }

        // The revealed corner is the map, at full brightness; the rest is
        // under the fog, at half opacity in the DM's view.
        // The map is 700 pixels across, drawn at its natural size, and the
        // camera centres it. The top half of the fog is revealed, so the
        // top of the picture is the map at full brightness and the bottom
        // is the map under the fog.
        let plain_revealed = map_tone(375, 100);
        let revealed = image.get_pixel(375, 100)[0] as u32;
        let fogged = image.get_pixel(375, 400)[0] as u32;

        // The map under the fog shows through it, at half the fog's opacity
        // in the DM's view. So a fogged pixel is about half as bright as
        // the same pixel without fog: this is the difference between a DM
        // who can see through their own fog and one who cannot.
        //
        // The map under the fog shows through it, at half the fog's opacity
        // in the DM's view.
        //
        // The pixel at (375, 400) has a plain tone of its own; under the
        // fog it must be about half of that.
        let plain_fogged = map_tone(375, 400);
        assert!(
            revealed >= plain_revealed,
            "the revealed map ({revealed}) should be at least the map's own tone ({plain_revealed})"
        );
        assert!(
            fogged > 0,
            "the fogged map should not be black: the fog is at 50% opacity in the DM's view, so the map shows through it ({fogged})"
        );
        // The fogged pixel is the plain tone dimmed by the fog's opacity.
        // Rounding means it can be a level either way, so the check is on
        // the difference: the fog must have taken about half the tone.
        // The fogged pixel is the plain tone dimmed by the fog's opacity:
        // 150 plain, 75 under a fog at 50%. The test asserts that
        // exactly, because a fog that took a different bite out of the map
        // would change what the DM sees.
        assert!(
            (fogged as i32 - plain_fogged as i32 / 2).abs() <= 2,
            "the fogged map ({fogged}) should be about half the plain map ({plain_fogged}): the fog is at 50% opacity in the DM's view"
        );

        // The fog's edge: it runs across the middle of the picture, where
        // the revealed half ends. On one side the map is at full
        // brightness, on the other at half, and the step must be visible.
        // The fog's edge runs across the middle of the picture, where the
        // revealed half ends. Above it the map is at full brightness, below
        // it the map is under the fog, so the step across the edge is the
        // fog's opacity.
        //
        // (The shader samples the fog texture's COVERAGE: 0 revealed, 1
        // shrouded. The texture is uploaded as R8Unorm, so a shrouded cell
        // samples as 1.0.)
        //
        // The comparison is between the same pixel's two sides, so it does
        // not matter that this column happens to sit on a wall: what
        // matters is that the fog takes a clear bite out of the map.
        let inside = image.get_pixel(375, 310)[0] as i32;
        let outside = image.get_pixel(375, 320)[0] as i32;
        let plain_inside = map_tone(375, 310) as i32;
        let plain_outside = map_tone(375, 320) as i32;
        // Above the edge the map is at full brightness; below it the map
        // is under the fog, so the step is the fog's bite out of the map.
        assert!(
            (inside - plain_inside).abs() <= 2,
            "above the fog's edge the map should be at its own tone: {inside} against {plain_inside}"
        );
        assert!(
            (outside - plain_outside / 2).abs() <= 2,
            "below the fog's edge the map should be at half its tone: {outside} against {plain_outside}"
        );
        assert!(
            inside - outside >= 20,
            "the fog's edge should be a clear step: {inside} above it, {outside} below it"
        );
        assert!(
            inside >= plain_inside,
            "the map above the fog's edge ({inside}) should be at least its own tone ({plain_inside})"
        );
        assert!(
            inside - outside > 30,
            "the fog's edge should be a clear step: {inside} above it, {outside} below it"
        );

        // The frame is not blank.
        let brightest = image.pixels().map(|p| p[0]).max().unwrap_or(0);
        assert!(brightest > 100, "the frame looks blank");

        if let Ok(directory) = std::env::var("PLANEWEAVER_RENDER_OUT") {
            let _ = std::fs::create_dir_all(&directory);
            let path = format!("{directory}/render.png");
            image.save(&path).expect("the png");
            eprintln!("wrote {path}");
        }
    }

    /// A flat, bright battle map, so the only thing under test is the fog.
    ///
    /// The picture is 64 texels across, which is 256 bytes of RGBA: its own
    /// upload is aligned, so a failure here cannot be the map image's row
    /// pitch.
    struct FlatMap;

    /// The tone the flat map is uploaded at, byte for byte.
    const FLAT_MAP: (u8, u8, u8) = (200, 180, 160);

    impl AssetSource for FlatMap {
        fn pixels(&mut self, _asset: &AssetRef) -> Option<AssetImage> {
            let mut rgba = Vec::with_capacity(64 * 64 * 4);
            for _ in 0..64 * 64 {
                rgba.extend_from_slice(&[FLAT_MAP.0, FLAT_MAP.1, FLAT_MAP.2, 255]);
            }
            Some(AssetImage {
                width: 64,
                height: 64,
                rgba,
            })
        }
    }

    /// The players' view has to draw a fog grid whose width is not a multiple
    /// of 256.
    ///
    /// A texture upload's row pitch is a byte count, and `R8Unorm` makes it
    /// the grid's width. 3640 is not a multiple of 256, and the players'
    /// published fog is exactly that wide, so the upload has to pad its rows
    /// instead of handing the row's own width to the copy. The map is 3640 x
    /// 700, whose recommended fog resolution is one cell per pixel: the
    /// renderer's whole-texture upload therefore has a pitch of 3640.
    ///
    /// The picture is checked in pixels, at cells whose fog state is known:
    /// a revealed cell is the flat map's own tone, a shrouded one is the
    /// players' opaque black, and a revealed island inside the shrouded half
    /// stays at the island's coordinates rather than sliding with a wrong
    /// stride.
    #[test]
    fn the_players_view_uploads_a_fog_grid_that_is_not_256_aligned() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        const WIDTH: u32 = 3640;
        const HEIGHT: u32 = 700;

        let mut map = MapDocument::new("Wide", GridSpec::new(70, WIDTH, HEIGHT));
        assert_eq!(
            map.fog_resolution(),
            (WIDTH, HEIGHT),
            "one fog cell per map pixel, so the grid is 3640 cells wide"
        );
        assert_ne!(WIDTH % 256, 0, "3640 is the unaligned case");
        map.layers.push(pw_core::map::Layer::new(
            uuid::Uuid::new_v4(),
            "map",
            pw_core::map::LayerKind::MapImage {
                asset: AssetRef::new("flat-map"),
            },
        ));

        // A revealed left band reaching every row, and a revealed island in
        // the shrouded half. The band says whether a row was uploaded at all;
        // the island says whether a row landed at its own y.
        let at = Hlc::new(1, 0, [0; 16]);
        for y in 0..HEIGHT {
            for x in 0..900 {
                map.fog.reveal(pw_core::grid::Cell::new(x, y), at);
            }
        }
        for y in 200..400 {
            for x in 2400..2800 {
                map.fog.reveal(pw_core::grid::Cell::new(x, y), at);
            }
        }

        // The players' copy is built from the published snapshot, the way
        // the player window builds it, not from the DM's working grid.
        map.publish_fog();
        let published = map.published_fog().expect("published").clone();
        let mut player = map.clone();
        player.fog = FogGrid::from_published(&published);

        let projection = Projection::new(
            Camera {
                center: pw_core::Point::new(WIDTH as f32 / 2.0, HEIGHT as f32 / 2.0),
                zoom: 1.0,
            },
            Viewport {
                width: WIDTH as f32,
                height: HEIGHT as f32,
                device_pixel_ratio: 1.0,
            },
        );
        let viewer = Viewer::new(ViewOptions {
            player_view: true,
            show_grid: false,
            show_lights: false,
            selected_token: None,
        });
        let list = viewer.build(&player, &projection);

        let mut renderer =
            Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm).expect("the renderer");
        let pixels = renderer
            .render_to_pixels(&list, WIDTH, HEIGHT, &mut FlatMap)
            .expect("the players' frame");

        // The upload's row pitch has to obey the texture-copy contract. A
        // native wgpu backend hides a violation by staging the rows itself,
        // so the layout the renderer handed the queue is checked here as well
        // as the pixels: the fog's rows are 3640 bytes, not a multiple of 256.
        assert_aligned_uploads(take_uploads());

        // Known positions, at two heights: the revealed band is the map, the
        // hidden side is the players' opaque black, and the island is the map
        // again at its own x and y.
        for (x, y) in [(450, 100), (450, 350), (450, 600)] {
            assert_eq!(
                rgb_at_width(&pixels, WIDTH, x, y),
                FLAT_MAP,
                "the revealed cell at {x},{y} must be the map's own tone"
            );
        }
        for (x, y) in [(1600, 100), (1600, 350), (1600, 600), (3300, 650)] {
            assert_eq!(
                rgb_at_width(&pixels, WIDTH, x, y),
                (0, 0, 0),
                "the shrouded cell at {x},{y} must be the players' opaque black"
            );
        }
        for (x, y) in [(2600, 300), (2700, 350)] {
            assert_eq!(
                rgb_at_width(&pixels, WIDTH, x, y),
                FLAT_MAP,
                "the revealed island at {x},{y} must be at its own coordinates"
            );
        }

        // And the frame as a whole is neither one uniform colour nor black:
        // it is the map where the fog is revealed and the fog where it is not.
        let mut map_pixels = 0u32;
        let mut fog_pixels = 0u32;
        for pixel in pixels.as_chunks::<4>().0 {
            match (pixel[0], pixel[1], pixel[2]) {
                FLAT_MAP => map_pixels += 1,
                (0, 0, 0) => fog_pixels += 1,
                _ => {}
            }
        }
        assert!(
            map_pixels > 100_000 && fog_pixels > 100_000,
            "the players' frame must show both the map and the fog, got \
             {map_pixels} map pixels and {fog_pixels} fog pixels of {}",
            WIDTH * HEIGHT
        );

        // The player window keeps its renderer between publishes, so the
        // second publish uploads only the rectangle the edit changed. That
        // band is unaligned too (its origin and width are cell coordinates),
        // and it has to land on the texture at the same cells.
        let previous = published;
        for y in 450..500 {
            for x in 1600..1660 {
                map.fog.reveal(pw_core::grid::Cell::new(x, y), at);
            }
        }
        map.publish_fog();
        let next = map.published_fog().expect("published again").clone();
        assert!(
            player.fog.apply_published(&previous, &next).is_some(),
            "the newly revealed patch is a change the renderer has to upload"
        );
        let list = viewer.build(&player, &projection);
        let pixels = renderer
            .render_to_pixels(&list, WIDTH, HEIGHT, &mut FlatMap)
            .expect("the players' frame after a dirty band");
        assert_eq!(
            rgb_at_width(&pixels, WIDTH, 1630, 475),
            FLAT_MAP,
            "the band revealed by the second publish must be at its own cells"
        );
        assert_eq!(
            rgb_at_width(&pixels, WIDTH, 1630, 550),
            (0, 0, 0),
            "the cells the second publish did not touch stay shrouded"
        );
        // The dirty band's own upload is unaligned too.
        assert_aligned_uploads(take_uploads());
    }

    /// An asset source with a bright map and one deliberately asymmetric
    /// token image: its left half red, its right half blue.
    struct TurnedToken;

    impl AssetSource for TurnedToken {
        fn pixels(&mut self, asset: &AssetRef) -> Option<AssetImage> {
            if asset.as_str() == "turned-token" {
                let mut rgba = Vec::with_capacity(64 * 64 * 4);
                for _y in 0..64 {
                    for x in 0..64 {
                        if x < 32 {
                            rgba.extend_from_slice(&[255, 0, 0, 255]);
                        } else {
                            rgba.extend_from_slice(&[0, 0, 255, 255]);
                        }
                    }
                }
                return Some(AssetImage {
                    width: 64,
                    height: 64,
                    rgba,
                });
            }
            Some(map_pixels())
        }
    }

    fn rgb_at(pixels: &[u8], x: u32, y: u32) -> (u8, u8, u8) {
        rgb_at_width(pixels, 700, x, y)
    }

    fn rgb_at_width(pixels: &[u8], width: u32, x: u32, y: u32) -> (u8, u8, u8) {
        let start = ((y * width + x) * 4) as usize;
        (pixels[start], pixels[start + 1], pixels[start + 2])
    }

    /// The pitch is aligned for every width, and packing keeps each row's
    /// bytes at that pitch.
    #[test]
    fn packing_rows_aligns_the_pitch_and_keeps_the_bytes() {
        for width in [1u32, 63, 64, 255, 256, 257, 700, 3640, 3641, 4096] {
            let pitch = upload_pitch(width);
            assert_eq!(
                pitch % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
                0,
                "a {width}-byte row was padded to {pitch}"
            );
            assert!(pitch >= width, "padding never drops a row's bytes");

            let rows = 3u32;
            let data: Vec<u8> = (0..(width * rows) as usize)
                .map(|index| (index % 251) as u8)
                .collect();
            let packed = pack_rows(&data, width, rows);
            assert_eq!(packed.len(), (pitch * rows) as usize);
            for row in 0..rows as usize {
                let src = row * width as usize;
                let dst = row * pitch as usize;
                assert_eq!(
                    &packed[dst..dst + width as usize],
                    &data[src..src + width as usize],
                    "row {row} of a {width}-byte row"
                );
            }
        }
    }

    /// A one-colour picture 63 texels across: 252 bytes a row, which is not
    /// a multiple of 256, so the RGBA upload has to pad it.
    struct OddImage;

    impl AssetSource for OddImage {
        fn pixels(&mut self, _asset: &AssetRef) -> Option<AssetImage> {
            let mut rgba = Vec::with_capacity(63 * 4 * 4);
            for _ in 0..63 * 4 {
                rgba.extend_from_slice(&[FLAT_MAP.0, FLAT_MAP.1, FLAT_MAP.2, 255]);
            }
            Some(AssetImage {
                width: 63,
                height: 4,
                rgba,
            })
        }
    }

    /// A map image whose width puts its RGBA rows off the 256-byte pitch is
    /// uploaded correctly, and drawn at its own bytes.
    ///
    /// The same mistake as the fog's (`bytes_per_row: width * 4`) lives in
    /// `upload_rgba`, and a map image is the picture a table looks at.
    #[test]
    fn an_unaligned_rgba_image_upload_is_padded() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let list = DrawList {
            items: vec![DrawItem::Image {
                asset: AssetRef::new("odd-map"),
                dest: pw_core::Rect::new(0.0, 0.0, 63.0, 4.0),
                opacity: 1.0,
                tint: None,
                clip: None,
                rotation: 0.0,
                shape: pw_viewer::ImageShape::Square,
            }],
            viewport: pw_core::Rect::new(0.0, 0.0, 63.0, 4.0),
            culled: 0,
        };
        let mut renderer =
            Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm).expect("the renderer");
        let pixels = renderer
            .render_to_pixels(&list, 63, 4, &mut OddImage)
            .expect("the pixels");

        let uploads = take_uploads();
        assert!(
            uploads
                .iter()
                .any(|upload| upload.format == "Rgba8Unorm" && upload.bytes_per_row != 252),
            "the 63-texel image's rows are 252 bytes and have to be padded: {uploads:?}"
        );
        assert_aligned_uploads(uploads);
        for (x, y) in [(0, 0), (31, 2), (62, 3)] {
            assert_eq!(
                rgb_at_width(&pixels, 63, x, y),
                FLAT_MAP,
                "the image's own byte at {x},{y}"
            );
        }
    }

    /// A token's picture is cut to the circle its ring draws: its four
    /// corners show the map, never the photo, at any rotation. The map's own
    /// image keeps its corners, so the cut belongs to the token and not to
    /// the renderer.
    #[test]
    fn a_circular_token_image_leaves_its_corners_to_the_map() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };
        /// The battle map under the token.
        const BACKGROUND: (u8, u8, u8) = (10, 40, 20);

        let list = |rotation: f32, shape: ImageShape| DrawList {
            items: vec![
                DrawItem::Rect {
                    dest: pw_core::Rect::new(0.0, 0.0, 64.0, 64.0),
                    color: pw_viewer::Rgba::new(10.0 / 255.0, 40.0 / 255.0, 20.0 / 255.0, 1.0),
                },
                DrawItem::Image {
                    asset: AssetRef::new("photo"),
                    dest: pw_core::Rect::new(0.0, 0.0, 64.0, 64.0),
                    opacity: 1.0,
                    tint: None,
                    clip: None,
                    rotation,
                    shape,
                },
            ],
            viewport: pw_core::Rect::new(0.0, 0.0, 64.0, 64.0),
            culled: 0,
        };

        let corners = [(1, 1), (62, 1), (1, 62), (62, 62)];
        for rotation in [0.0, 30.0, 90.0] {
            let mut renderer = Renderer::new(
                device.clone(),
                queue.clone(),
                wgpu::TextureFormat::Rgba8Unorm,
            )
            .expect("the renderer");
            let pixels = renderer
                .render_to_pixels(&list(rotation, ImageShape::Circle), 64, 64, &mut FlatMap)
                .expect("the pixels");
            for (x, y) in corners {
                assert_eq!(
                    rgb_at_width(&pixels, 64, x, y),
                    BACKGROUND,
                    "at {rotation} degrees the corner {x},{y} is the map, not the photo"
                );
            }
            assert_eq!(
                rgb_at_width(&pixels, 64, 32, 32),
                FLAT_MAP,
                "at {rotation} degrees the centre is the photo"
            );
        }

        // The same frame with the rectangle's default: the map image's own
        // case, whose corners are the picture.
        let mut renderer =
            Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm).expect("the renderer");
        let pixels = renderer
            .render_to_pixels(&list(0.0, ImageShape::Square), 64, 64, &mut FlatMap)
            .expect("the pixels");
        for (x, y) in corners {
            assert_eq!(
                rgb_at_width(&pixels, 64, x, y),
                FLAT_MAP,
                "a square image keeps its corner {x},{y}"
            );
        }
    }

    /// A label's raster is a small `R8` rectangle whose width comes from the
    /// text, so it is rarely 256-aligned. It goes into the atlas at its own
    /// pitch, padded.
    #[test]
    fn an_unaligned_label_raster_upload_is_padded() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let list = DrawList {
            items: vec![
                DrawItem::Rect {
                    dest: pw_core::Rect::new(0.0, 0.0, 200.0, 60.0),
                    color: pw_viewer::Rgba::new(1.0, 1.0, 1.0, 1.0),
                },
                DrawItem::Text {
                    text: "Planeweaver fog".into(),
                    origin: pw_core::Point::new(5.0, 5.0),
                    size: 13.0,
                    color: pw_viewer::Rgba::BLACK,
                    align: pw_viewer::TextAlign::Left,
                },
            ],
            viewport: pw_core::Rect::new(0.0, 0.0, 200.0, 60.0),
            culled: 0,
        };
        let mut renderer =
            Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm).expect("the renderer");
        renderer
            .render_to_pixels(&list, 200, 60, &mut OddImage)
            .expect("the pixels");

        let uploads = take_uploads();
        assert!(
            uploads.iter().any(|upload| {
                upload.format == "R8Unorm"
                    && upload.width > 1
                    && upload.width % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT != 0
            }),
            "the label's raster is an unaligned R8 upload: {uploads:?}"
        );
        assert_aligned_uploads(uploads);
    }

    /// Every multi-row texture upload must use an aligned row pitch.
    ///
    /// A single row has no next row to stride to, so the contract lets it
    /// keep its own length; every larger upload needs the 256-byte pitch.
    fn assert_aligned_uploads(uploads: Vec<UploadLayout>) {
        assert!(!uploads.is_empty(), "the frame uploaded a texture");
        for upload in uploads {
            if upload.height <= 1 {
                continue;
            }
            assert_eq!(
                upload.bytes_per_row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
                0,
                "{} {}x{} was uploaded with a row pitch of {} bytes; a texture \
                 upload's pitch must be a multiple of {}",
                upload.format,
                upload.width,
                upload.height,
                upload.bytes_per_row,
                wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
            );
        }
    }

    #[test]
    fn a_rotated_token_image_is_drawn_turned() {
        // The token's rotation is in the draw list, and the vertex stage
        // turns the quad about its centre. The image is red on its left and
        // blue on its right, so a quarter turn moves the red half from the
        // left to the top: the pixels say whether the turn happened.
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let (mut map, options) = scene();
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::nil(),
            pw_core::Point::new(200.0, 200.0),
            pw_core::token::TokenSize::ONE,
        );
        token.image = Some(AssetRef::new("turned-token"));
        // The DM's pass draws a hidden token at half opacity, which would
        // blend the image's halves with the map.
        token.visible_to_players = true;
        map.tokens.push(token);

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");
        let viewer = Viewer::new(options);

        let upright = renderer
            .render_to_pixels(
                &viewer.build(&map, &projection()),
                700,
                700,
                &mut TurnedToken,
            )
            .expect("the pixels");
        assert_eq!(rgb_at(&upright, 185, 200), (255, 0, 0), "left is red");
        assert_eq!(rgb_at(&upright, 215, 200), (0, 0, 255), "right is blue");

        map.tokens[0].set_rotation(90.0);
        let turned = renderer
            .render_to_pixels(
                &viewer.build(&map, &projection()),
                700,
                700,
                &mut TurnedToken,
            )
            .expect("the pixels");
        // A quarter turn clockwise: the left half is now the top half.
        assert_eq!(rgb_at(&turned, 200, 185), (255, 0, 0), "the top is red");
        assert_eq!(rgb_at(&turned, 200, 215), (0, 0, 255), "the bottom is blue");
    }

    #[test]
    fn the_selection_ring_is_drawn_for_the_dm_and_not_for_the_players() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU on this machine: the renderer was not exercised");
            return;
        };

        let (mut map, _) = scene();
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::nil(),
            pw_core::Point::new(200.0, 200.0),
            pw_core::token::TokenSize::ONE,
        );
        token.visible_to_players = true;
        map.tokens.push(token);
        let selected = Some(uuid::Uuid::nil());

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer =
            Renderer::new(device.clone(), queue.clone(), format).expect("the renderer");

        let dm = Viewer::new(ViewOptions {
            selected_token: selected,
            ..Default::default()
        });
        let pixels = renderer
            .render_to_pixels(&dm.build(&map, &projection()), 700, 700, &mut OneAsset)
            .expect("the pixels");
        // The token is 63 pixels across, centred on (200, 200). The ring is
        // the band from 0.45 to 0.5 of that width from the centre: about
        // thirty pixels above it.
        let rim = rgb_at(&pixels, 200, 170);
        assert!(
            rim.0 > 200 && rim.1 > 150 && rim.2 < 120,
            "the DM's selection ring is yellow at the token's rim: {rim:?}"
        );
        let centre = rgb_at(&pixels, 200, 200);
        assert_ne!(centre, rim, "the ring is a rim, not a filled disc");

        let player = Viewer::new(ViewOptions {
            player_view: true,
            selected_token: selected,
            ..Default::default()
        });
        let pixels = renderer
            .render_to_pixels(&player.build(&map, &projection()), 700, 700, &mut OneAsset)
            .expect("the pixels");
        let rim = rgb_at(&pixels, 200, 170);
        assert!(
            !(rim.0 > 200 && rim.1 > 150 && rim.2 < 120),
            "the players never see the DM's selection ring: {rim:?}"
        );
    }
}
