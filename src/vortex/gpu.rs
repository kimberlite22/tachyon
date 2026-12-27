//! Draws the scene into a texture owned by Slint's device. The ribbons and their surfaces stay on
//! the GPU. Only a few numbers change each frame.

use super::is_light;
use super::scene::{
    brushes, ribbons, Moment, Ribbon, BLADE, BRUSH, BRUSHES, CAMERA, FALLS, GLINTS, HOOP, PUPIL,
    SHADE, WELL, WELLS,
};
use crate::app::VortexView;
use slint::wgpu_30::wgpu::{self, util::DeviceExt};
use slint::{Color, Image};
use std::ops::Range;

pub(super) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    frame: wgpu::Buffer,
    ribbons: wgpu::Buffer,
    /// What to paint, in this order: how many corners each ribbon has, and which ribbons.
    solid: [(u32, Range<u32>); 3],
    strands: (u32, Range<u32>),
    clamped: wgpu::Sampler,
    blade: wgpu::RenderPipeline,
    strand: wgpu::RenderPipeline,
    gather: wgpu::RenderPipeline,
    shrink: wgpu::RenderPipeline,
    grow: wgpu::RenderPipeline,
    shine: wgpu::RenderPipeline,
    surfaces: wgpu::BindGroup,
    lights: wgpu::BindGroup,
}

/// What a window draws into, sized to its page.
pub(super) struct Target {
    page: wgpu::Texture,
    view: wgpu::TextureView,
    /// Each level of the glow is half as large as the one before.
    glow: Vec<Level>,
    gather: wgpu::BindGroup,
    shine: wgpu::BindGroup,
}

struct Level {
    view: wgpu::TextureView,
    /// What `shrink` and `grow` read to turn this level into the next one down or up.
    shrink: wgpu::BindGroup,
    grow: wgpu::BindGroup,
}

const PAGE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const LIGHT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The glow starts at a quarter of the page's width and height.
const GLOW: u32 = 4;
const LEVELS: u32 = 6;
/// Physical pixels per logical one, at most. Denser displays scale the scene up: finer detail
/// can't be seen in moving light, and every pixel costs the GPU the same.
const SHARPEST: f32 = 1.5;
/// Steps along each kind of ribbon, as in vortex.wgsl.
const CIRCLE: u32 = 128;
const CURVE: u32 = 64;
const LINE: u32 = 48;

