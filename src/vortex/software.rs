//! The same vortex without a GPU, from a camera that holds still. Which stroke of light shows in
//! a pixel depends only on how far around and how far in it is, so that is worked out once. A
//! frame slides one painted sheet of strokes down the funnel.

use super::is_light;
use super::scene::{brushes, sink, smooth, Moment, Random, BRUSH, BRUSHES, CAMERA, SPINS, WELLS};
use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};
use std::f32::consts::TAU;

/// The most pixels from the middle of the eye to its rim. Larger scenes are drawn at a half or a
/// third of their size and scaled up, because every pixel costs time on every frame.
const LARGEST: usize = 165;
/// The sheet of strokes: samples around the funnel and down it, how many radians of the way in it
/// covers before it repeats, and how often it slides past each time the scene repeats.
const AROUND: usize = 2048;
const DOWN: usize = 256;
const LENGTH: f32 = 8.2;
const SLIDES: f32 = 17.;
const STROKES: usize = 260;
/// Smaller copies of the sheet, for where the funnel squeezes it.
const COPIES: usize = 5;
/// Where the rims end and the funnel starts.
const LIP: f32 = 1.235;

/// One pixel of the funnel.
struct Spot {
    at: u32,
    /// Around the sheet, and down it with 8 fractional bits.
    column: u16,
    row: u16,
    copy: u8,
    /// How light a stroke of full brightness is here, and what the ring adds to it.
    gain: u8,
    ring: u8,
    /// How much of the page it covers.
    cover: u8,
}

/// The image, whose shape vortex.slint knows too.
#[derive(Clone, Copy)]
struct Canvas {
    width: usize,
    height: usize,
    /// Of the eye.
    radius: f32,
}

impl Canvas {
    fn new(radius: usize) -> Self {
        let radius = radius.max(1) as f32 / radius.div_ceil(LARGEST).max(1) as f32;
        let side = |share: f32| (share * radius).round() as usize;
        Self {
            width: side(6.4),
            height: side(5.),
            radius,
        }
    }

    /// One value for every pixel, filled in on a few threads, a band of rows each.
    fn fill<T: Send>(self, fill: impl Fn(usize) -> T + Sync) -> Vec<T> {
        let band = (self.width * self.height.div_ceil(8)).max(1);
        let (all, fill) = (self.width * self.height, &fill);
        std::thread::scope(|scope| {
            let bands: Vec<_> = (0..all)
                .step_by(band)
                .map(|from| {
                    let band = from..(from + band).min(all);
                    scope.spawn(move || band.map(fill).collect::<Vec<_>>())
                })
                .collect();
            let bands = bands.into_iter();
            bands
                .flat_map(|band| band.join().expect("shading"))
                .collect()
        })
    }
}

pub(super) struct Scene {
    pub(super) page: Color,
    /// The radius of the eye on the page, in physical pixels.
    pub(super) radius: i32,
    /// Everything but the funnel.
    backdrop: SharedPixelBuffer<Rgb8Pixel>,
    funnel: Vec<Spot>,
    sheets: [Vec<u8>; COPIES],
    /// The color of each step of brightness.
    colors: Vec<[u8; 3]>,
}

/// Bright light rolls off to white instead of clipping.
fn expose(light: [f32; 3]) -> [f32; 3] {
    light.map(|v| 1. - (-v).exp())
}

/// Deep blue, royal blue, azure, ice and white, as in the icon and vortex.wgsl.
fn ramp(tone: f32) -> [f32; 3] {
    const INKS: [[f32; 3]; 5] = [
        [0.03, 0.04, 0.30],
        [0.12, 0.18, 0.86],
        [0.24, 0.50, 0.98],
        [0.60, 0.90, 0.988],
        [0.985, 0.988, 0.988],
    ];
    let k = 4. * tone.clamp(0., 1.);
    let i = (k as usize).min(3);
    let light = |c: usize, ink: usize| -(1. - INKS[ink][c]).ln();
    std::array::from_fn(|c| light(c, i) + (light(c, i + 1) - light(c, i)) * (k - i as f32))
}

/// Where the camera sees the page's middle, one radius of the eye apart.
struct View {
    pitch: (f32, f32),
    yaw: (f32, f32),
}

impl View {
    /// The point this far along the camera's own axis that shows at this place on the page.
    fn point(&self, [x, y]: [f32; 2], depth: f32) -> [f32; 3] {
        let near = (CAMERA - depth) / CAMERA;
        let ((sp, cp), (sy, cy)) = (self.pitch, self.yaw);
        let (x, y) = (x * near, y * near);
        let level = depth * cp - y * sp;
        [
            x * cy - level * sy,
            y * cp + depth * sp,
            level * cy + x * sy,
        ]
    }

