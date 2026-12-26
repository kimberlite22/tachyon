//! The same black hole without a GPU. Where each pixel's light comes from never changes, so
//! that is worked out once per theme. A frame turns the lanes and looks the gas up in them.

use super::{
    is_light, ray_column, Random, ARMS, INNER, LANES, OUTER, RING, ROWS, SPAN, SWEEP, SWELL, TABLE,
    TILT, TURNS, VIEW, WIND,
};
use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};
use std::f32::consts::{PI, TAU};

/// A quarter wider than the mark. horizon.slint shows the image at this shape.
const WIDTH: usize = 640;
const HEIGHT: usize = 512;
const UNIT: f32 = HEIGHT as f32 / SPAN;
/// Nothing shines further out than this, just inside the image.
const EDGE: f32 = 13.8;
/// The thread map has a row for each fine lane, from this one out.
const FIRST: usize = (LANES[2] * (INNER - 1.)) as usize;
const THREADS: usize = (LANES[2] * (OUTER - INNER + 1.)) as usize + 3;
/// How long each pixel takes to light up, and when the last one has.
const LIGHTING: f32 = 800.;
const LANDED: i32 = 1600;
/// Steps per unit of brightness.
const STEPS: f32 = 256.;

/// One pixel of gas, as bright as `still + thread * the lanes over it`.
struct Gas {
    at: u32,
    /// Row and column of the thread map. The row has 8 fractional bits.
    lane: u16,
    turn: u8,
    /// Like `delays`, which times the light on top.
    delay: u8,
    still: u16,
    thread: u16,
    /// The ring, the jet and spilled light on top of the gas, then how much page they hide.
    over: [u8; 4],
}

pub(super) struct Scene {
    pub(super) page: Color,
    /// Everything but the gas, as it looks once lit.
    backdrop: SharedPixelBuffer<Rgb8Pixel>,
    /// When each pixel starts to light up, in 8 ms steps from 256 ms before the opening.
    delays: Vec<u8>,
    gas: Vec<Gas>,
    /// Color and cover for each step of brightness.
    heat: Vec<[u8; 4]>,
    lanes: Vec<u8>,
    /// Brightness of the threads for each sum of lanes, in quarter steps.
    contrast: Vec<u16>,
    /// The wave of light from one arm to the next.
    wave: Vec<u16>,
}

const WEIGHTS: [f32; 3] = [0.70, 1.15, 1.05];

fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Bright light rolls off to white instead of clipping. The last number is how much page it hides.
fn expose([r, g, b]: [f32; 3], cover: f32) -> [u8; 4] {
    let [r, g, b] = [r, g, b].map(|v| 1. - (-1.2 * v).exp());
    [r, g, b, cover.clamp(0., 1.)].map(|v| (v * 255. + 0.5) as u8)
}

/// Lay light over the page, `fade` 256ths of it.
fn lay(page: Rgb8Pixel, light: [u8; 4], fade: u32) -> Rgb8Pixel {
    let kept = 255 * 256 - u32::from(light[3]) * fade;
    let mix = |page: u8, light: u8| {
        ((u32::from(light) * fade * 255 + u32::from(page) * kept) / (255 * 256)).min(255) as u8
    };
    Rgb8Pixel::new(
        mix(page.r, light[0]),
        mix(page.g, light[1]),
        mix(page.b, light[2]),
    )
}

/// Reads `rays` between its samples and returns the distance from the hole.
fn distance(rays: &[f32], b: f32, bent: f32) -> f32 {
    let split = |v: f32| {
        let v = (v * TABLE as f32 - 0.5).clamp(0., TABLE as f32 - 1.001);
        (v as usize, v.fract())
    };
    let ((x, s), (y, t)) = (split(ray_column(b)), split(bent / TAU));
    let row = |y: usize| {
        let at = y * TABLE + x;
        rays[at] * (1. - s) + rays[at + 1] * s
    };
    1. / (row(y) * (1. - t) + row(y + 1) * t).max(1e-3)
}