fn texture(
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("Vortex"),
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
            "const CAMERA = {CAMERA:?};\nconst SHADE = {SHADE:?};\nconst WELLS = {WELLS}.0;\n\
             const FALLS = {FALLS:?};\nconst GLINTS = {GLINTS:?};\nconst BRUSHES = {BRUSHES};\n\
             const BLADE = {BLADE:?};\nconst WELL = {WELL:?};\nconst HOOP = {HOOP:?};\n\
             const PUPIL = {PUPIL:?};\n{}",
            include_str!("vortex.wgsl"),
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Vortex"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let corner = wgpu::VertexBufferLayout {
            array_stride: size_of::<Ribbon>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![
                0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4
            ],
        };
        let pipeline = |entry, format, onto: Option<wgpu::BlendFactor>, along: bool| {
            let corners = [Some(corner.clone())];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Vortex"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(if along { "ribbon" } else { "everywhere" }),
                    compilation_options: Default::default(),
                    buffers: if along { &corners } else { &[] },
                },
                primitive: wgpu::PrimitiveState {
                    topology: if along {
                        wgpu::PrimitiveTopology::TriangleStrip
                    } else {
                        wgpu::PrimitiveTopology::TriangleList
                    },
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: onto.map(|dst_factor| wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent::OVER,
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        // Light can only brighten a color up to white, one channel at a time.
        let screen = Some(wgpu::BlendFactor::OneMinusSrc);
        let blade = pipeline(
            "blade",
            PAGE,
            Some(wgpu::BlendFactor::OneMinusSrcAlpha),
            true,
        );
        let strand = pipeline("strand", PAGE, screen, true);
        let gather = pipeline("gather", LIGHT, None, false);
        let shrink = pipeline("shrink", LIGHT, None, false);
        let grow = pipeline("grow", LIGHT, Some(wgpu::BlendFactor::One), false);
        let shine = pipeline("shine", PAGE, screen, false);

        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Vortex frame"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let scene = ribbons();
        let groups = [&scene.well, &scene.blades, &scene.strands, &scene.rims];
        let mut next = 0;
        let [well, blades, strands, rims] = groups.map(|group| {
            let first = next;
            next += group.len() as u32;
            first..next
        });
        let all: Vec<f32> = groups
            .into_iter()
            .flatten()
            .flat_map(|r| [r.course, r.shape, r.ride, r.look])
            .flatten()
            .collect();
        let ribbons = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Vortex ribbons"),
            contents: bytemuck::cast_slice(&all),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let corners = |steps: u32| 2 * (steps + 1);
        let brush = device
            .create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    size: wgpu::Extent3d {
                        width: BRUSH as u32,
                        height: 1,
                        depth_or_array_layers: BRUSHES as u32,
                    },
                    mip_level_count: BRUSH.ilog2() + 1,
                    ..texture(
                        1,
                        1,
                        wgpu::TextureFormat::Rg8Unorm,
                        wgpu::TextureUsages::empty(),
                    )
                },
                Default::default(),
                &surfaces(),
            )
            .create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            });
        let sampler = |mode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: mode,
                address_mode_v: mode,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            })
        };
        let wrapped = sampler(wgpu::AddressMode::Repeat);
        let clamped = sampler(wgpu::AddressMode::ClampToEdge);
        let bind = |pipeline: &wgpu::RenderPipeline, brush: Option<&wgpu::TextureView>| {
            bind(
                &device,
                pipeline,
                [
                    Some(frame.as_entire_binding()),
                    brush.map(wgpu::BindingResource::TextureView),
                    brush.map(|_| wgpu::BindingResource::Sampler(&wrapped)),
                    None,
                    None,
                ],
            )
        };
        let surfaces = bind(&blade, Some(&brush));
        let lights = bind(&strand, None);
        Self {
            solid: [
                (corners(CIRCLE), well),
                (corners(CURVE), blades),
                (corners(CIRCLE), rims),
            ],
            strands: (corners(LINE), strands),
            device,
            queue,
            frame,
            ribbons,
            clamped,
            blade,
            strand,
            gather,
            shrink,
            grow,
            shine,
            surfaces,
            lights,
        }
    }

    fn target(&self, width: u32, height: u32) -> Target {
        let make = |width, height, format| {
            let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
            self.device
                .create_texture(&texture(width, height, format, drawn))
        };
        // Everything after the scene itself reads the page or a level of its glow.
        let read = |pipeline: &wgpu::RenderPipeline, light: &wgpu::TextureView| {
            bind(
                &self.device,
                pipeline,
                [
                    None,
                    None,
                    None,
                    Some(wgpu::BindingResource::TextureView(light)),
                    Some(wgpu::BindingResource::Sampler(&self.clamped)),
                ],
            )
        };
        let glow: Vec<_> = (0..LEVELS)
            .map(|level| {
                let side = |full: u32| (full / (GLOW << level)).max(1);
                let view = make(side(width), side(height), LIGHT).create_view(&Default::default());
                Level {
                    shrink: read(&self.shrink, &view),
                    grow: read(&self.grow, &view),
                    view,
                }
            })
            .collect();
        let page = make(width, height, PAGE);
        let view = page.create_view(&Default::default());
        Target {
            gather: read(&self.gather, &view),
            shine: read(&self.shine, &glow[0].view),
            page,
            view,
            glow,
        }
    }

    pub(super) fn frame(
        &mut self,
        page: Color,
        view: VortexView,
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
        let day = is_light(page);
        let moment = Moment::at(view.phase, [view.look_x, view.look_y]);
        let radius = view.radius.max(1) as f32 * scale;
        let arrived = view.lit.sqrt();
        let frame = [
            [
                width as f32,
                height as f32,
                view.center_y as f32 * scale,
                f32::from(day),
            ],
            [
                // The camera settles into place while the scene lights up.
                (0.94 + 0.06 * arrived * (2. - arrived)) * radius,
                view.lit,
                view.phase,
                view.calm as f32 * scale,
            ],
            [
                moment.pitch.sin(),
                moment.pitch.cos(),
                moment.yaw.sin(),
                moment.yaw.cos(),
            ],
            [moment.spin, moment.front, moment.surge, moment.flare],
        ];
        self.queue
            .write_buffer(&self.frame, 0, bytemuck::cast_slice(&frame));

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut onto = |view: &wgpu::TextureView, load, paint: &dyn Fn(&mut wgpu::RenderPass)| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Vortex"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            paint(&mut pass);
        };
        let channel = |v: u8| f64::from(v) / 255.;
        let paper = wgpu::LoadOp::Clear(wgpu::Color {
            r: channel(page.red()),
            g: channel(page.green()),
            b: channel(page.blue()),
            a: 1.,
        });
        onto(&target.view, paper, &|pass| {
            let [well, blades, rims] = &self.solid;
            let solid = (&self.blade, &self.surfaces);
            pass.set_vertex_buffer(0, self.ribbons.slice(..));
            for ((pipeline, reads), (corners, ribbons)) in [
                (solid, well),
                (solid, blades),
                ((&self.strand, &self.lights), &self.strands),
                (solid, rims),
            ] {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, reads, &[]);
                pass.draw(0..*corners, ribbons.clone());
            }
        });
        // A light page is brighter than any glow on it.
        if !day {
            let mut fill = |view, load, pipeline, reads: &wgpu::BindGroup| {
                onto(view, load, &|pass| {
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, reads, &[]);
                    pass.draw(0..3, 0..1);
                });
            };
            let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
            let glow = &target.glow;
            fill(&glow[0].view, clear, &self.gather, &target.gather);
            for pair in glow.windows(2) {
                fill(&pair[1].view, clear, &self.shrink, &pair[0].shrink);
            }
            for pair in glow.windows(2).rev() {
                fill(&pair[0].view, wgpu::LoadOp::Load, &self.grow, &pair[1].grow);
            }
            fill(&target.view, wgpu::LoadOp::Load, &self.shine, &target.shine);
        }
        self.queue.submit([encoder.finish()]);
        Image::try_from(target.page.clone()).expect("RGBA8 render target with texture binding")
    }
}

/// Some of the bindings of vortex.wgsl, by number.
fn bind(
    device: &wgpu::Device,
    pipeline: &wgpu::RenderPipeline,
    reads: [Option<wgpu::BindingResource>; 5],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(reads)
        .filter_map(|(binding, resource)| {
            resource.map(|resource| wgpu::BindGroupEntry { binding, resource })
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Vortex"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &entries,
    })
}

/// Every brushed surface, each followed by its smaller copies for blades that look thinner.
fn surfaces() -> Vec<u8> {
    let mut bytes = Vec::new();
    for mut strokes in brushes() {
        loop {
            bytes.extend(strokes.iter().flatten().map(|v| (v * 255. + 0.5) as u8));
            if strokes.len() == 1 {
                break;
            }
            strokes = strokes
                .chunks(2)
                .map(|pair| [0, 1].map(|i| (pair[0][i] + pair[1][i]) / 2.))
                .collect();
        }
    }
    bytes
}
