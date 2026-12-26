//! Draws the scene into a texture owned by Slint's device. The light paths and lanes stay on the
//! GPU. Only a few numbers change each frame.

use super::{
    Camera, ARMS, CAMERA, INNER, LANES, OUTER, PULSES, RACE, REACH, STEM, SWEEP, TABLE, TURNS, WIND,
};
use crate::app::HorizonView;
use slint::wgpu_30::wgpu::{self, util::DeviceExt};
use slint::{Color, Image};

pub(super) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    frame: wgpu::Buffer,
    rays: wgpu::TextureView,
    lanes: wgpu::TextureView,
    wrapped: wgpu::Sampler,
    clamped: wgpu::Sampler,
    gather: wgpu::RenderPipeline,
    shrink: wgpu::RenderPipeline,
    grow: wgpu::RenderPipeline,
    show: wgpu::RenderPipeline,
}

/// What a window draws into, sized to its page.
pub(super) struct Target {
    page: wgpu::Texture,
    /// Each level of the glow is half as large as the one before.
    glow: Vec<Level>,
    gather: wgpu::BindGroup,
    show: wgpu::BindGroup,
}

struct Level {
    view: wgpu::TextureView,
    /// What `shrink` and `grow` read to turn this level into the next one down or up.
    shrink: wgpu::BindGroup,
    grow: wgpu::BindGroup,
}

const LIGHT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The glow starts at a quarter of the page's width and height.
const GLOW: u32 = 4;
const LEVELS: u32 = 6;
/// Physical pixels per logical one, at most. Denser displays scale the scene up: finer detail
/// can't be seen in moving light, and every pixel costs the GPU the same.
const SHARPEST: f32 = 1.5;

