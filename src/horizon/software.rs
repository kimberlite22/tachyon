//! The same black hole without a GPU, from a camera that holds still. Where each pixel's light
//! comes from never changes then, so that is worked out once per theme. A frame turns the lanes
//! and looks the gas up in them.

use super::{
    chance, is_light, ring, Camera, ARMS, CAMERA, INNER, LANES, PULSES, RACE, REACH, STEM, SWEEP,
    TABLE, TURNS, WIND,
};
use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};
use std::f32::consts::{PI, TAU};

/// The ring of light's apparent radius in the image, which horizon.slint shows 6.4 of them wide
/// and 4.4 high.
const RADIUS: f32 = 110.;
const WIDTH: usize = 704;
const HEIGHT: usize = 484;
/// The gas is followed this far out. The image fades to the page before it ends.
const FAR: f32 = 25.;
/// The finest lanes are thinner than a pixel here. Each row of the map of threads is one of the
/// next finest, from this one out.
const FINEST: usize = 2;
const FIRST: usize = (LANES[FINEST] * (INNER - 1.)) as usize;
const THREADS: usize = (LANES[FINEST] * (FAR - INNER + 1.)) as usize + 3;
const WEIGHTS: [f32; FINEST + 1] = [0.7, 1., 1.5];
/// Where each kind of lane starts in the lane table, as in horizon.wgsl.
const ROWS: [usize; FINEST + 1] = [0, 60, 130];
/// Steps per unit of brightness.
const STEPS: f32 = 256.;

/// One pixel of gas, as bright as `still + thread * the lanes over it`, and the pulse of light
/// that may pass through it.
struct Gas {
    at: u32,
    /// Row and column of the map of threads, with 8 fractional bits.
    lane: u16,
    turn: u16,
    still: u16,
    thread: u16,
    pulse: u16,
    path: u8,
    /// The ring, the stem and the glow on top of the gas.
    over: [u8; 3],
    /// How much of the page the hole hides.
    hole: u8,
}

pub(super) struct Scene {
    pub(super) page: Color,
    /// Everything but the gas.
    backdrop: SharedPixelBuffer<Rgb8Pixel>,
    gas: Vec<Gas>,
    /// The color of each step of brightness.
    heat: Vec<[u8; 3]>,
    lanes: Vec<u8>,
    /// Brightness of the threads for each sum of lanes, in quarter steps.
    contrast: Vec<u16>,
    /// The swell of light from one arm to the next.
    swell: Vec<u16>,
    paths: Vec<Path>,
}

fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Bright light rolls off to white instead of clipping.
fn expose(light: [f32; 3]) -> [u8; 3] {
    light.map(|v| ((1. - (-1.15 * v).exp()) * 255. + 0.5) as u8)
}

/// Violet through periwinkle to a white core.
fn heat(v: f32) -> [f32; 3] {
    [
        0.22 * v + 0.55 * v * v,
        0.26 * v + 0.85 * v * v,
        1.25 * v + 0.55 * v * v,
    ]
}

/// Lay light over the page. It hides as much of the page as it is bright, and at least `hole`.
fn lay(page: Rgb8Pixel, light: [u8; 3], hole: u8) -> Rgb8Pixel {
    let kept = 255 - light.into_iter().fold(hole, u8::max);
    let mix = |page: u8, light: u8| {
        light.saturating_add(((u32::from(page) * u32::from(kept) * 257 + 256) >> 16) as u8)
    };
    Rgb8Pixel::new(
        mix(page.r, light[0]),
        mix(page.g, light[1]),
        mix(page.b, light[2]),
    )
}

/// Reads `rays` between its samples and returns the distance from the hole.
fn distance(rays: &[f32], psi: f32, bent: f32) -> f32 {
    let side = if psi < ring() {
        -(1. - psi / ring()).sqrt()
    } else {
        ((psi - ring()) / (REACH - ring())).min(1.).sqrt()
    };
    let split = |v: f32, size: usize| {
        let v = (v * size as f32 - 0.5).clamp(0., size as f32 - 1.001);
        (v as usize, v.fract())
    };
    let ((x, s), (y, t)) = (split(0.5 + 0.5 * side, 2 * TABLE), split(bent / TAU, TABLE));
    let row = |y: usize| {
        let at = y * 2 * TABLE + x;
        rays[at] * (1. - s) + rays[at + 1] * s
    };
    1. / (row(y) * (1. - t) + row(y + 1) * t).max(1e-3)
}

