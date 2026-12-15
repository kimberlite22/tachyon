//! Draw into a texture owned by Slint's device. Only the light positions and
//! intensities cross the bus each frame, never a readback or a full bitmap.

use super::{Lights, Scene, COS, HEIGHT, SIN, SIZE, WIDTH};
use slint::wgpu_30::wgpu::{self, util::DeviceExt};
use slint::{Color, Image};

pub(super) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    artwork: Option<Artwork>,
    instances: Vec<[f32; 4]>,
    buffer: wgpu::Buffer,
}

struct Artwork {
    page: Color,
    light: bool,
    bindings: wgpu::BindGroup,
}

fn texture(width: u32, height: u32) -> wgpu::TextureDescriptor<'static> {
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
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

impl Renderer {
    pub(super) fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("horizon.wgsl"));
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
        let buffer = Self::instance_buffer(&device, 4096);
        Self {
            device,
            queue,
            pipeline,
            artwork: None,
            instances: Vec::new(),
            buffer,
        }
    }

    fn instance_buffer(device: &wgpu::Device, count: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Horizon lights"),
            size: (count * 16) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn upload(&self, page: Color) -> Artwork {
        let (backdrop, light) = Scene::sky(page);
        // Keep the reveal time in the opaque sky's spare channel in 5 ms units.
        let mut sky: Vec<[u8; 4]> = backdrop
            .as_slice()
            .iter()
            .map(|p| [p.r, p.g, p.b, 0])
            .collect();
        for (i, t) in Scene::ignition().enumerate() {
            let at = i / SIZE * WIDTH + (WIDTH - SIZE) / 2 + i % SIZE;
            sky[at][3] = ((t + 2) / 5) as u8;
        }
        let upload = |desc: wgpu::TextureDescriptor, pixels: &[u8]| {
            self.device
                .create_texture_with_data(&self.queue, &desc, Default::default(), pixels)
                .create_view(&Default::default())
        };
        let sky = upload(
            texture(WIDTH as u32, HEIGHT as u32),
            bytemuck::cast_slice(&sky),
        );

        // The bundled 512 and 256 px images are box-filtered versions of
        // the original. Use all three as mip levels, with premultiplied edges.
        let mut levels = Vec::with_capacity((1024 * 1024 + 512 * 512 + 256 * 256) * 4);
        for (size, png) in [
            (
                1024,
                include_bytes!("../../assets/horizon-1024.png").as_slice(),
            ),
            (512, include_bytes!("../../assets/icon-512.png").as_slice()),
            (256, include_bytes!("../../assets/icon.png").as_slice()),
        ] {
            let image = Image::load_from_data(png, Some("png"))
                .expect("Horizon PNG")
                .to_rgba8_premultiplied()
                .expect("Horizon pixels");
            assert_eq!((image.width(), image.height()), (size, size));
            levels.extend_from_slice(image.as_bytes());
        }
        let mut desc = texture(1024, 1024);
        desc.mip_level_count = 3;
        let mark = upload(desc, &levels);
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let bindings = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Horizon artwork"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&sky),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&mark),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Artwork {
            page,
            light,
            bindings,
        }
    }

    pub(super) fn frame(
        &mut self,
        ms: i32,
        page: Color,
        pixels: u32,
        target: &mut Option<wgpu::Texture>,
    ) -> Image {
        if self.artwork.as_ref().is_none_or(|a| a.page != page) {
            self.artwork = Some(self.upload(page));
        }
        let art = self.artwork.as_ref().unwrap();
        let size = pixels.min(self.device.limits().max_texture_dimension_2d / 2);
        if target.as_ref().is_none_or(|t| t.height() != size) {
            let mut desc = texture(2 * size, size);
            desc.usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
            *target = Some(self.device.create_texture(&desc));
        }
        let output = target.as_ref().unwrap();
        self.instances.clear();
        // The first quad covers the sky. Each subsequent quad is a light.
        self.instances.push([ms as f32, size as f32, 0., 0.]);
        Sparks {
            instances: &mut self.instances,
            light: art.light,
            pixel: 256. / size as f32,
        }
        .animate(ms);
        let bytes = bytemuck::cast_slice(&self.instances);
        if bytes.len() as u64 > self.buffer.size() {
            self.buffer =
                Self::instance_buffer(&self.device, self.instances.len().next_power_of_two());
        }
        self.queue.write_buffer(&self.buffer, 0, bytes);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Horizon"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations::default(),
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &art.bindings, &[]);
            pass.set_vertex_buffer(0, self.buffer.slice(..));
            pass.draw(0..4, 0..self.instances.len() as u32);
        }
        self.queue.submit([encoder.finish()]);
        Image::try_from(output.clone()).expect("RGBA8 render target with texture binding")
    }
}

struct Sparks<'a> {
    instances: &'a mut Vec<[f32; 4]>,
    light: bool,
    pixel: f32,
}

impl Lights for Sparks<'_> {
    fn spark(&mut self, x: f32, y: f32, radius: f32, power: f32) {
        if power <= 0.002 {
            return;
        }
        // Keep subpixel trails visible between pixel centers without increasing their energy.
        let width = radius.max(1.25 * self.pixel);
        let energy = power * (radius / width).powi(2);
        self.instances.push([
            x * COS + y * SIN,
            y * COS - x * SIN - 5.,
            width,
            if self.light { -energy } else { energy },
        ]);
    }
}
