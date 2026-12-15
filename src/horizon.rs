//! One-shot new-tab effect. All positions are in the icon's pixel space, tilted
//! with the disk. Only this small patch changes, even on a maximized window.

use slint::{Color, Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use std::cell::OnceCell;
use std::f32::consts::{PI, TAU};

const WIDTH: usize = 640;
const HEIGHT: usize = 320;
const SIZE: usize = 256;
const CX: f32 = 320.0;
const CY: f32 = 155.0;
const COS: f32 = 0.95233;
const SIN: f32 = 0.30506;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Default)]
pub struct Horizon {
    mark: OnceCell<Mark>,
    settled: OnceCell<Image>,
}

struct Mark {
    pixels: Pixels,
    // Time in milliseconds at which each part of the mark lights up.
    ignition: Vec<u16>,
}

fn ramp(t: f32, from: f32, to: f32) -> f32 {
    ((t - from) / (to - from)).clamp(0., 1.)
}

/// Slint's software renderer recomputes radial gradients for every pixel of
/// every repaint. A small, opaque texture is enough for the soft blue halo.
pub fn halo(page: Color, light: bool) -> Image {
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(128, 128);
    for (i, p) in pixels.make_mut_slice().iter_mut().enumerate() {
        let dx = ((i % 128) as f32 - 63.5) / 64.;
        let dy = ((i / 128) as f32 - 63.5) / 64.;
        let weight = (1. - dx * dx - dy * dy).max(0.).powi(3) * if light { 0.09 } else { 0.21 };
        let mix = |base: u8, blue: f32| (base as f32 * (1. - weight) + blue * weight).round() as u8;
        *p = Rgb8Pixel::new(
            mix(page.red(), 53.),
            mix(page.green(), 71.),
            mix(page.blue(), 207.),
        );
    }
    Image::from_rgb8(pixels)
}

impl Mark {
    fn new() -> Self {
        let pixels = crate::favicon::decode_png(include_bytes!("../assets/icon.png"))
            .and_then(|image| image.to_rgba8_premultiplied())
            .expect("bundled Horizon PNG");
        assert_eq!(
            (pixels.width(), pixels.height()),
            (SIZE as u32, SIZE as u32)
        );
        let ignition = (0..SIZE * SIZE)
            .map(|i| {
                // Inverse of the disk transform used by the moving lights.
                let dx = (i % SIZE) as f32 - 127.5;
                let dy = (i / SIZE) as f32 - 122.5;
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
            .collect();
        Self { pixels, ignition }
    }

    fn reveal(&self, out: &mut [Rgba8Pixel], ms: i32) {
        let rows = self.pixels.as_slice().as_chunks::<SIZE>().0;
        // The hole is opaque beneath the incoming light, even on a white page.
        let shadow = ramp(ms as f32, 90., 320.);
        let radius = 48. * (1. - (1. - shadow).powi(3));
        for (y, row) in rows.iter().enumerate() {
            let offset = (y + (HEIGHT - SIZE) / 2) * WIDTH + (WIDTH - SIZE) / 2;
            let dest = &mut out[offset..offset + SIZE];
            for (x, (p, src)) in dest.iter_mut().zip(row).enumerate() {
                if src.a == 0 {
                    continue;
                }
                let age = ms - i32::from(self.ignition[y * SIZE + x]);
                if age >= 128 {
                    *p = *src;
                } else {
                    let dx = x as f32 - 127.5;
                    let dy = y as f32 - 122.5;
                    let d2 = dx * dx + dy * dy;
                    let core = shadow * ramp(radius * radius - d2, 0., 215.);
                    let f = age.max(0) as f32 / 128.;
                    let fade = |v: u8, base: f32| (v as f32 * f + base * core * (1. - f)) as u8;
                    *p = Rgba8Pixel::new(
                        fade(src.r, 2.),
                        fade(src.g, 4.),
                        fade(src.b, 12.),
                        fade(src.a, 255.),
                    );
                }
            }
        }
    }
}

impl Horizon {
    pub fn frame(&self, ms: i32, light: bool) -> Image {
        if ms >= 1200 {
            // Resolve to the full-detail icon once, including at high display scales.
            return self
                .settled
                .get_or_init(|| {
                    crate::favicon::decode_png(include_bytes!("../assets/icon-512.png"))
                        .expect("bundled high-resolution Horizon PNG")
                })
                .clone();
        }
        let mark = self.mark.get_or_init(Mark::new);
        let mut pixels = Pixels::new(WIDTH as u32, HEIGHT as u32);
        let out = pixels.make_mut_slice();
        mark.reveal(out, ms);
        let mut sky = Sky { out, light };
        let t = ms as f32;
        sky.infall(t);
        sky.orbits(t);
        sky.strike(t);
        Image::from_rgba8_premultiplied(pixels)
    }
}

struct Sky<'a> {
    out: &'a mut [Rgba8Pixel],
    light: bool,
}

impl Sky<'_> {
    // Accumulate small, feathered points directly in premultiplied RGBA.
    // No offscreen layers, per-frame PNG decode or screen-sized blur.
    fn spark(&mut self, x: f32, y: f32, radius: f32, power: f32) {
        if power <= 0.002 {
            return;
        }
        let (x, y) = (CX + x * COS + y * SIN, CY - x * SIN + y * COS);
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
                let (r, g) = if self.light && p.a < 180 {
                    (0.18, 0.35)
                } else {
                    (0.36, 0.72)
                };
                p.r = p.r.saturating_add((v * r * 255.) as u8);
                p.g = p.g.saturating_add((v * g * 255.) as u8);
                p.b = p.b.saturating_add((v * 255.) as u8);
                p.a = p.a.saturating_add((v * 255.) as u8);
            }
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
            for j in 0..22 {
                let tail = j as f32 / 22.;
                let dr = tail * distance * 0.18 * u;
                let arc = r * tail * 0.16 * u;
                let x = (r + dr) * cos + arc * sin;
                let y = ((r + dr) * sin - arc * cos) * squash;
                let edge = ramp((y * COS - x * SIN).abs(), 152., 116.) * ramp(x.abs(), 276., 222.);
                self.spark(x, y, 1.45, power * edge * (1. - tail));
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
            let head = -255. + 510. * ramp(t, 400., 800.);
            for step in -268..=268 {
                let x = step as f32;
                let strength = flash * ramp(x.abs(), 268., 45.) * ramp(x, head + 14., head);
                self.spark(x, 4., 1.55, strength * 2.);
                if step % 4 == 0 {
                    self.spark(x, 4., 11., strength * 0.18);
                }
            }
            self.flare(head, 4., flash);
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
            let r = 12. + 146. * (1. - (1. - wave).powi(3));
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