    /// Where the funnel shows at this place on the page.
    fn funnel(&self, at: [f32; 2]) -> [f32; 3] {
        // The camera looks almost straight down it, so a few steps toward it are enough.
        let mut depth = 0.;
        for _ in 0..9 {
            let [x, y, z] = self.point(at, depth);
            // Most strokes ride a little over the funnel.
            depth += 0.85 * (sink(x.hypot(y).max(1.)) + 0.10 - z);
        }
        self.point(at, depth)
    }

    /// Where it shows on the flat page of the rims.
    fn flat(&self, at: [f32; 2]) -> [f32; 2] {
        let height = |depth: f32| self.point(at, depth)[2];
        let (a, b) = (height(-1.), height(1.));
        let [x, y, _] = self.point(at, -1. - 2. * a / (b - a));
        [x, y]
    }

    /// Where a point in space shows on the page, and how much larger it looks.
    fn seen(&self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        let ((sp, cp), (sy, cy)) = (self.pitch, self.yaw);
        let (x, level) = (x * cy + z * sy, z * cy - x * sy);
        let size = CAMERA / (CAMERA - (y * sp + level * cp));
        [x * size, (y * cp - level * sp) * size, size]
    }
}

/// The strokes, painted over each other like the blades of the GPU's vortex.
fn sheet() -> Vec<u8> {
    let mut random = Random(0x63a4_d5de);
    let brushes = brushes();
    let mut sheet = vec![0.0_f32; AROUND * DOWN];
    for i in 0..STROKES {
        let layer = i as f32 / STROKES as f32;
        let crest = layer > 0.92;
        let loose = random.unit() < 0.30;
        let (angle, start) = (random.angle(loose), random.unit() * DOWN as f32);
        let long = random.between(1.1, 2.7) / LENGTH * DOWN as f32;
        let wide = 0.17 * (0.30 + 0.70 * random.unit().powf(1.5)) * if crest { 0.5 } else { 1. };
        let tone = if crest {
            0.95
        } else {
            0.32 + 0.34 * layer * random.unit() + 0.10 * (random.unit() - 0.5)
        };
        let brush = &brushes[(random.unit() * BRUSHES as f32) as usize % BRUSHES];
        for down in 0..long as usize {
            let t = (down as f32 + 0.5) / long;
            let half = wide * 3.4 * t.powf(1.15) * (1. - t).powf(0.95) / TAU * AROUND as f32;
            let row = (start as usize + down) % DOWN * AROUND;
            let middle = angle / TAU * AROUND as f32;
            let reach = (1.45 * half + 1.) as i32;
            for across in -reach..=reach {
                let x = across as f32 / half.max(0.5);
                let at = (middle as i32 + across).rem_euclid(AROUND as i32) as usize;
                let under = &mut sheet[row + at];
                let cover = ((1. - x.abs()) * half + 0.5).clamp(0., 1.);
                // It shades what lies under it.
                *under *= 1. - 0.55 * (1. - smooth(0.9, 1.45, x.abs()));
                if cover > 0. {
                    let sample = (0.5 + 0.5 * x).clamp(0., 0.999) * BRUSH as f32;
                    let [stroke, slope] = brush[sample as usize];
                    let bend = 0.95 * x + 1.5 * (slope - 0.5);
                    let square = (1. + bend * bend).sqrt().recip();
                    let facing = ((0.80 - 0.45 * bend) * square).max(0.);
                    let shine = ((0.93 - 0.36 * bend) * square).max(0.).powi(30);
                    let rim = (-((1. - x.abs()) * half / 1.2).powi(2)).exp();
                    let light = (tone + 0.22 * (stroke - 0.5)) * (0.30 + 0.85 * facing)
                        + 0.30 * shine * (0.3 + 0.7 * stroke)
                        + 0.10 * rim;
                    *under += (light - *under) * cover;
                }
            }
        }
    }
    sheet
        .iter()
        .map(|v| (v.clamp(0., 1.) * 255.) as u8)
        .collect()
}

