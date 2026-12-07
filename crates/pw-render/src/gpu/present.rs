//! The present path for a shell that cannot draw with this renderer's device.
//!
//! GPUI owns its own device and accepts no foreign texture, so the map reaches
//! it as bytes: this module renders the draw list into a texture of its own,
//! reads the pixels back, and hands them to the shell. That copy is the price
//! of the shell, and this is the cheapest form of it inside the architecture.
//!
//! Three things are deliberately different from the one-shot
//! [`super::Renderer::render_to_pixels`]:
//!
//! * The target is **`Bgra8Unorm`**, the channel order GPUI's atlas stores a
//!   picture in. The bytes are identical to rendering in RGBA and swapping R
//!   and B; the difference is that the swap never happens. It is a format, not
//!   a colour space: `Bgra8Unorm` is the linear format GPUI's own atlas uses
//!   (`Bgra8Unorm`, not `Bgra8UnormSrgb`), so the colour chain is untouched.
//!
//!   "Untouched" is the whole point, and it is a decision with a test rather
//!   than a default: the texture is uploaded as the file's sRGB bytes and the
//!   shader composites them in that space, so the target has to **store** them
//!   as they are. An `Bgra8UnormSrgb` target would decode the destination,
//!   blend in linear light and encode the result, and the map would come out
//!   lighter than its file (244 -> 250) with the DM's half-opacity fog turned
//!   into a linear-space veil. `tests/colour_chain.rs` proves that every
//!   8-bit value survives the chain unchanged.
//! * The texture and the staging buffer are **allocated once per size** and
//!   reused, so a frame does not create two GPU objects and throw them away.
//! * The mapped range is copied **straight into the caller's `Vec`**, with the
//!   row padding removed in the same pass, instead of being copied into a
//!   `Vec` and then walked again to swap bytes.
//!
//! What it cannot remove is the read: the mapped range is only valid until it
//! is unmapped, and GPUI's image takes ownership of the bytes, so one pass
//! over the frame's memory into a `Vec` is unavoidable here.

use std::time::{Duration, Instant};

use pw_viewer::DrawList;

use super::{AssetSource, Renderer};
use crate::RenderError;

/// The default target: GPUI's polychrome atlas is `Bgra8Unorm`.
///
/// See `gpui`'s `blade_atlas.rs`: `AtlasTextureKind::Polychrome` is
/// `Bgra8Unorm`. Handing it the same channel order is what removes the swap.
pub const PRESENT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// What one presented frame cost, split the way a frame budget is read.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameCost {
    /// Encoding and submitting the map pass.
    pub render: Duration,
    /// Blocking until the GPU finished the pass and the copy to the buffer.
    pub wait: Duration,
    /// The mapped bytes copied into the caller's `Vec`.
    pub copy: Duration,
}

impl FrameCost {
    pub fn total(&self) -> Duration {
        self.render + self.wait + self.copy
    }
}

/// A reusable render target plus staging buffer for the readback path.
///
/// One per window and size: the DM's window and the players' window each own
/// one, because they draw different frames.
pub struct PresentPath {
    pipeline: wgpu::RenderPipeline,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    buffer: wgpu::Buffer,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    /// The copy's row pitch: `width * 4` rounded up to the 256-byte
    /// alignment `copy_texture_to_buffer` requires.
    padded: u32,
}

impl PresentPath {
    /// Build the path from the renderer whose shader and bind group layout it
    /// draws with, into [`PRESENT_FORMAT`].
    pub fn new(renderer: &Renderer) -> Self {
        Self::with_format(renderer, PRESENT_FORMAT)
    }

    /// The same, into a named format.
    ///
    /// A pipeline is bound to the format of its target, so the renderer's own
    /// pipeline (built for the window's surface) cannot draw here. The shader
    /// and the bind group layout are the renderer's, so a draw list means the
    /// same thing on either path.
    ///
    /// The *channel order* must be BGRA, because that is what GPUI's atlas
    /// stores. The *encoding* - `Bgra8Unorm` or `Bgra8UnormSrgb` - has to be
    /// whatever the RGBA path it replaces writes, so a change to the colour
    /// chain decides it here and nowhere else. Nothing in this module mixes
    /// or converts colour.
    pub fn with_format(renderer: &Renderer, format: wgpu::TextureFormat) -> Self {
        assert!(
            matches!(
                format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
            ),
            "the shell's picture reaches GPUI in BGRA: {format:?} is not an atlas format"
        );
        let device = &renderer.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("planeweaver-present-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shader.wgsl").into()),
        });
        // The renderer's own layout, so the bind groups it builds per draw are
        // valid for this pipeline too.
        let layout = renderer.pipeline.get_bind_group_layout(0);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("planeweaver-present-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("planeweaver-present-pipeline"),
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

        // A size that is replaced by the first frame; the objects below only
        // exist so the struct has no `Option` on the hot path.
        let (width, height, padded) = (1, 1, 256);
        let (texture, view) = Self::target(device, width, height, format);
        let buffer = Self::staging(device, padded, height);
        Self {
            pipeline,
            texture,
            view,
            buffer,
            format,
            width,
            height,
            padded,
        }
    }

    fn target(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("planeweaver-present"),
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
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn staging(device: &wgpu::Device, padded: u32, height: u32) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("planeweaver-present-readback"),
            size: (padded as u64) * (height as u64),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    }

    /// The size the target is currently allocated for.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Render a draw list and return the frame as BGRA8 bytes.
    ///
    /// The bytes are a fresh `Vec`: GPUI's `RenderImage` takes ownership of the
    /// frame, so it cannot be a buffer this path keeps.
    pub fn pixels(
        &mut self,
        renderer: &mut Renderer,
        list: &DrawList<'_>,
        width: u32,
        height: u32,
        assets: &mut dyn AssetSource,
    ) -> Result<(Vec<u8>, FrameCost), RenderError> {
        if (width, height) != (self.width, self.height) {
            let (texture, view) = Self::target(&renderer.device, width, height, self.format);
            let padded = width * 4;
            let padded = padded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
                * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            self.texture = texture;
            self.view = view;
            self.buffer = Self::staging(&renderer.device, padded, height);
            self.width = width;
            self.height = height;
            self.padded = padded;
        }

        let started = Instant::now();
        renderer.render_with(list, &self.view, assets, &self.pipeline)?;
        let render = started.elapsed();

        let mut encoder = renderer
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("planeweaver-present-copy"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        renderer.queue.submit(Some(encoder.finish()));

        let waiting = Instant::now();
        let slice = self.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| RenderError::Device(error.to_string()))?;
        let wait = waiting.elapsed();

        let data = slice
            .get_mapped_range()
            .map_err(|error| RenderError::Device(error.to_string()))?;
        let bytes_per_row = (width * 4) as usize;
        let copying = Instant::now();
        let mut pixels = Vec::with_capacity(bytes_per_row * height as usize);
        if self.padded as usize == bytes_per_row {
            // The common case at 1280, 1920 and 2560 wide: the pitch is
            // already aligned, so the frame is one contiguous copy.
            pixels.extend_from_slice(&data[..bytes_per_row * height as usize]);
        } else {
            for row in 0..height as usize {
                let start = row * self.padded as usize;
                pixels.extend_from_slice(&data[start..start + bytes_per_row]);
            }
        }
        let copy = copying.elapsed();
        drop(data);
        self.buffer.unmap();

        Ok((pixels, FrameCost { render, wait, copy }))
    }
}