/// Fill an image-sized list on a few threads, a band of rows each.
fn in_bands<T: Send>(all: &mut [T], fill: impl Fn(usize, &mut T) + Sync) {
    let band = WIDTH * HEIGHT.div_ceil(8);
    let fill = &fill;
    std::thread::scope(|scope| {
        for (n, items) in all.chunks_mut(band).enumerate() {
            scope.spawn(move || {
                for (i, item) in items.iter_mut().enumerate() {
                    fill(n * band + i, item);
                }
            });
        }
    });
}

/// Averages each pixel with its neighbors this far along one axis, twice.
fn blur(light: &mut [[f32; 3]], reach: usize) {
    let mut line = Vec::new();
    for (lines, length, across, along) in [(HEIGHT, WIDTH, WIDTH, 1), (WIDTH, HEIGHT, 1, WIDTH)] {
        for start in (0..lines).map(|i| i * across) {
            for _ in 0..2 {
                line.clear();
                line.extend((0..length).map(|i| light[start + i * along]));
                let mut sum = [0.; 3];
                for i in 0..length + reach {
                    let enters = line.get(i).copied().unwrap_or_default();
                    let leaves = i.checked_sub(2 * reach + 1).map_or([0.; 3], |i| line[i]);
                    for c in 0..3 {
                        sum[c] += enters[c] - leaves[c];
                    }
                    if i >= reach {
                        light[start + (i - reach) * along] =
                            sum.map(|v| v / (2 * reach + 1) as f32);
                    }
                }
            }
        }
    }
}

/// Where the light of one pixel comes from.
#[derive(Clone, Copy, Default)]
struct Hit {
    psi: f32,
    /// Along the disk and up from it, one unit from the camera.
    x: f32,
    y: f32,
    /// To the right of the hole and toward the camera, for a hit one unit from the hole.
    gas: [f32; 2],
    /// How far out the ray meets the disk directly, and after the hole has bent it half a turn
    /// further around.
    r: [f32; 2],
}

/// The gas of one hit: steady light, light that follows the threads, and that of a pulse.
struct Glow {
    still: f32,
    thread: f32,
    pulse: f32,
    r: f32,
    turn: f32,
}

impl Glow {
    /// As bright as it is on average.
    fn mean(&self) -> f32 {
        self.still + 0.85 * self.thread
    }
}

fn glow(r: f32, foot: f32, [x, near]: [f32; 2], up: f32) -> Option<Glow> {
    if !(2.6..FAR).contains(&r) {
        return None;
    }
    // Spread the sliver of gas behind the hole over the arch, so that it streams along it.
    let turn = x.atan2(near.max(near * up)) / TAU;
    let apart = (CAMERA * CAMERA + r * r - 2. * CAMERA * r * near)
        .max(0.)
        .sqrt();
    let inner = smooth(INNER - 0.35, INNER + 0.5, r);
    let core = (-((r - 6.7).max(0.) / 0.95).powi(2)).exp() * inner;
    let body = inner * (INNER / r).powf(1.35) * (1. - smooth(9., 18., r));
    let side = (turn * PI).sin();
    let plain = (0.22 + 0.78 * (-22. * side * side).exp())
        * (INNER / r).powf(0.9)
        * smooth(7., 13., r)
        * smooth(0., 8., apart);
    let beam = (1. + 0.8 * x / r.sqrt()).max(0.05).powf(1.5);
    let still = 1.05 * core + 0.14 * body + 0.02 * plain + 0.42 * smooth(3., 6.4, r) * (1. - inner);
    let thread = 0.8 * core + 0.75 * body + 0.14 * plain;
    // Even out lanes too fine to show.
    let even = smooth(0.3, 1., foot * LANES[FINEST - 1]);
    let pulse = 1.9
        * inner
        * (INNER / r).powf(0.55)
        * smooth(1., 9., apart)
        * (1. - smooth(0.12, 0.38, foot * PULSES))
        * (FAR - r).clamp(0., 1.);
    Some(Glow {
        still: beam * (still + 0.85 * even * thread),
        thread: beam * (1. - even) * thread,
        pulse: beam * pulse,
        r,
        turn: turn.rem_euclid(1.),
    })
}

