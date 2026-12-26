//! Horizon draws the mark as a real black hole. The rays, the disk's lanes and the
//! dimensions below are shared; the GPU and software renderers only shade them.

#[cfg(windows)]
use slint::wgpu_30::wgpu;
use std::cell::{Cell, RefCell};
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod gpu;
mod software;

// Lengths are in units of the hole's mass. Light circles it at this apparent radius.
const RING: f32 = 5.19615;
/// The mark's diameter.
const SPAN: f32 = 27.8;
/// Cosine and sine of the angle the disk leans on the page.
const TILT: [f32; 2] = [0.95233, 0.30506];
/// Sine and cosine of the viewer's height above the disk, at its lowest.
const VIEW: [f32; 2] = [0.0732, 0.99732];
const INNER: f32 = 6.;
const OUTER: f32 = 15.6;
/// Lanes of gas per unit of radius: broad bands, threads and fine threads.
const LANES: [f32; 3] = [1.2, 3.7, 9.5];
/// Where each of those starts in the lane table.
const ROWS: [usize; 3] = [0, 41, 97];
/// Turns the innermost lane makes each time the sky repeats.
const TURNS: f32 = 60.;
/// A wave of light circles the whole disk at one speed: its arms, the turns it makes each time
/// the sky repeats, how tightly it winds and how much it brightens and dims the gas.
const ARMS: f32 = 2.;
const SWEEP: f32 = 24.;
const WIND: f32 = 5.;
const SWELL: f32 = 0.45;
/// Both tables are this many samples wide and high.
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
            ui.on_home_frame(move |ms, page, view| {
                // Leave the shader and its tables unallocated until a new tab actually needs them.
                let mut renderer = gpu.renderer.frame();
                let renderer = renderer.get_or_insert_with(|| {
                    gpu::Renderer::new(gpu.device.clone(), gpu.queue.clone())
                });
                renderer.frame(ms, page, view, &mut output.borrow_mut())
            });
            return;
        }
        let software = self.software.clone();
        ui.on_home_frame(move |ms, page, view| {
            let mut scene = software.frame();
            if scene.as_ref().is_some_and(|s| s.page != page) {
                *scene = None;
            }
            scene
                .get_or_insert_with(|| software::Scene::new(page))
                .draw(ms, phase(ms, view.period))
        });
    }
}

/// How far the sky is through its repeat, from 0 to 1.
fn phase(ms: i32, period: i32) -> f32 {
    let period = period.max(1);
    ms.rem_euclid(period) as f32 / period as f32
}

fn is_light(page: slint::Color) -> bool {
    30 * u32::from(page.red()) + 59 * u32::from(page.green()) + 11 * u32::from(page.blue()) > 14000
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

/// One over the distance from the hole along every ray that can reach the viewer. A column is
/// a ray, by how far from the center of the image it lands, packed around the ring. A row is
/// how far around the hole it has bent, up to one full turn. The hole is a sphere, so these
/// rays, turned around the line of sight, are all there are.
fn rays() -> Vec<f32> {
    const STEPS: usize = 8;
    let h = TAU / (TABLE * STEPS) as f32;
    let mut table = vec![0.; TABLE * TABLE];
    for column in 0..TABLE {
        let c = 2. * (column as f32 + 0.5) / TABLE as f32 - 1.;
        let b = (RING + 12. * c * c.abs()).max(0.01);
        // Leapfrog through u'' = 3u² - u, the path of light around a unit mass.
        let (mut u, mut v) = (0_f32, 1. / b);
        for step in 0..TABLE * STEPS {
            if step % STEPS == STEPS / 2 {
                table[step / STEPS * TABLE + column] = u.max(0.);
            }
            // Stop at the hole, and once the ray has left for good.
            if u < 1. && u > -1. {
                u = (u + v * h).min(1.);
                v += (3. * u * u - u) * h;
            }
        }
    }
    table
}

/// The column of `rays` for light landing this far from the center.
fn ray_column(b: f32) -> f32 {
    let c = b - RING;
    0.5 + 0.5 * c.signum() * (c.abs() / 12.).min(1.).sqrt()
}

/// The brightness of the gas around each lane, as sums of whole waves so they close up.
fn lanes() -> Vec<u8> {
    let mut random = Random(0x5bad_f00d);
    let wave: Vec<f32> = (0..TABLE)
        .map(|i| (i as f32 / TABLE as f32 * TAU).cos())
        .collect();
    let mut table = Vec::with_capacity(TABLE * TABLE);
    for _ in 0..TABLE {
        let level = 127.5 + 26. * random.spread();
        let waves: Vec<_> = (1..15_usize)
            .map(|k| {
                let start = (random.unit() * 255.) as usize;
                (k, start, 29. * random.spread() / (k as f32).powf(0.55))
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
