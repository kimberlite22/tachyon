//! Horizon uses the original 256-unit icon coordinates. Both renderers share
//! the static artwork, reveal timing and paths of all the moving lights.

#[cfg(windows)]
use slint::wgpu_30::wgpu;
use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};
use std::cell::{Cell, RefCell};
use std::f32::consts::{PI, TAU};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod gpu;

const WIDTH: usize = 1024;
const HEIGHT: usize = 512;
const SIZE: usize = 512;
const CX: f32 = 511.5;
const CY: f32 = 245.5;
const COS: f32 = 0.95233;
const SIN: f32 = 0.30506;

type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// All windows submit on Slint's queue. Share the pipeline and static textures,
/// but give each window its own frame so two visible tabs can animate independently.
#[derive(Default)]
pub struct Horizon {
    software: Rc<Cache<Scene>>,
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
                // Leave the shader and artwork unallocated until a new tab actually needs them.
                let mut renderer = gpu.renderer.frame();
                let renderer = renderer.get_or_insert_with(|| {
                    gpu::Renderer::new(gpu.device.clone(), gpu.queue.clone())
                });
                renderer.frame(ms, page, view, &mut output.borrow_mut())
            });
            return;
        }
        let software = self.software.clone();
        ui.on_home_frame(move |ms, page, _| {
            let mut scene = software.frame();
            if scene.as_ref().is_some_and(|s| s.page != page) {
                *scene = None;
            }
            scene.get_or_insert_with(|| Scene::new(page)).draw(ms)
        });
    }
}

#[test]
fn idle_frames_are_released_without_evicting_a_busy_window() {
    let cache = Cache::default();
    *cache.frame() = Some(42);
    let last = cache.last_frame.get();
    cache.trim(last + Duration::from_secs(7));
    assert_eq!(*cache.value.borrow(), Some(42));
    cache.trim(last + Duration::from_secs(8));
    assert!(cache.value.borrow().is_none());
}

struct Scene {
    page: Color,
    light: bool,
    backdrop: Pixels,
    sky_center: Vec<Rgb8Pixel>,
    ignition: Vec<u16>,
}

fn ramp(t: f32, from: f32, to: f32) -> f32 {
    ((t - from) / (to - from)).clamp(0., 1.)
}

#[test]
fn orbit_wraps_without_restarting_the_opening() {
    let scene = Scene::new(Color::from_rgb_u8(0, 0, 0));
    let start = scene.draw(2000).to_rgb8().unwrap();
    let wrapped = scene.draw(26000).to_rgb8().unwrap();
    assert!(start.as_slice() == wrapped.as_slice());
}