/// The ring of light and the stem of the T.
fn lines(hit: &Hit, up: f32, px: f32) -> [f32; 3] {
    // Wide enough that scaling the image never breaks the line.
    let e = (hit.psi - ring()) / (0.9 * px);
    let ring = 1.5 * (-e * e).exp() + 0.05 / (1. + 0.05 * e * e);
    let mut jet = 0.;
    let down = -hit.y * CAMERA - INNER * up;
    let k = down / STEM;
    if (0. ..1.).contains(&k) {
        let width = 0.62 * (1. - k).powf(0.8) + 1.2 * (-1.9 * down).exp();
        let c = hit.x * CAMERA / width.max(px * CAMERA);
        jet = (0.95 * (-4. * c * c).exp() + 1.1 * (-1.1 * c * c).exp())
            * (1. - k).powf(1.2)
            * smooth(0., 0.2, down);
    }
    let blend = |r: f32, j: f32, jj: f32| r * ring + j * jet + jj * jet * jet;
    [
        blend(0.5, 0.14, 0.35),
        blend(1.05, 0.62, 0.45),
        blend(1.9, 1.35, 0.40),
    ]
}

/// A path that pulses of light run along.
struct Path {
    /// How far its pulses have come when the scene starts over, and each time it repeats.
    start: f32,
    speed: f32,
    repeats: u32,
    /// Its light from behind a head up to the next one.
    tail: [u16; TABLE],
}

fn paths() -> Vec<Path> {
    let path = |path: i32| {
        let orbit = (path as f32 / PULSES).max(INNER);
        let speed = RACE * (INNER / orbit).powf(1.2) * (0.8 + 0.4 * chance(path + 3));
        let repeats = (orbit / 9.).round().max(1.);
        Path {
            start: chance(path + 11),
            speed: speed.round() * repeats,
            repeats: repeats as u32,
            tail: std::array::from_fn(|i| {
                let behind = (1. - (i as f32 + 0.5) / TABLE as f32) * TAU * orbit / repeats;
                let tail = (-behind / (1.1 + 0.16 * orbit)).exp();
                (tail * smooth(0., 0.1 + 0.012 * orbit, behind) * STEPS) as u16
            }),
        }
    };
    (0..(FAR * PULSES) as i32 + 2).map(path).collect()
}

