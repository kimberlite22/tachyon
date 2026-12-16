//! Draw into a texture owned by Slint's device. The sky and star seeds stay
//! on the GPU. Only the viewport, clock and disk sparks change each frame.

use super::{Lights, Scene, COS, HEIGHT, SIN, SIZE, WIDTH};
use crate::app::HorizonView;
use slint::wgpu_30::wgpu::{self, util::DeviceExt};
use slint::{Color, Image};

pub(super) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    artwork: Option<Artwork>,
    instances: Vec<[f32; 4]>,
    buffer: wgpu::Buffer,
    stars: wgpu::Buffer,
    frame: wgpu::Buffer,
    noise: wgpu::TextureView,
}

const STARS: u32 = 4608;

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
        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Horizon viewport and clock"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Generate the same sky on every replay. The shader samples this small
        // tile at different scales and moves the stars according to their depth.
        let mut seed = 0x5bad_f00d_u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let noise: Vec<u32> = (0..256 * 256).map(|_| random()).collect();
        let noise = device
            .create_texture_with_data(
                &queue,
                &texture(256, 256),
                Default::default(),
                bytemuck::cast_slice(&noise),
            )
            .create_view(&Default::default());
        let mut unit = || random() as f32 / u32::MAX as f32;
        // Radius zero is the page, negative values encode star depth, positive
        // values are sparks on the original 256-unit disk.
        let mut seeds = vec![[0.; 4]];
        seeds.extend((0..STARS).map(|_| [unit(), unit(), -unit() - 0.001, unit()]));
        let stars = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Horizon star field"),
            contents: bytemuck::cast_slice(&seeds),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let buffer = Self::instance_buffer(&device, 4096);
        Self {
            device,
            queue,
            pipeline,
            artwork: None,
            instances: Vec::new(),
            buffer,
            stars,
            frame,
            noise,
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
        let repeat = self.device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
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
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.frame.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&self.noise),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(&repeat),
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
        view: HorizonView,
        target: &mut Option<wgpu::Texture>,
    ) -> Image {
        if self.artwork.as_ref().is_none_or(|a| a.page != page) {
            self.artwork = Some(self.upload(page));
        }
        let art = self.artwork.as_ref().unwrap();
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
            let mut desc = texture(width, height);
            desc.usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
            *target = Some(self.device.create_texture(&desc));
        }
        let output = target.as_ref().unwrap();
        let size = view.size.max(0) as f32 * scale;
        let params = [
            [
                width as f32,
                height as f32,
                size,
                view.center_y as f32 * scale,
            ],
            [
                ms as f32,
                u8::from(art.light) as f32,
                u8::from(view.compact) as f32,
                (ms % 24000) as f32 / 24000.,
            ],
            [
                page.red() as f32 / 255.,
                page.green() as f32 / 255.,
                page.blue() as f32 / 255.,
                0.,
            ],
        ];
        self.queue
            .write_buffer(&self.frame, 0, bytemuck::cast_slice(&params));
        self.instances.clear();
        if size > 0. {
            Sparks {
                instances: &mut self.instances,
                light: art.light,
                pixel: 256. / size,
            }
            .animate(ms);
        }
        let bytes = bytemuck::cast_slice(&self.instances);
        if bytes.len() as u64 > self.buffer.size() {
            self.buffer =
                Self::instance_buffer(&self.device, self.instances.len().next_power_of_two());
        }
        if !bytes.is_empty() {
            self.queue.write_buffer(&self.buffer, 0, bytes);
        }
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
            pass.set_vertex_buffer(0, self.stars.slice(..));
            pass.draw(0..4, 0..STARS + 1);
            if !self.instances.is_empty() {
                pass.set_vertex_buffer(0, self.buffer.slice(..));
                pass.draw(0..4, 0..self.instances.len() as u32);
            }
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