impl Scene {
    fn sky(page: Color) -> (Pixels, bool) {
        let light =
            30 * u16::from(page.red()) + 59 * u16::from(page.green()) + 11 * u16::from(page.blue())
                > 14000;
        let mut backdrop = Pixels::new(WIDTH as u32, HEIGHT as u32);
        for (i, p) in backdrop.make_mut_slice().iter_mut().enumerate() {
            let dx = ((i % WIDTH) as f32 - CX) * 0.5;
            let dy = ((i / WIDTH) as f32 - CY) * 0.5;
            let y = dx * SIN + dy * COS;
            let edge = ramp(dx.abs(), 254., 190.) * ramp(dy.abs(), 120., 95.);
            let haze = (1. - (dx * dx + dy * dy) / 17000.).max(0.).powi(2);
            let band = (1. - y.abs() / 42.).max(0.).powi(3);
            let weight = (0.25 * haze + 0.095 * band) * edge * if light { 0.42 } else { 1. };
            let mix =
                |base: u8, blue: f32| (base as f32 * (1. - weight) + blue * weight).round() as u8;
            *p = Rgb8Pixel::new(
                mix(page.red(), 32.),
                mix(page.green(), 73.),
                mix(page.blue(), 213.),
            );
        }
        let mut sky = Sky {
            out: backdrop.make_mut_slice(),
            light,
        };
        // Fine pinpricks at varying depths, including a denser belt of dust.
        let mut seed = 41_u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as f32 / u32::MAX as f32
        };
        for i in 0..910 {
            let x = 520. * (random() - 0.5);
            let y = if i < 130 {
                394. * (random() - 0.5)
            } else {
                68. * (random() - random()) * random()
            };
            let depth = random().powi(3);
            let power = if i < 130 {
                0.24 + depth * 0.7
            } else {
                0.07 + depth * 0.43
            };
            sky.spark(x, y, 0.52 + depth * 0.54, power);
        }
        (backdrop, light)
    }

    fn ignition() -> impl Iterator<Item = u16> {
        (0..SIZE * SIZE).map(|i| {
            // Inverse of the disk transform used by the moving lights.
            let dx = ((i % SIZE) as f32 - 255.5) * 0.5;
            let dy = ((i / SIZE) as f32 - CY) * 0.5;
            let x = dx * COS - dy * SIN;
            let y = dx * SIN + dy * COS;
            let r = (x * x + y * y).sqrt();
            // Two wavefronts wrap around the rim, the disk cuts across it,
            // then the jet fires down its axis.
            let rim = 235. + (-y).atan2(x).abs() * 100. + (r - 47.).abs() * 2.;
            let disk = 590. + x * 0.93;
            let jet = 658. + y * 1.48;
            // Outside the shadow, let the rim stay continuous under the streaks.
            let edge = ramp((r - 52.).abs(), 5., 18.);
            let across = ramp((y - 4.).abs(), 1., 9.).max(1. - edge);
            let along = ramp(y, 3., 12.) * ramp(x.abs(), 8., 2.) * edge;
            let start = disk + (rim - disk) * across;
            (start + (jet - start) * along) as u16
        })
    }

    // Precompose the background, dust and mark once per theme. Keeping the
    // image opaque avoids blending a large translucent layer on every repaint.
    fn new(page: Color) -> Self {
        let (mut backdrop, light) = Self::sky(page);
        let pixels = crate::favicon::decode_png(include_bytes!("../assets/icon-512.png"))
            .and_then(|image| image.to_rgba8_premultiplied())
            .expect("bundled Horizon PNG");
        assert_eq!(
            (pixels.width(), pixels.height()),
            (SIZE as u32, SIZE as u32)
        );
        // Store the finished mark directly in the backdrop. Only the
        // opening needs the original sky underneath it.
        let frame = backdrop.make_mut_slice();
        let sky_center = pixels
            .as_slice()
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let center = &mut frame[i / SIZE * WIDTH + (WIDTH - SIZE) / 2 + i % SIZE];
                let bg = *center;
                let over = |v: u8, b: u8| {
                    v.saturating_add(((255 - u16::from(p.a)) * u16::from(b) / 255) as u8)
                };
                *center = Rgb8Pixel::new(over(p.r, bg.r), over(p.g, bg.g), over(p.b, bg.b));
                bg
            })
            .collect();
        let ignition = Self::ignition().collect();
        Self {
            page,
            light,
            backdrop,
            sky_center,
            ignition,
        }
    }

    fn draw(&self, ms: i32) -> Image {
        let mut pixels = self.backdrop.clone();
        let out = pixels.make_mut_slice();
        if ms < 1200 {
            self.reveal(out, ms);
        }
        let mut sky = Sky {
            out,
            light: self.light,
        };
        sky.animate(ms);
        Image::from_rgb8(pixels)
    }

    fn reveal(&self, out: &mut [Rgb8Pixel], ms: i32) {
        let shadow = ramp(ms as f32, 90., 320.);
        let radius = 48. * (1. - (1. - shadow).powi(3));
        for (y, row) in self.sky_center.as_chunks::<SIZE>().0.iter().enumerate() {
            let offset = y * WIDTH + (WIDTH - SIZE) / 2;
            let dest = &mut out[offset..offset + SIZE];
            for (x, (p, bg)) in dest.iter_mut().zip(row).enumerate() {
                let age = ms - i32::from(self.ignition[y * SIZE + x]);
                if age < 128 {
                    let dx = (x as f32 - 255.5) * 0.5;
                    let dy = (y as f32 - CY) * 0.5;
                    let core = shadow * ramp(radius * radius - dx * dx - dy * dy, 0., 215.);
                    let f = age.max(0) as f32 / 128.;
                    let fade = |bg: u8, base: f32, v: u8| {
                        ((bg as f32 * (1. - core) + base * core) * (1. - f) + v as f32 * f) as u8
                    };
                    *p = Rgb8Pixel::new(
                        fade(bg.r, 2., p.r),
                        fade(bg.g, 4., p.g),
                        fade(bg.b, 12., p.b),
                    );
                }
            }
        }
    }
}

trait Lights {
    fn spark(&mut self, x: f32, y: f32, radius: f32, power: f32);

    fn animate(&mut self, ms: i32) {
        let t = ms as f32;
        if ms < 1200 {
            self.infall(t);
            self.orbits(t);
            self.strike(t);
        }
        if ms > 520 {
            self.current(t);
        }
    }