impl Scene {
    pub(super) fn new(page: Color) -> Self {
        let rays = super::rays();
        let Camera { height, roll, .. } = Camera::at(5. / 480., [0.; 2]);
        let ((up, level), (lean, straight)) = (height.sin_cos(), roll.sin_cos());
        let px = ring().tan() / RADIUS;
        let mut hits = vec![Hit::default(); WIDTH * HEIGHT];
        in_bands(&mut hits, |i, hit| {
            let x = ((i % WIDTH) as f32 + 0.5 - WIDTH as f32 / 2.) * px;
            let y = ((i / WIDTH) as f32 + 0.5 - HEIGHT as f32 / 2.) * px;
            let (x, y) = (x * straight - y * lean, -x * lean - y * straight);
            let off = x.hypot(y).max(1e-5);
            let (psi, phi) = (off.atan(), up.atan2(-level * y / off));
            let (sin, cos) = phi.sin_cos();
            *hit = Hit {
                psi,
                x,
                y,
                gas: [sin * x / off, cos * level - sin * y / off * up],
                r: [phi, phi + PI].map(|phi| distance(&rays, psi, phi)),
            };
        });
        // Keep the brighter of the two hits.
        let mut found: Vec<Option<Glow>> = (0..WIDTH * HEIGHT).map(|_| None).collect();
        in_bands(&mut found, |i, found| {
            let hit = &hits[i];
            let near = |j: usize| hits.get(i + j).unwrap_or(hit);
            for order in 0..2 {
                let r = hit.r[order];
                let step = |j: usize| (near(j).r[order] - r).abs();
                let foot = (step(1) + step(WIDTH)).clamp(0.02, 3.);
                let side = 1. - 2. * order as f32;
                let Some(mut glow) = glow(r, foot, hit.gas.map(|v| v * side), up) else {
                    continue;
                };
                if order == 1 {
                    let seen = 0.6
                        * smooth(ring(), 1.05 * ring(), hit.psi)
                        * (1. - smooth(-1.7 * up, -1.05 * up, hit.y / hit.psi.tan().max(1e-5)));
                    glow.still *= seen;
                    glow.thread *= seen;
                    glow.pulse *= seen;
                }
                if found.as_ref().is_none_or(|old| glow.mean() > old.mean()) {
                    *found = Some(glow);
                }
            }
        });

        // Bright light spills into the dark around it.
        let mut light = vec![[0.; 3]; WIDTH * HEIGHT];
        in_bands(&mut light, |i, light| {
            *light = lines(&hits[i], up, px);
            if let Some(glow) = &found[i] {
                let gas = heat(glow.mean());
                *light = std::array::from_fn(|c| light[c] + gas[c]);
            }
        });
        let mut spill = vec![[0.; 3]; WIDTH * HEIGHT];
        for (reach, share) in [(5, 0.10), (14, 0.10), (30, 0.09)] {
            blur(&mut light, reach);
            for (spill, light) in spill.iter_mut().zip(&light) {
                for (c, tint) in [0.75, 0.70, 1.15].into_iter().enumerate() {
                    spill[c] += share * tint * light[c];
                }
            }
        }

        let mut backdrop = SharedPixelBuffer::<Rgb8Pixel>::new(WIDTH as u32, HEIGHT as u32);
        let page_color = Rgb8Pixel::new(page.red(), page.green(), page.blue());
        let mut gas = Vec::new();
        let fixed = |v: f32| (v * STEPS).min(65535.) as u16;
        for (i, pixel) in backdrop.make_mut_slice().iter_mut().enumerate() {
            let hit = &hits[i];
            // How much light is left toward the edge of the image.
            let edge = |at: usize, size: usize| {
                1. - smooth(0.6, 1., (2. * (at as f32 + 0.5) / size as f32 - 1.).abs())
            };
            let left = edge(i % WIDTH, WIDTH) * edge(i / WIDTH, HEIGHT);
            let lines = lines(hit, up, px);
            let over = expose(std::array::from_fn(|c| left * (lines[c] + spill[i][c])));
            let hole = (1. - smooth(ring() - px, ring(), hit.psi))
                .max(0.94 * (1. - smooth(1.02 * ring(), 1.3 * ring(), hit.psi)));
            let hole = (hole * 255.) as u8;
            *pixel = lay(page_color, over, hole);
            let Some(glow) = &found[i] else { continue };
            if left * (glow.mean() + glow.pulse) < 0.02 {
                continue;
            }
            // The nearest lane that pulses run along, and how far this pixel is off its middle.
            let path = (glow.r * PULSES + 0.5).floor();
            let off = (glow.r * PULSES + 0.5 - path - 0.5) / PULSES;
            let wide = (0.011 + 0.0009 * glow.r).max(0.6 * px * CAMERA);
            let bright = chance(path as i32 + 7);
            let pulse = if bright < 0.35 {
                0.
            } else {
                0.4 + 0.9 * bright
            };
            gas.push(Gas {
                at: i as u32,
                lane: fixed(glow.r.max(INNER - 0.5) * LANES[FINEST] - FIRST as f32),
                turn: fixed(glow.turn * TABLE as f32),
                still: fixed(left * glow.still),
                thread: fixed(left * glow.thread),
                pulse: fixed(left * glow.pulse * pulse * (-(off / wide).powi(2)).exp()),
                path: path as u8,
                over,
                hole,
            });
        }
        let total: f32 = WEIGHTS.iter().sum();
        Self {
            page,
            backdrop,
            gas,
            heat: (0..5 * STEPS as usize)
                .map(|i| expose(heat(i as f32 / STEPS)))
                .collect(),
            lanes: super::lanes(),
            contrast: (0..=(total * 4. * 255.) as usize + 1)
                .map(|i| {
                    let grain = i as f32 / (4. * 255.) - 0.5 * total;
                    fixed((3.5 * grain - 0.45).exp().min(5.))
                })
                .collect(),
            swell: (0..TABLE)
                .map(|i| {
                    let crest = 0.5 + 0.5 * (i as f32 / TABLE as f32 * TAU).cos();
                    fixed(0.72 + 0.62 * crest * crest)
                })
                .collect(),
            paths: paths(),
        }
    }

