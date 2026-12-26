//! Draw into a texture owned by Slint's device. The stars and both tables stay
//! on the GPU. Only the viewport and clock change each frame.

use super::{
    phase, Random, ARMS, INNER, LANES, OUTER, RING, ROWS, SPAN, SWEEP, SWELL, TABLE, TILT, TURNS,
    VIEW, WIND,
};
use crate::app::HorizonView;
use slint::wgpu_30::wgpu::{self, util::DeviceExt};
use slint::{Color, Image};

pub(super) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bindings: wgpu::BindGroup,
    seeds: wgpu::Buffer,
    frame: wgpu::Buffer,
}

/// The most stars drawn. A window gets as many as its size calls for.
const STARS: u32 = 4096;
/// One star for this many logical pixels of the page.
const SKY: f32 = 1100.;

fn texture(
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("Horizon"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

/// The table's values are from 0 to 1. Ones too small for a half are far outside the disk.
fn half(value: f32) -> u16 {
    if value < 6.2e-5 {
        return 0;
    }
    ((value.to_bits() - (112 << 23) + (1 << 12)) >> 13) as u16
}

impl Renderer {
    pub(super) fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let source = format!(
            "const RING = {RING:?};\nconst SPAN = {SPAN:?};\nconst INNER = {INNER:?};\n\
             const OUTER = {OUTER:?};\nconst TURNS = {TURNS:?};\nconst TABLE = {TABLE}.0;\n\
             const ARMS = {ARMS:?};\nconst SWEEP = {SWEEP:?};\nconst WIND = {WIND:?};\n\
             const SWELL = {SWELL:?};\n\
             const TILT = vec2f({:?}, {:?});\nconst VIEW = vec2f({:?}, {:?});\n\
             const LANES = vec3f({:?}, {:?}, {:?});\nconst ROWS = vec3f({}.0, {}.0, {}.0);\n{}",
            TILT[0],
            TILT[1],
            VIEW[0],
            VIEW[1],
            LANES[0],
            LANES[1],
            LANES[2],
            ROWS[0],
            ROWS[1],
            ROWS[2],
            include_str!("horizon.wgsl"),
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Horizon"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Horizon"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: None,
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4],
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: None,
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Horizon viewport and clock"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let upload = |format, bytes: &[u8]| {
            let size = TABLE as u32;
            device
                .create_texture_with_data(
                    &queue,
                    &texture(size, size, format),
                    Default::default(),
                    bytes,
                )
                .create_view(&Default::default())
        };
        let rays: Vec<u16> = super::rays().into_iter().map(half).collect();
        let rays = upload(wgpu::TextureFormat::R16Float, bytemuck::cast_slice(&rays));
        let lanes = upload(wgpu::TextureFormat::R8Unorm, &super::lanes());
        let sampler = |mode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: mode,
                address_mode_v: mode,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        };
        let clamped = sampler(wgpu::AddressMode::ClampToEdge);
        let wrapped = sampler(wgpu::AddressMode::Repeat);
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Horizon"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&rays),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&lanes),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&clamped),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&wrapped),
                },
            ],
        });
        // Position, tint and brightness. A few bright stars among many faint ones, two in
        // five of them gathered along the plane of the disk. The last seed is the hole.
        let mut random = Random(0x1234_5679);
        let mut seeds: Vec<[f32; 4]> = (0..STARS)
            .map(|i| {
                let bright = 0.1 + 0.95 * random.unit().powi(7);
                let (along, tint) = (random.unit(), random.unit());
                if i % 5 < 2 {
                    [along, 0.5 + 0.075 * random.spread(), tint, 0.7 * bright]
                } else {
                    [along, random.unit(), tint, bright]
                }
            })
            .collect();
        seeds.push([0., 0., 0., -1.]);
        let seeds = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Horizon stars"),
            contents: bytemuck::cast_slice(&seeds),
            usage: wgpu::BufferUsages::VERTEX,
        });
        Self {
            device,
            queue,
            pipeline,
            bindings,
            seeds,
            frame,
        }
    }

    pub(super) fn frame(
        &mut self,
        ms: i32,
        page: Color,
        view: HorizonView,
        target: &mut Option<wgpu::Texture>,
    ) -> Image {
        let width = view.width.max(1) as u32;
        let height = view.height.max(1) as u32;
        let limit = self.device.limits().max_texture_dimension_2d;
        let scale = (limit as f32 / width.max(height) as f32).min(1.);
        let width = ((width as f32 * scale).round() as u32).max(1);
        let height = ((height as f32 * scale).round() as u32).max(1);
        if target
            .as_ref()
            .is_none_or(|t| (t.width(), t.height()) != (width, height))
        {
            let mut desc = texture(width, height, wgpu::TextureFormat::Rgba8Unorm);
            desc.usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
            *target = Some(self.device.create_texture(&desc));
        }
        let output = target.as_ref().unwrap();
        // Stars grow with a dense display instead of multiplying.
        let density = (view.density * scale).max(0.1);
        let params = [
            [
                width as f32,
                height as f32,
                view.size.max(0) as f32 * scale,
                view.center_y as f32 * scale,
            ],
            [
                ms as f32,
                phase(ms, view.period),
                u8::from(super::is_light(page)) as f32,
                density,
            ],
        ];
        self.queue
            .write_buffer(&self.frame, 0, bytemuck::cast_slice(&params));
        let area = width as f32 * height as f32 / (density * density);
        let stars = ((area / SKY) as u32).min(STARS);
        let channel = |v: u8| f64::from(v) / 255.;
        let page = wgpu::Color {
            r: channel(page.red()),
            g: channel(page.green()),
            b: channel(page.blue()),
            a: 1.,
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Horizon"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(page),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bindings, &[]);
            pass.set_vertex_buffer(0, self.seeds.slice(..));
            pass.draw(0..4, 0..stars);
            if view.size > 0 {
                pass.draw(0..4, STARS..STARS + 1);
            }
        }
        self.queue.submit([encoder.finish()]);
        Image::try_from(output.clone()).expect("RGBA8 render target with texture binding")
    }
}