    // Each orbit closes after an integer number of turns in 24 s. The clock
    // wraps without a cut, and a replay still starts at the same instant.
    fn current(&mut self, t: f32) {
        let phase = (t % 24000.) / 24000.;
        let rise = ramp(t, 520., 1350.);
        // Fast inner light, slower outer lanes. Hide the far side behind
        // the black hole and let the near side skim the rim of the disk.
        for i in 0..96 {
            let lane = (i * 73 % 97) as f32 / 97.;
            let a = TAU * (phase * (6. - (lane * 4.).floor()) + i as f32 * 0.618034);
            let r = 83. + lane * 164.;
            let h = r * (0.052 + 0.071 * lane);
            let power = rise * (0.22 + 0.115 * (i % 6) as f32);
            let steps = if i % 8 == 0 { 112 } else { 14 };
            for j in 0..steps {
                let (sin, cos) = (a - j as f32 * 0.0036).sin_cos();
                let x = cos * r;
                let y = 4. + h * sin;
                let edge = ramp(x.abs(), if sin < 0. { 65. } else { 43. }, 90.)
                    * ramp(x.abs(), 248., 185.);
                let energy = power * edge * (1. - j as f32 / steps as f32);
                self.spark(x, y, 0.82, energy);
                if j == 0 && i % 8 == 0 {
                    self.spark(x, y, 7., energy * 0.42);
                    self.spark(x, y, 1.55, energy * 2.9);
                }
            }
        }
        // Hot knots trace the lensed upper arc and the inner photon ring.
        for (r, speed, offset) in [(47.8, 8., 0.), (61., 5., 0.4), (69., 4., 0.8)] {
            let head = TAU * (phase * speed + offset);
            for j in 0..180 {
                let (sin, cos) = (head - j as f32 * 0.009).sin_cos();
                let visibility = if r > 50. { ramp(sin, 0.1, -0.5) } else { 1. };
                let power = visibility * rise * (1. - j as f32 / 180.).powi(2);
                self.spark(r * cos, r * sin, 0.9, power * 1.65);
                if j % 4 == 0 {
                    self.spark(r * cos, r * sin, 5., power * 0.16);
                }
                if j == 0 {
                    self.spark(r * cos, r * sin, 12., power * 0.32);
                    self.spark(r * cos, r * sin, 2.4, power * 2.6);
                }
            }
        }
        // A comet travels along the crossbar, then a pulse runs down the jet.
        let sweep = (phase * 4.).fract();
        for j in 0..112 {
            // Take the entire tail past the fade before wrapping the head.
            let x = 610. * (sweep - 0.5) - j as f32 * 0.54;
            let power = rise * ramp(x.abs(), 242., 120.) * (1. - j as f32 / 112.).powi(2);
            self.spark(x, 4., 1.05, power * 1.85);
            if j == 0 {
                self.flare(x, 4., power * 0.58);
            }
            let y = (sweep - 0.5) * 368. - j as f32 * 0.42;
            let jet = rise * ramp(y, 0., 20.) * ramp(y, 108., 52.) * (1. - j as f32 / 112.);
            self.spark(0., y, 1.18, jet);
        }
    }

    fn flare(&mut self, x: f32, y: f32, power: f32) {
        self.spark(x, y, 44., 0.2 * power);
        self.spark(x, y, 17., 0.6 * power);
        self.spark(x, y, 6., 3. * power);
        self.spark(x, y, 3., 4. * power);
    }

    fn infall(&mut self, t: f32) {
        if t >= 760. {
            return;
        }
        // A golden-angle distribution gives the same sky on every replay.
        for i in 0..156 {
            let u = ramp(t, (i * 97 % 294) as f32, 490. + (i * 47 % 270) as f32);
            if u <= 0. || u >= 1. {
                continue;
            }
            let a = i as f32 * 2.4 + u * u * 1.9;
            let (sin, cos) = a.sin_cos();
            let distance = 90. + (i * 131 % 230) as f32;
            let r = 48. + distance * (1. - u * u);
            let power = ramp(u, 0., 0.24) * ramp(u, 1., 0.86) * (0.2 + 0.12 * (i % 6) as f32);
            let squash = 0.36 + 0.64 * u;
            for j in 0..72 {
                let tail = j as f32 / 72.;
                let dr = tail * distance * 0.18 * u;
                let arc = r * tail * 0.16 * u;
                let x = (r + dr) * cos + arc * sin;
                let y = ((r + dr) * sin - arc * cos) * squash;
                let edge = ramp((y * COS - x * SIN).abs(), 120., 96.) * ramp(x.abs(), 246., 206.);
                self.spark(x, y, 0.88, 0.58 * power * edge * (1. - tail));
            }
        }
    }