    /// The light around the disk now, a row for each lane: of the threads, and of the swell that
    /// carries them and the gas between them.
    fn threads(&self, phase: f32) -> Vec<[u16; 2]> {
        let lanes = self.lanes.as_chunks::<TABLE>().0;
        let mut map = Vec::with_capacity(THREADS * TABLE);
        for row in FIRST..FIRST + THREADS {
            let r = row as f32 / LANES[FINEST];
            let mut sum = [0.5_f32; TABLE];
            for ((density, first), weight) in LANES.into_iter().zip(ROWS).zip(WEIGHTS) {
                // Guard the finest lanes against rounding down to their neighbor.
                let x = r * density + 1e-3;
                let t = smooth(0., 1., x.fract());
                for (lane, share) in [(x as usize, 1. - t), (x as usize + 1, t)] {
                    if share < 0.01 {
                        continue;
                    }
                    let orbit = (lane as f32 / density).max(INNER);
                    let speed = (TURNS * (INNER / orbit).powf(1.5)).round();
                    let repeats = (orbit / 5.).round().max(1.);
                    let start = (phase * speed * repeats + chance((lane + first) as i32)).fract();
                    let start = start * TABLE as f32;
                    let (from, part) = (start as usize, start.fract());
                    let (a, b) = (
                        4. * weight * share * (1. - part),
                        4. * weight * share * part,
                    );
                    let lane = &lanes[(lane + first) % TABLE];
                    for (i, sum) in sum.iter_mut().enumerate() {
                        let at = i * repeats as usize + from;
                        *sum +=
                            a * f32::from(lane[at % TABLE]) + b * f32::from(lane[(at + 1) % TABLE]);
                    }
                }
            }
            let start = ARMS * phase * SWEEP + WIND * (r / INNER).ln() / TAU;
            let start = (start.rem_euclid(1.) * TABLE as f32) as usize;
            map.extend(sum.iter().enumerate().map(|(i, v)| {
                let swell = self.swell[(start + i * ARMS as usize) % TABLE];
                let thread = self.contrast[(*v as usize).min(self.contrast.len() - 1)];
                let thread = (u32::from(thread) * u32::from(swell)) >> 8;
                [thread.min(65535) as u16, swell]
            }));
        }
        map
    }

    pub(super) fn draw(&self, phase: f32, lit: f32) -> Image {
        let mut pixels = self.backdrop.clone();
        self.paint(pixels.make_mut_slice(), phase, lit);
        Image::from_rgb8(pixels)
    }

    fn paint(&self, out: &mut [Rgb8Pixel], phase: f32, lit: f32) {
        let page = Rgb8Pixel::new(self.page.red(), self.page.green(), self.page.blue());
        let threads = self.threads(phase);
        let heads: Vec<u32> = self
            .paths
            .iter()
            .map(|path| ((path.start + phase * path.speed).fract() * 65536.) as u32)
            .collect();
        for gas in &self.gas {
            let (row, across) = (usize::from(gas.lane >> 8), u32::from(gas.lane & 255));
            let (column, along) = (usize::from(gas.turn >> 8), u32::from(gas.turn & 255));
            let next = (column + 1) % TABLE;
            let row = &threads[row * TABLE..][..2 * TABLE];
            let ([a, swell], b) = (row[column], row[next][0]);
            let (c, d) = (row[TABLE + column][0], row[TABLE + next][0]);
            let mix = |a: u16, b: u16| u32::from(a) * (256 - along) + u32::from(b) * along;
            let thread = (mix(a, b) >> 8) * (256 - across) + (mix(c, d) >> 8) * across;
            let mut level = ((u32::from(gas.still) * u32::from(swell)) >> 8)
                + ((u64::from(gas.thread) * u64::from(thread)) >> 16) as u32;
            if gas.pulse > 0 {
                let path = &self.paths[usize::from(gas.path)];
                let at = u32::from(gas.turn) * path.repeats + heads[usize::from(gas.path)];
                let tail = path.tail[usize::from((at >> 8) as u8)];
                level += (u32::from(gas.pulse) * u32::from(tail)) >> 8;
            }
            let [r, g, b] = self.heat[(level as usize).min(self.heat.len() - 1)];
            // Two exposures of the same film.
            let both = |a: u8, b: u8| a + ((u32::from(255 - a) * u32::from(b) * 257) >> 16) as u8;
            let [red, green, blue] = gas.over;
            let light = [both(r, red), both(g, green), both(b, blue)];
            out[gas.at as usize] = lay(page, light, gas.hole);
        }
        // Dim light rises through blue.
        if lit < 1. {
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