/// The eye and its rims, on their flat page.
fn eye(view: &View, at: [f32; 2], wells: &[([f32; 2], f32, f32)], brush: &[[f32; 2]]) -> [f32; 3] {
    let [x, y] = view.flat(at);
    let (r, angle) = (x.hypot(y), y.atan2(x));
    // A colder light falls on the rims from the upper left.
    let sky = 0.5 + 0.5 * (angle - 2.3).cos();
    let ring = |tone: f32, middle: f32, half: f32| {
        let across = (r - middle) / half;
        let round = (1. - 0.75 * across * across).max(0.);
        let stroke = brush[((0.5 + 0.5 * across).clamp(0., 0.999) * BRUSH as f32) as usize][0];
        let lit = (0.40 + 0.70 * round) * (0.7 + 0.5 * sky);
        (across.abs() < 1.).then(|| {
            ramp(tone * (0.60 + 0.42 * sky) + 0.30 * (stroke - 0.5) + 0.12 * round).map(|v| v * lit)
        })
    };
    let mut light = if r < 0.985 {
        let mut deep = [0.006, 0.008, 0.020];
        for (middle, radius, shine) in wells {
            let off = ((at[0] - middle[0]).hypot(at[1] - middle[1]) - radius) / 0.012;
            let glow = ramp(0.3).map(|v| v * shine * (-off * off).exp());
            deep = std::array::from_fn(|c| deep[c] + glow[c]);
        }
        deep
    } else {
        ramp(0.02).map(|v| 0.4 * v)
    };
    for (tone, middle, half) in [
        (0.62, 1.13, 0.105),
        (0.86, 1.045, 0.024),
        (0.5, 0.972, 0.010),
    ] {
        light = ring(tone, middle, half).unwrap_or(light);
    }
    let glow = 0.10 * (-7. * (r - 1.05).abs()).exp();
    expose([
        light[0] + 0.5 * glow,
        light[1] + 0.8 * glow,
        light[2] + 1.6 * glow,
    ])
}

impl Scene {
    pub(super) fn new(page: Color, radius: i32) -> Self {
        let canvas = Canvas::new(radius.max(1) as usize);
        let Canvas { width, height, .. } = canvas;
        let still = Moment::at(5. / 480., [0.35, 0.]);
        let view = View {
            pitch: still.pitch.sin_cos(),
            yaw: still.yaw.sin_cos(),
        };
        let wells: Vec<_> = (1..WELLS)
            .map(|i| {
                let deep = 1. - i as f32 / WELLS as f32;
                let [x, y, size] = view.seen([0., 0., -0.15 - 7.5 * deep * deep]);
                let shine = 0.16 * (1. - deep).powf(1.4);
                ([x, y], (0.97 - 0.10 * deep) * size, shine)
            })
            .collect();
        let brush = brushes().swap_remove(1);
        let place = |i: usize, x: f32, y: f32| {
            let x = (i % width) as f32 + x - width as f32 / 2.;
            let y = (i / width) as f32 + y - height as f32 / 2.;
            [x / canvas.radius, -y / canvas.radius]
        };
        let paper = [page.red(), page.green(), page.blue()].map(|v| f32::from(v) / 255.);
        let seen: Vec<([f32; 3], Option<Spot>)> = canvas.fill(|i| {
            let at = place(i, 0.5, 0.5);
            let [x, y] = view.flat(at);
            let past = ((x.hypot(y) - LIP) * canvas.radius + 0.5).clamp(0., 1.);
            // The rims are thinner than a few pixels, so look at each pixel nine times.
            let mut still = paper;
            if past < 1. {
                let mut sum = [0.; 3];
                for j in 0..9 {
                    let at = place(
                        i,
                        (j % 3) as f32 / 3. + 1. / 6.,
                        (j / 3) as f32 / 3. + 1. / 6.,
                    );
                    let light = eye(&view, at, &wells, &brush);
                    sum = std::array::from_fn(|c| sum[c] + light[c] / 9.);
                }
                still = sum;
            }
            if past == 0. {
                return (still, None);
            }
            let [x, y, _] = view.funnel(at);
            let (r, angle) = (x.hypot(y), y.atan2(x));
            let far = (at[0] / 3.2).hypot(at[1] / 2.5);
            let near = (1. - smooth(1.3, 3.9, r)).powf(1.5);
            let cover = smooth(0., 0.14, near) * (1. - smooth(0.72, 1., far)) * past;
            if cover < 0.004 {
                return (still, None);
            }
            let q = (3.9 / (r - 1.2).max(0.012)).ln() / 0.9;
            let sheen = 1. + 0.16 * (2. * (angle - 2.15)).cos();
            let sky = 0.90 + 0.16 * (angle - 2.3).cos();
            // Samples of the sheet that fall on one pixel here.
            let steep = (1. / r).hypot(1. / (0.9 * (r - 1.2).max(0.012)));
            let squeeze = AROUND as f32 / TAU * steep / canvas.radius;
            let spot = Spot {
                at: i as u32,
                column: ((angle - q) / TAU * AROUND as f32).rem_euclid(AROUND as f32) as u16,
                row: ((q / LENGTH).rem_euclid(1.) * 65535.) as u16,
                copy: (squeeze.log2().ceil().max(0.) as usize).min(COPIES - 1) as u8,
                gain: ((0.34 + 0.50 * near) * sheen * sky * 255.).min(255.) as u8,
                ring: (0.50 * (-2.8 * (r - 1.2).max(0.)).exp() * 255.) as u8,
                cover: (cover * 255.) as u8,
            };
            (still, Some(spot))
        });
        let mut backdrop = SharedPixelBuffer::new(width as u32, height as u32);
        let to_byte = |v: f32| (v * 255. + 0.5) as u8;
        for (pixel, (still, _)) in backdrop.make_mut_slice().iter_mut().zip(&seen) {
            let [r, g, b] = still.map(to_byte);
            *pixel = Rgb8Pixel::new(r, g, b);
        }
        let first = sheet();
        let mut sheets = [const { Vec::new() }; COPIES];
        sheets[0] = first;
        for copy in 1..COPIES {
            let half = |pair: &[u8]| ((u16::from(pair[0]) + u16::from(pair[1])) / 2) as u8;
            sheets[copy] = sheets[copy - 1].chunks(2).map(half).collect();
        }
        Self {
            page,
            radius,
            backdrop,
            funnel: seen.into_iter().filter_map(|(_, spot)| spot).collect(),
            sheets,
            colors: (0..512)
                .map(|i| {
                    let tone = i as f32 / 340.;
                    expose(ramp(tone).map(|v| v * (0.30 + 0.95 * tone))).map(to_byte)
                })
                .collect(),
        }
    }