    fn orbits(&mut self, t: f32) {
        let sweep = ramp(t, 125., 602.);
        let power = ramp(sweep, 0., 0.14) * ramp(t, 990., 518.);
        if power == 0. {
            return;
        }
        for side in [-1., 1.] {
            let head = side * (sweep * PI * 1.35 - 0.35 * PI);
            for i in 0..240 {
                let tail = i as f32 / 240.;
                let (sin, cos) = (head - side * tail * 2.55).sin_cos();
                let r = 47.6 + (1. - sweep).powi(3) * (28. + tail * 95.);
                let (x, y) = (cos * r, sin * r);
                let energy = power * (1. - tail);
                self.spark(x, y, 1.5, 1.7 * energy);
                if i % 4 == 0 {
                    self.spark(x, y, 9., 0.15 * energy);
                }
            }
            let r = 47.6 + (1. - sweep).powi(3) * 28.;
            self.flare(r * head.cos(), r * head.sin(), power * sweep);
        }
    }

    fn strike(&mut self, t: f32) {
        let flash = ramp(t, 445., 600.) * ramp(t, 1030., 600.);
        if flash > 0. {
            let head = -232. + 464. * ramp(t, 400., 800.);
            for step in -268..=268 {
                let x = step as f32;
                let strength = flash * ramp(x.abs(), 237., 45.) * ramp(x, head + 14., head);
                self.spark(x, 4., 1.55, strength * 2.);
                if step % 4 == 0 {
                    self.spark(x, 4., 11., strength * 0.18);
                }
            }
            self.flare(head, 4., flash * ramp(head.abs(), 232., 190.));
        }
        let jet = ramp(t, 600., 692.) * ramp(t, 1040., 738.);
        if jet > 0. {
            let end = 5. + 113. * ramp(t, 627., 833.);
            for i in 5..end as i32 {
                self.spark(0., i as f32, 3., jet * 1.3);
            }
            self.flare(0., end, jet * 0.85);
        }
        let wave = ramp(t, 609., 1200.);
        if wave > 0. {
            let r = 12. + 109. * (1. - (1. - wave).powi(3));
            for i in 0..640 {
                let (sin, cos) = (i as f32 * TAU / 640.).sin_cos();
                self.spark(r * cos, r * sin, 1.8, 0.55 * (1. - wave).powi(3));
                // Fragments escape along the plane of the disk, ahead of the wave.
                if i % 9 == 0 {
                    let reach = r * (0.65 + (i % 41) as f32 * 0.027);
                    let power = 2. * ramp(wave, 0., 0.16) * (1. - wave).powi(2);
                    self.spark(reach * cos, reach * sin * 0.42, 1.9, power);
                }
            }
        }
    }
}

struct Sky<'a> {
    out: &'a mut [Rgb8Pixel],
    light: bool,
}

impl Lights for Sky<'_> {
    // Additive blue on black. Blend toward indigo on a bright page so
    // overlapping particles don't burn dark holes through the white disk.
    fn spark(&mut self, x: f32, y: f32, radius: f32, power: f32) {
        if power <= 0.002 {
            return;
        }
        let (x, y) = (CX + 2. * (x * COS + y * SIN), CY + 2. * (y * COS - x * SIN));
        let radius = radius * 2.;
        let left = ((x - radius) as usize).min(WIDTH);
        let right = ((x + radius + 1.) as usize).min(WIDTH);
        let top = (y - radius) as usize;
        let bottom = ((y + radius + 1.) as usize).min(HEIGHT);
        let inv = 1. / (radius * radius);
        for row in top..bottom {
            let dy = row as f32 - y;
            let start = row * WIDTH;
            let line = &mut self.out[start + left..start + right];
            for (i, p) in line.iter_mut().enumerate() {
                let dx = (left + i) as f32 - x;
                let f = 1. - (dx * dx + dy * dy) * inv;
                if f <= 0. {
                    continue;
                }
                let v = power * f * f;
                if self.light {
                    let blend =
                        |base: u8, target: f32| ((base as f32 + target * v) / (1. + v)) as u8;
                    *p = Rgb8Pixel::new(blend(p.r, 73.), blend(p.g, 121.), blend(p.b, 255.));
                } else {
                    p.r = p.r.saturating_add((v * 92.) as u8);
                    p.g = p.g.saturating_add((v * 184.) as u8);
                    p.b = p.b.saturating_add((v * 255.) as u8);
                }
            }
        }
    }
}