/// Fill an image-sized list on a few threads, a band of rows each, and collect what else turns up.
fn in_bands<T: Send, R: Send>(
    all: &mut [T],
    fill: impl Fn(usize, &mut T) -> Option<R> + Sync,
) -> Vec<R> {
    let band = WIDTH * HEIGHT.div_ceil(8);
    let fill = &fill;
    std::thread::scope(|scope| {
        let bands: Vec<_> = all
            .chunks_mut(band)
            .enumerate()
            .map(|(n, items)| {
                scope.spawn(move || {
                    let items = items.iter_mut().enumerate();
                    items
                        .filter_map(|(i, item)| fill(n * band + i, item))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let done = bands
            .into_iter()
            .flat_map(|band| band.join().expect("shading"));
        done.collect()
    })
}

/// Along the disk, up from it, and the distance from the center.
fn place(i: usize) -> (f32, f32, f32) {
    let x = ((i % WIDTH) as f32 + 0.5 - WIDTH as f32 / 2.) / UNIT;
    let y = ((i / WIDTH) as f32 + 0.5 - HEIGHT as f32 / 2.) / UNIT;
    let (x, y) = (x * TILT[0] - y * TILT[1], -x * TILT[1] - y * TILT[0]);
    (x, y, (x * x + y * y).sqrt().max(1e-3))
}

/// When something that starts to light up at this time does, in the steps of `delays`.
fn step(start: f32) -> u8 {
    ((start + 256.) / 8.) as u8
}

/// Where a ray meets the disk: how far around the hole it has bent, how far out it lands
/// directly, and how far out after the hole has bent it half a turn further.
type Hit = [f32; 3];

/// Light that never moves and when it starts, and the gas behind it.
fn shade(i: usize, hits: &[Hit], light: bool) -> ([u8; 4], u8, Option<Gas>) {
    let (x, y, b) = place(i);
    if b > OUTER {
        return ([0; 4], step(100.), None);
    }
    let px = 1. / UNIT;
    // Wide enough that scaling the image never breaks the line.
    let e = (b - RING) / (0.9 * px);
    let ring = ((-e * e).exp() + 0.05 / (1. + 0.1 * e * e)) * (1. + 0.45 * x / b);
    let mut jet = 0.;
    let k = (-y - 0.42) / 12.6;
    if x.abs() < 3. && (0. ..1.).contains(&k) {
        let down = k * 12.6;
        let c = x / (0.66 * (1. - k).powf(0.72) + 1.35 * (-2. * down).exp()).max(px);
        jet = (1.25 * (-4.5 * c * c).exp() + 0.72 * (-1.2 * c * c).exp())
            * (1. - k).powf(1.1)
            * smooth(0., 0.25, down);
    }
    let arc = (b - 6.4).max(0.);
    let plane = (-(y + 0.5).abs() * 1.1 / (1. + 0.05 * x.abs())).exp();
    let halo = (0.11 * (-0.5 * arc).exp()
        + 0.036 / (1. + 0.035 * arc * arc)
        + 0.05 * plane / (1. + 0.016 * x * x))
        * smooth(RING, RING + 2., b)
        * (1. - smooth(8., EDGE, b))
        * if light { 0.45 } else { 1. };
    let hole = 1. - smooth(RING - px, RING, b);
    let shine = |ring: f32, jet: f32, halo: f32| {
        let blend =
            |r: f32, j: f32, jj: f32, h: f32| 0.72 * r * ring + j * jet + jj * jet * jet + h * halo;
        [
            blend(0.42, 0.10, 0.30, 0.12),
            blend(0.95, 0.52, 0.42, 0.26),
            blend(1.9, 1.25, 0.40, 1.),
        ]
    };
    let color = shine(ring, jet, halo);
    let mut over = expose(color, hole.max(1.6 * jet));
    if light {
        // The shadow runs up to the disk, and light tints instead of adding.
        let shade = hole.max(0.94 * (1. - smooth(RING + 0.2, 7., b)));
        let edge = shade * (1. - shade);
        let ink = [0.012, 0.010, 0.06].map(|v| v * shade);
        let ink = [
            ink[0] + 0.1 * edge,
            ink[1] + 0.12 * edge,
            ink[2] + 1.1 * edge,
        ];
        over[3] = over[2].max((shade * 255.) as u8);
        for (o, ink) in over.iter_mut().zip(ink) {
            *o = o.saturating_add((ink * 255.) as u8);
        }
    }

    // Keep the brighter of the two hits.
    let near = |j: usize| hits.get(i + j).unwrap_or(&hits[i]);
    let mut best: Option<Gas> = None;
    let phi = hits[i][0];
    for order in 0..2 {
        let r = hits[i][order + 1];
        if !(INNER - 0.6..OUTER).contains(&r) {
            continue;
        }
        let step_to = |j: usize| (near(j)[order + 1] - r).abs();
        let foot = (step_to(1) + step_to(WIDTH)).min(2.);
        let soft = foot.max(0.28);
        let mut level = smooth(INNER - soft, INNER + soft, r)
            * (1. - smooth(INNER + 2., OUTER, r))
            * (1. + x / (r * r.sqrt()) * VIEW[1]).max(0.).powf(1.25)
            * (1. - 0.6 * jet.min(1.))
            * 1.2;
        if order == 0 {
            // Seen edge-on, the near side of the disk is the crossbar of the T.
            level *= 1. + 0.75 * (1. - smooth(0.5, 1.7, phi)) * (1. - smooth(3., 9., x.abs()));
        } else {
            level *= 0.5 * smooth(RING, RING + 0.5, b) * (1. - smooth(-0.9, 0.1, y));
        }
        if level < 0.01 {
            continue;
        }
        let fall = (INNER / r.max(INNER)).powf(3.4);
        let core = 0.62 * (-((r - INNER - 0.35) / 0.62).powi(2)).exp();
        // Even out threads too fine to show, which are about 1.1 on average.
        let blur = (foot * LANES[1] * 1.3 - 0.35).clamp(0., 1.);
        let threads = level * (0.89 * fall + 0.19 + 0.4 * core);
        let still = level * (0.16 * fall + 0.27 * core) + 1.1 * blur * threads;
        let threads = (1. - blur) * threads;
        let fixed = |v: f32| (v * STEPS).min(65535.) as u16;
        let (still, thread) = (fixed(still), fixed(threads));
        if best
            .as_ref()
            .is_some_and(|g| g.still + g.thread > still + thread)
        {
            continue;
        }
        // Spread the sliver of gas behind the hole over the arch, so that it streams along it.
        let (sin, cos) = phi.sin_cos();
        let side = 1. - 2. * order as f32;
        let toward = side * (cos * VIEW[1] - sin * y / b * VIEW[0]);
        let azimuth = (side * sin * x / b).atan2(toward.max(toward * VIEW[0]));
        best = Some(Gas {
            at: i as u32,
            lane: fixed(r.max(INNER - 0.5) * LANES[2] - FIRST as f32),
            turn: ((azimuth / TAU).rem_euclid(1.) * TABLE as f32) as usize as u8,
            delay: step(60. + 45. * (r - INNER) + 100. * order as f32),
            still,
            thread,
            over,
        });
    }
    let delay = match light {
        true if b < 7. => -250.,
        false if ring > 0.2 => -250.,
        false if jet > 0.05 => 260. + 350. * k,
        _ => 100.,
    };
    (over, step(delay), best)
}

impl Scene {
    pub(super) fn new(page: Color) -> Self {
        let light = is_light(page);
        let rays = super::rays();
        let mut hits: Vec<Hit> = vec![[f32::MAX; 3]; WIDTH * HEIGHT];
        in_bands(&mut hits, |i, hit| {
            let (_, y, b) = place(i);
            if b < OUTER && y.abs() < INNER + 6. {
                let phi = VIEW[0].atan2(-VIEW[1] * y / b);
                *hit = [phi, distance(&rays, b, phi), distance(&rays, b, phi + PI)];
            }
            None::<()>
        });
        let mut overs = vec![([0; 4], 0); WIDTH * HEIGHT];
        let gas = in_bands(&mut overs, |i, lit| {
            let (over, delay, gas) = shade(i, &hits, light);
            *lit = (over, delay);
            gas
        });
        let mut backdrop = SharedPixelBuffer::<Rgb8Pixel>::new(WIDTH as u32, HEIGHT as u32);
        let out = backdrop.make_mut_slice();
        out.fill(Rgb8Pixel::new(page.red(), page.green(), page.blue()));
        Self::stars(out, light);
        for (pixel, (over, _)) in out.iter_mut().zip(&overs) {
            *pixel = lay(*pixel, *over, 256);
        }
        let delays = overs.iter().map(|(_, delay)| *delay).collect();

        let heat = (0..4 * STEPS as usize)
            .map(|i| {
                let v = i as f32 / STEPS;
                // Deep indigo through electric blue to a white core.
                let color = [
                    0.15 * v + 0.40 * v * v * v,
                    0.28 * v + 0.66 * v * v,
                    1.35 * v + 0.3 * v * v,
                ];
                let mut color = expose(color, 1.15 * v);
                if light {
                    color[3] = color[2];
                }
                color
            })
            .collect();
        let total: f32 = WEIGHTS.iter().sum();
        let contrast = (0..=(total * 4. * 255.) as usize + 1)
            .map(|i| {
                let grain = i as f32 / (4. * 255.) - 0.5 * total;
                ((3.5 * grain - 0.42).exp() * STEPS).min(65535.) as u16
            })
            .collect();
        Self {
            page,
            backdrop,
            delays,
            gas,
            heat,
            lanes: super::lanes(),
            contrast,
            wave: (0..TABLE)
                .map(|i| {
                    let crest = 0.5 + 0.5 * (i as f32 / TABLE as f32 * TAU).cos();
                    ((1. + SWELL * (2. * smooth(0., 1., crest) - 1.)) * STEPS) as u16
                })
                .collect(),
        }
    }

    /// Faint stars around the disk. The hole has already pushed their light outward.
    fn stars(out: &mut [Rgb8Pixel], light: bool) {
        let mut random = Random(0x1234_5679);
        for _ in 0..110 {
            let (x, y) = (random.unit() - 0.5, random.unit() - 0.5);
            let bright = 0.1 + 0.8 * random.unit().powi(6);
            let (x, y) = (x * WIDTH as f32, y * HEIGHT as f32);
            let beta = (x * x + y * y).sqrt().max(1.);
            let pushed = 0.5 + (0.25 + (RING * UNIT / beta).powi(2)).sqrt();
            let x = x * pushed + WIDTH as f32 / 2.;
            let y = y * pushed + HEIGHT as f32 / 2.;
            for row in y as usize..y as usize + 3 {
                for column in x as usize..x as usize + 3 {
                    let (dx, dy) = (column as f32 - 1. - x, row as f32 - 1. - y);
                    let v = bright * (-1.1 * (dx * dx + dy * dy)).exp();
                    if column < WIDTH && row < HEIGHT {
                        let p = &mut out[row * WIDTH + column];
                        let star = if light {
                            [0.08, 0.11, 0.26, 0.42].map(|c| (c * v * 255.) as u8)
                        } else {
                            [0.68, 0.81, 1., 0.].map(|c| (c * v * 255.) as u8)
                        };
                        *p = lay(*p, star, 256);
                    }
                }
            }
        }
    }

    /// The light around the disk now, a row for each fine lane: of the threads, and of the
    /// wave that carries them and the gas between them.
    fn threads(&self, phase: f32) -> Vec<[u16; 2]> {
        let lanes = self.lanes.as_chunks::<TABLE>().0;
        let mut map = Vec::with_capacity(THREADS * TABLE);
        for row in FIRST..FIRST + THREADS {
            let r = row as f32 / LANES[2];
            let mut sum = [0.5_f32; TABLE];
            for ((density, first), weight) in LANES.into_iter().zip(ROWS).zip(WEIGHTS) {
                // Guard the fine lanes against rounding down to their neighbor.
                let x = r * density + 1e-3;
                let t = smooth(0., 1., x.fract());
                for (lane, share) in [(x as usize, 1. - t), (x as usize + 1, t)] {
                    if share < 0.01 {
                        continue;
                    }
                    let orbit = (lane as f32 / density).max(INNER);
                    let turned = phase * (TURNS * (INNER / orbit).powf(1.5)).round() * TABLE as f32;
                    let (from, part) = (turned as usize, turned.fract());
                    let (a, b) = (
                        4. * weight * share * (1. - part),
                        4. * weight * share * part,
                    );
                    let lane = &lanes[(lane + first) % TABLE];
                    for (i, sum) in sum.iter_mut().enumerate() {
                        *sum += a * f32::from(lane[(i + from) % TABLE])
                            + b * f32::from(lane[(i + from + 1) % TABLE]);
                    }
                }
            }
            let arms = ARMS * TABLE as f32;
            let start = arms * phase * SWEEP + WIND * (r / INNER).ln() / TAU * TABLE as f32;
            let start = start.rem_euclid(TABLE as f32) as usize;
            map.extend(sum.iter().enumerate().map(|(i, v)| {
                let wave = self.wave[(start + i * ARMS as usize) % TABLE];
                let thread = self.contrast[(*v as usize).min(self.contrast.len() - 1)];
                let thread = (u32::from(thread) * u32::from(wave)) >> 8;
                [thread.min(65535) as u16, wave]
            }));
        }
        map
    }

    pub(super) fn draw(&self, ms: i32, phase: f32) -> Image {
        let mut pixels = self.backdrop.clone();
        self.paint(pixels.make_mut_slice(), ms, phase);
        Image::from_rgb8(pixels)
    }

    fn paint(&self, out: &mut [Rgb8Pixel], ms: i32, phase: f32) {
        let page = Rgb8Pixel::new(self.page.red(), self.page.green(), self.page.blue());
        let fades: [u32; 256] = std::array::from_fn(|i| {
            (256. * smooth(0., LIGHTING, (ms + 256 - 8 * i as i32) as f32)) as u32
        });
        // Light on a dark page rises through blue, as it does while it heats up.
        let dark = !is_light(self.page);
        let warm = |fade: u32| match dark {
            true => [
                (fade * fade) >> 8,
                ((fade * fade) >> 9) + fade / 2,
                fade,
                fade,
            ],
            false => [fade; 4],
        };
        if ms < LANDED {
            for (p, delay) in out.iter_mut().zip(&self.delays) {
                let fade = warm(fades[usize::from(*delay)]);
                let mix = |page: u8, lit: u8, fade: u32| {
                    ((u32::from(page) * (256 - fade) + u32::from(lit) * fade) >> 8) as u8
                };
                *p = Rgb8Pixel::new(
                    mix(page.r, p.r, fade[0]),
                    mix(page.g, p.g, fade[1]),
                    mix(page.b, p.b, fade[2]),
                );
            }
        }
        let threads = self.threads(phase);
        for gas in &self.gas {
            let at = gas.at as usize;
            let row = usize::from(gas.lane >> 8) * TABLE + usize::from(gas.turn);
            let part = u32::from(gas.lane & 255);
            let [thread, wave] = threads[row];
            let thread =
                u32::from(thread) * (256 - part) + u32::from(threads[row + TABLE][0]) * part;
            let level = ((u32::from(gas.still) * u32::from(wave)) >> 8)
                + ((u64::from(gas.thread) * u64::from(thread)) >> 16) as u32;
            let fade = fades[usize::from(gas.delay)];
            let heat = self.heat[((level * fade) >> 8).min(self.heat.len() as u32 - 1) as usize];
            let fade = warm(fades[usize::from(self.delays[at])]);
            let mut light = [0; 4];
            for (i, (light, heat)) in light.iter_mut().zip(heat).enumerate() {
                // Two exposures of the same film.
                let over = (u32::from(gas.over[i]) * fade[i]) >> 8;
                *light = (u32::from(heat) + over - u32::from(heat) * over / 255) as u8;
            }
            out[at] = lay(page, light, 256);
        }
    }
}