    pub(super) fn draw(&self, phase: f32, lit: f32) -> Image {
        let mut pixels = self.backdrop.clone();
        self.paint(pixels.make_mut_slice(), phase, lit);
        Image::from_rgb8(pixels)
    }

    fn paint(&self, out: &mut [Rgb8Pixel], phase: f32, lit: f32) {
        let around = ((SPINS * phase).fract() * AROUND as f32) as usize;
        let slid = ((SLIDES * phase).fract() * 65536.) as u32;
        for spot in &self.funnel {
            let down = (u32::from(spot.row) + 65536 - slid) & 65535;
            let (row, past) = ((down >> 8) as usize, down & 255);
            let column = (usize::from(spot.column) + AROUND - around) % AROUND;
            let (width, column) = (AROUND >> spot.copy, column >> spot.copy);
            let sheet = &self.sheets[usize::from(spot.copy)];
            let above = u32::from(sheet[row * width + column]);
            let below = u32::from(sheet[(row + 1) % DOWN * width + column]);
            let stroke = above * (256 - past) + below * past;
            let level = ((stroke * u32::from(spot.gain)) >> 15) + u32::from(spot.ring) / 2;
            let [r, g, b] = self.colors[(level as usize).min(self.colors.len() - 1)];
            let under = &mut out[spot.at as usize];
            // The page shows between the strokes.
            let cover = (u32::from(spot.cover) * (level * 3).min(257)) >> 8;
            let lay = |page: u8, light: u8| {
                ((u32::from(page) * (256 - cover) + u32::from(light) * cover) >> 8) as u8
            };
            *under = Rgb8Pixel::new(lay(under.r, r), lay(under.g, g), lay(under.b, b));
        }
        // Dim light rises through blue.
        if lit < 1. {
            let page = Rgb8Pixel::new(self.page.red(), self.page.green(), self.page.blue());
            let share = |power: f32| (lit.powf(power) * 256.) as u32;
            let [red, green, blue] = match is_light(self.page) {
                true => [share(1.); 3],
                false => [share(2.), share(1.5), share(1.)],
            };
            let mix = |page: u8, lit: u8, share: u32| {
                ((u32::from(page) * (256 - share) + u32::from(lit) * share) >> 8) as u8
            };
            for p in out {
                *p = Rgb8Pixel::new(
                    mix(page.r, p.r, red),
                    mix(page.g, p.g, green),
                    mix(page.b, p.b, blue),
                );
            }
        }
    }
}
