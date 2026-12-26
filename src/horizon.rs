//! Horizon is the new tab page: a camera gliding low over a disk of light around the black hole
//! in Tachyon's icon. The light paths, the lanes and the dimensions below are shared; the GPU and
//! software renderers only shade them.

#[cfg(windows)]
use slint::wgpu_30::wgpu;
use std::cell::{Cell, RefCell};
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod gpu;
mod software;

// Lengths are in units of the hole's mass, and angles in radians.
/// How far the camera is from the hole.
const CAMERA: f32 = 28.;
/// The light paths reach this far off the center of the hole.
const REACH: f32 = 1.35;
const INNER: f32 = 6.;
const OUTER: f32 = 90.;
/// The length of the jet that is the stem of the T.
const STEM: f32 = 12.;
/// Lanes of gas per unit of radius, from broad bands to threads.
const LANES: [f32; 4] = [0.7, 2.3, 7.3, 23.];
/// Lanes that pulses of light run along, per unit of radius.
const PULSES: f32 = 2.6;
/// Turns the innermost gas and pulses make each time the scene repeats.
const TURNS: f32 = 24.;
const RACE: f32 = 44.;
/// A swell of light circles the whole disk at one speed: its arms, the turns it makes each time
/// the scene repeats and how tightly it winds.
const ARMS: f32 = 2.;
const SWEEP: f32 = 10.;
const WIND: f32 = 3.2;
/// Both tables are this many samples high, and the lanes as many wide.
const TABLE: usize = 256;

/// All windows submit on Slint's queue. Share the pipeline and static textures,
/// but give each window its own frame so two visible tabs can animate independently.
#[derive(Default)]
pub struct Horizon {
    software: Rc<Cache<software::Scene>>,
    #[cfg(windows)]
    gpu: Option<Rc<SharedGpu>>,
}

// Keep rapid tab switches warm, but don't keep several MiB per window for
// the rest of the session after opening a single new tab.
struct Cache<T> {
    last_frame: Cell<Instant>,
    value: RefCell<Option<T>>,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            last_frame: Cell::new(Instant::now()),
            value: RefCell::default(),
        }
    }
}

impl<T> Cache<T> {
    fn frame(&self) -> std::cell::RefMut<'_, Option<T>> {
        self.last_frame.set(Instant::now());
        self.value.borrow_mut()
    }

    fn trim(&self, now: Instant) {
        if now.duration_since(self.last_frame.get()) >= Duration::from_secs(8) {
            self.value.take();
        }
    }
}

#[cfg(windows)]
struct SharedGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Cache<gpu::Renderer>,
}

impl Horizon {
    #[cfg(windows)]
    pub fn gpu(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self {
            gpu: Some(Rc::new(SharedGpu {
                device,
                queue,
                renderer: Cache::default(),
            })),
            ..Self::default()
        }
    }

    pub fn trim_idle(&self) {
        let now = Instant::now();
        self.software.trim(now);
        #[cfg(windows)]
        if let Some(gpu) = &self.gpu {
            gpu.renderer.trim(now);
        }
    }

    pub fn connect(&self, ui: &crate::app::AppWindow) {
        #[cfg(windows)]
        if let Some(gpu) = self.gpu.clone() {
            ui.set_gpu_sky(true);
            let output = Rc::new(RefCell::new(None));
            let previous = output.clone();
            ui.on_release_home_frame(move || *previous.borrow_mut() = None);
            ui.on_home_frame(move |page, view| {
                // Leave the shader and its tables unallocated until a new tab actually needs them.
                let mut renderer = gpu.renderer.frame();
                let renderer = renderer.get_or_insert_with(|| {
                    gpu::Renderer::new(gpu.device.clone(), gpu.queue.clone())
                });
                renderer.frame(page, view, &mut output.borrow_mut())
            });
            return;
        }
        let software = self.software.clone();
        ui.on_home_frame(move |page, view| {
            let mut scene = software.frame();
            if scene
                .as_ref()
                .is_some_and(|s| s.page != page || s.radius != view.radius)
            {
                *scene = None;
            }
            scene
                .get_or_insert_with(|| software::Scene::new(page, view.radius))
                .draw(view.phase, view.lit)
        });
    }
}