fn texture(
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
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
        usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

impl Renderer {
    pub(super) fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let source = format!(
            "const RING = {:?};\nconst REACH = {REACH:?};\nconst CAMERA = {CAMERA:?};\n\
             const INNER = {INNER:?};\nconst OUTER = {OUTER:?};\nconst STEM = {STEM:?};\n\
             const LANES = vec4f({:?}, {:?}, {:?}, {:?});\nconst PULSES = {PULSES:?};\n\
             const TURNS = {TURNS:?};\nconst RACE = {RACE:?};\nconst ARMS = {ARMS:?};\n\
             const SWEEP = {SWEEP:?};\nconst WIND = {WIND:?};\nconst TABLE = {TABLE}.0;\n\
             const RAYS = vec2f({}.0, {TABLE}.0);\n{}",
            super::ring(),
            LANES[0],
            LANES[1],
            LANES[2],
            LANES[3],
            2 * TABLE,
            include_str!("horizon.wgsl"),
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Horizon"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = |entry, format, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Horizon"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: None,
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let add = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let gather = pipeline("gather", LIGHT, None);
        let shrink = pipeline("shrink", LIGHT, None);
        let grow = pipeline(
            "grow",
            LIGHT,
            Some(wgpu::BlendState {
                color: add,
                alpha: add,
            }),
        );
        let show = pipeline("show", wgpu::TextureFormat::Rgba8Unorm, None);

        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Horizon frame"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let upload = |width: usize, format, bytes: &[u8]| {
            device
                .create_texture_with_data(
                    &queue,
                    &texture(
                        width as u32,
                        TABLE as u32,
                        format,
                        wgpu::TextureUsages::empty(),
                    ),
                    Default::default(),
                    bytes,
                )
                .create_view(&Default::default())
        };
        let rays = super::rays();
        let rays = upload(
            2 * TABLE,
            wgpu::TextureFormat::R32Float,
            bytemuck::cast_slice(&rays),
        );
        let lanes = upload(TABLE, wgpu::TextureFormat::R8Unorm, &super::lanes());
        let sampler = |mode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: mode,
                address_mode_v: mode,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        };
        let wrapped = sampler(wgpu::AddressMode::Repeat);
        let clamped = sampler(wgpu::AddressMode::ClampToEdge);
        Self {
            device,
            queue,
            frame,
            rays,
            lanes,
            wrapped,
            clamped,
            gather,
            shrink,
            grow,
            show,
        }
    }

    fn target(&self, width: u32, height: u32) -> Target {
        let make = |width, height, format| {
            let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
            self.device
                .create_texture(&texture(width, height, format, drawn))
        };
        // The scene itself reads the frame and both tables, and everything after it the glow.
        let bind = |pipeline: &wgpu::RenderPipeline, scene, glow: Option<&wgpu::TextureView>| {
            let scene = [
                self.frame.as_entire_binding(),
                wgpu::BindingResource::TextureView(&self.rays),
                wgpu::BindingResource::TextureView(&self.lanes),
                wgpu::BindingResource::Sampler(&self.wrapped),
            ]
            .into_iter()
            .take(if scene { 4 } else { 0 });
            let glow = glow.into_iter().flat_map(|glow| {
                [
                    wgpu::BindingResource::TextureView(glow),
                    wgpu::BindingResource::Sampler(&self.clamped),
                ]
            });
            let entries: Vec<_> = (0..)
                .zip(scene)
                .chain((4..).zip(glow))
                .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
                .collect();
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Horizon"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        let glow: Vec<_> = (0..LEVELS)
            .map(|level| {
                let side = |full: u32| (full / (GLOW << level)).max(1);
                let view = make(side(width), side(height), LIGHT).create_view(&Default::default());
                Level {
                    shrink: bind(&self.shrink, false, Some(&view)),
                    grow: bind(&self.grow, false, Some(&view)),
                    view,
                }
            })
            .collect();
        Target {
            page: make(width, height, wgpu::TextureFormat::Rgba8Unorm),
            gather: bind(&self.gather, true, None),
            show: bind(&self.show, true, Some(&glow[0].view)),
            glow,
        }
    }

    pub(super) fn frame(
        &mut self,
        page: Color,
        view: HorizonView,
        target: &mut Option<Target>,
    ) -> Image {
        let width = view.width.max(1) as u32;
        let height = view.height.max(1) as u32;
        let limit = self.device.limits().max_texture_dimension_2d;
        let scale = (limit as f32 / width.max(height) as f32)
            .min(SHARPEST / view.density)
            .min(1.);
        let width = ((width as f32 * scale).round() as u32).max(1);
        let height = ((height as f32 * scale).round() as u32).max(1);
        if target
            .as_ref()
            .is_some_and(|t| (t.page.width(), t.page.height()) != (width, height))
        {
            // Let go of the old size before making the new one.
            *target = None;
        }
        let target = target.get_or_insert_with(|| self.target(width, height));
        let camera = Camera::at(view.phase, [view.look_x, view.look_y]);
        let radius = view.radius.max(1) as f32 * scale;
        // The scene leans away from the pointer, and the page over it stays.
        let lean = |look: f32| 0.05 * radius * look;
        let channel = |v: u8| f32::from(v) / 255.;
        let frame = [
            [
                width as f32,
                height as f32,
                width as f32 / 2. - lean(view.look_x),
                view.center_y as f32 * scale - lean(view.look_y),
            ],
            [
                // The camera is still arriving while the scene lights up.
                camera.zoom * (0.96 + 0.04 * view.lit) * radius / super::ring().tan(),
                view.lit,
                view.phase,
                view.calm as f32 * scale,
            ],
            [
                camera.roll.cos(),
                camera.roll.sin(),
                camera.height.sin(),
                camera.height.cos(),
            ],
            [
                channel(page.red()),
                channel(page.green()),
                channel(page.blue()),
                1.,
            ],
        ];
        self.queue
            .write_buffer(&self.frame, 0, bytemuck::cast_slice(&frame));

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut draw = |pipeline, reads: &wgpu::BindGroup, to: &wgpu::TextureView, load| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Horizon"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: to,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, reads, &[]);
            pass.draw(0..3, 0..1);
        };
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let glow = &target.glow;
        draw(&self.gather, &target.gather, &glow[0].view, clear);
        for pair in glow.windows(2) {
            draw(&self.shrink, &pair[0].shrink, &pair[1].view, clear);
        }
        for pair in glow.windows(2).rev() {
            draw(&self.grow, &pair[1].grow, &pair[0].view, wgpu::LoadOp::Load);
        }
        let page = target.page.create_view(&Default::default());
        draw(&self.show, &target.show, &page, clear);
        self.queue.submit([encoder.finish()]);
        Image::try_from(target.page.clone()).expect("RGBA8 render target with texture binding")
    }
}