fn is_light(page: slint::Color) -> bool {
    30 * u32::from(page.red()) + 59 * u32::from(page.green()) + 11 * u32::from(page.blue()) > 14000
}

/// The same number for the same lane here and in horizon.wgsl.
fn chance(lane: i32) -> f32 {
    let a = (lane as u32)
        .wrapping_mul(747_796_405)
        .wrapping_add(2_891_336_453);
    let b = ((a >> ((a >> 28) + 4)) ^ a).wrapping_mul(277_803_737);
    ((b >> 22) ^ b) as f32 / u32::MAX as f32
}

/// The apparent radius of the ring of light that circled the hole before escaping.
fn ring() -> f32 {
    ((27. * (1. - 2. / CAMERA)).sqrt() / CAMERA).asin()
}

/// Where the scene is seen from.
struct Camera {
    /// Above the plane of the disk.
    height: f32,
    /// The disk leans on the page like the crossbar of the icon.
    roll: f32,
    zoom: f32,
}

impl Camera {
    /// The camera rises over the disk and sinks back into its plane, and leans a little toward
    /// the pointer, which is from -1 to 1 across the page. Every wave fits the repeat.
    fn at(phase: f32, look: [f32; 2]) -> Self {
        let turn = TAU * phase;
        Self {
            height: (5.3 - 2.7 * (11. * turn).cos() + 1.2 * look[1]).to_radians(),
            roll: (17.8 + 2.2 * (9. * turn).sin() + 1.5 * look[0]).to_radians(),
            zoom: 1. + 0.03 * (7. * turn).sin(),
        }
    }
}

/// The same numbers on every start, so each new tab opens on the same sky.
struct Random(u32);

impl Random {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }

    /// Roughly normal around zero.
    fn spread(&mut self) -> f32 {
        2. * (self.unit() + self.unit() + self.unit() - 1.5)
    }
}

/// One over the distance from the hole along every ray that reaches the camera. A column is a
/// ray, by how far off the center of the hole it arrives, packed around the ring of light. A row
/// is how far around the hole it has bent, up to one full turn. The hole is a sphere, so these
/// rays, turned around the line of sight, are all there are.
fn rays() -> Vec<f32> {
    const STEPS: usize = 8;
    let h = TAU / (TABLE * STEPS) as f32;
    let columns = 2 * TABLE;
    let mut table = vec![0.; columns * TABLE];
    for column in 0..columns {
        let t = 2. * (column as f32 + 0.5) / columns as f32 - 1.;
        let off = if t < 0. {
            ring() * (1. - t * t)
        } else {
            ring() + (REACH - ring()) * t * t
        };
        // Leapfrog through u'' = 3u² - u, the path of light around a unit mass.
        let mut u = 1. / CAMERA;
        let mut v = u / off.max(1e-4).tan() * (1. - 2. / CAMERA).sqrt();
        v += (3. * u * u - u) * h / 2.;
        for step in 0..TABLE * STEPS {
            if step % STEPS == STEPS / 2 {
                table[step / STEPS * columns + column] = u;
            }
            // Stop at the hole, and once the ray has left for good.
            if u < 1. && u > -0.02 {
                u = (u + v * h).min(1.);
                v += (3. * u * u - u) * h;
            }
        }
    }
    table
}

/// The brightness of the gas around each lane, as sums of whole waves so they close up.
fn lanes() -> Vec<u8> {
    let mut random = Random(0x63a4_d5de);
    let wave: Vec<f32> = (0..TABLE)
        .map(|i| (i as f32 / TABLE as f32 * TAU).cos())
        .collect();
    let mut table = Vec::with_capacity(TABLE * TABLE);
    for _ in 0..TABLE {
        let level = 127.5 + 37. * random.spread();
        let waves: Vec<_> = (1..9_usize)
            .map(|k| {
                let start = (random.unit() * 255.) as usize;
                (k, start, 8. * random.spread() / (k as f32).powf(0.8))
            })
            .collect();
        table.extend((0..TABLE).map(|i| {
            let sum: f32 = waves
                .iter()
                .map(|(k, start, size)| size * wave[(k * i + start) % TABLE])
                .sum();
            (level + sum) as u8
        }));
    }
    table
}
