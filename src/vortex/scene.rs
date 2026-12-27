//! What the vortex in Tachyon's app icon is made of: ribbons of light that spiral down a funnel
//! into a ringed eye. Lengths are in radii of the eye, and angles in radians.

use std::f32::consts::{PI, TAU};

/// How far the camera is from the eye.
pub const CAMERA: f32 = 5.2;
/// A blade shades what lies under it this far past its edge, in half widths.
pub const SHADE: f32 = 0.45;
/// Rings down the walls of the eye, and how many fall past each time the scene repeats.
pub const WELLS: usize = 16;
pub const FALLS: f32 = 58.;
/// How often the sparks on a blade run past each time the scene repeats.
pub const GLINTS: f32 = 19.;
/// Turns of the whole vortex each time the scene repeats.
pub const SPINS: f32 = 3.;
const BLADES: usize = 380;
const STRANDS: usize = 700;
const SPARKS: usize = 100;
/// Different brushed surfaces, and samples across each.
pub const BRUSHES: usize = 64;
pub const BRUSH: usize = 256;

// What a ribbon is.
pub const STRAND: f32 = 0.;
pub const BLADE: f32 = 1.;
pub const WELL: f32 = 2.;
pub const HOOP: f32 = 3.;
pub const PUPIL: f32 = 4.;

/// Everything about one ribbon that never changes. The names are those in vortex.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Ribbon {
    /// The angle it comes in at, how far it is when the scene starts, how often it falls in each
    /// time the scene repeats and how long it is. For a circle: its radius and depth.
    pub course: [f32; 4],
    /// How far out it starts, how fast it closes in, how far it keeps outside the others and how
    /// wide it is.
    pub shape: [f32; 4],
    /// How high it rides over the funnel, or the roll of a circle, then where its waves and its
    /// roll start, and its tone.
    pub ride: [f32; 4],
    /// What it is, its light or whether it is a white crest, its brushed surface and how far out
    /// it still shows.
    pub look: [f32; 4],
}

/// Painted in this order, each over the ones before it.
pub struct Ribbons {
    pub well: Vec<Ribbon>,
    pub blades: Vec<Ribbon>,
    pub strands: Vec<Ribbon>,
    pub rims: Vec<Ribbon>,
}

/// The same numbers on every start, so each new tab opens on the same vortex.
pub struct Random(pub u32);

impl Random {
    pub fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }

    pub fn between(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * self.unit()
    }

    /// Roughly normal around zero.
    pub fn spread(&mut self) -> f32 {
        1.15 * (self.unit() + self.unit() + self.unit() - 1.5)
    }

    /// Where a ribbon comes in: most join one of the two arms, the rest come from anywhere.
    pub fn angle(&mut self, loose: bool) -> f32 {
        if loose {
            self.between(0., TAU)
        } else {
            (self.unit() * 2.).floor() * PI + 0.40 * self.spread()
        }
    }
}

pub fn ribbons() -> Ribbons {
    let mut random = Random(0x63a4_d5de);
    let circle = |radius, depth, half, roll, tone, look| Ribbon {
        course: [radius, depth, 0., 0.],
        shape: [0., 0., 0., half],
        ride: [roll, 0., 0., tone],
        look,
    };
    let pupil = circle(0.5, -0.12, 0.5, 0., 0., [PUPIL, 0., 0., 0.]);
    let wells = (0..WELLS).map(|i| Ribbon {
        course: [i as f32, 0., 0., 0.],
        ride: [1.2, 0., 0., 0.3],
        look: [WELL, 0., 0., 0.],
        ..Default::default()
    });
    let well = std::iter::once(pupil).chain(wells).collect();
    let mut falling = |kind: f32, i: usize, all: usize| {
        let layer = i as f32 / all as f32;
        let spark = kind == STRAND && i >= STRANDS;
        let loose = kind == STRAND || random.unit() < 0.30;
        let crest = kind == BLADE && layer > 0.92;
        // Whole falls each time the scene repeats leave no seam.
        let falls = if spark {
            random.between(22., 40.)
        } else {
            random.between(14., 20.)
        };
        let long = match (kind == BLADE, spark) {
            (true, _) => random.between(1.1, 2.7),
            (_, true) => random.between(0.10, 0.30),
            _ => random.between(0.5, 1.7),
        };
        let size = random.unit().powf(1.5);
        let shine = random.unit().powi(5);
        Ribbon {
            course: [random.angle(loose), random.unit(), falls.round(), long],
            shape: [
                random.between(3.2, 4.6),
                random.between(0.80, 1.),
                0.16 * random.unit(),
                match (kind == BLADE, spark) {
                    (true, _) => 0.36 * (0.30 + 0.70 * size),
                    (_, true) => 0.004,
                    _ => 0.005,
                },
            ],
            ride: [
                if kind == BLADE {
                    0.55 * (0.05 + 0.34 * layer)
                } else {
                    0.9 * random.unit() * random.unit()
                },
                random.between(0., TAU),
                random.between(0., TAU),
                0.01 + 0.32 * layer * random.unit() + 0.08 * (random.unit() - 0.5),
            ],
            look: [
                kind,
                match (kind == BLADE, spark) {
                    (true, _) => f32::from(crest),
                    (_, true) => 1.1,
                    _ => 0.15 + 1.8 * shine,
                },
                (random.unit() * BRUSHES as f32).floor(),
                if loose { 3.0 } else { 3.9 },
            ],
        }
    };
    Ribbons {
        well,
        blades: (0..BLADES).map(|i| falling(BLADE, i, BLADES)).collect(),
        strands: (0..STRANDS + SPARKS)
            .map(|i| falling(STRAND, i, STRANDS + SPARKS))
            .collect(),
        rims: vec![
            circle(1.13, -0.06, 0.115, 0.55, 0.62, [HOOP, 0.5, 1., 0.]),
            circle(1.045, 0.03, 0.024, 0.25, 0.86, [HOOP, 0.9, 2., 0.]),
            circle(1., -0.02, 0.020, 0.40, 0.02, [HOOP, 0., 3., 0.]),
            circle(0.972, -0.05, 0.010, 0.40, 0.42, [HOOP, 0.6, 4., 0.]),
        ],
    }
}

pub fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// The funnel everything slides down, as in vortex.wgsl.
pub fn sink(r: f32) -> f32 {
    0.42 * (r - 1.2) - 0.62 * (-2.4 * (r - 1.)).exp()
}

/// What moves all at once. Every wave fits the repeat, so the scene never jumps.
pub struct Moment {
    pub pitch: f32,
    pub yaw: f32,
    /// How far the vortex has spun.
    pub spin: f32,
    /// A slow surge of light closes in on the eye: how far out it is and how strong. When it
    /// arrives the rims flare.
    pub front: f32,
    pub surge: f32,
    pub flare: f32,
}

impl Moment {
    /// The camera sways, and leans a little toward the pointer, which is from -1 to 1 across the
    /// page.
    pub fn at(phase: f32, look: [f32; 2]) -> Self {
        let turn = TAU * phase;
        let beat = 20. * (24. * phase).fract();
        Self {
            pitch: -0.30 + 0.10 * (12. * turn).sin() + 0.10 * look[1],
            yaw: 0.20 * (9. * turn).sin() + 0.12 * look[0],
            spin: SPINS * turn,
            front: 3.6 * (-0.115 * beat).exp() + 0.1,
            surge: smooth(0., 5., beat),
            flare: 0.4 * (-(beat - 10.2).powi(2) / 4.).exp(),
        }
    }
}

/// Smooth noise between 0 and 1 that repeats after this many cells.
fn noise(cells: &[f32], at: f32) -> f32 {
    let at = at.rem_euclid(1.) * cells.len() as f32;
    let t = at.fract();
    let near = cells[at as usize % cells.len()];
    let far = cells[(at as usize + 1) % cells.len()];
    near + (far - near) * t * t * (3. - 2. * t)
}

/// The strokes across each brushed surface: how light they are and how steep, around a half.
pub fn brushes() -> Vec<Vec<[f32; 2]>> {
    let mut random = Random(0x2f6b_91c3);
    (0..BRUSHES)
        .map(|_| {
            let [broad, fine, finest] =
                [12, 35, 73].map(|cells| (0..cells).map(|_| random.unit()).collect::<Vec<_>>());
            (0..BRUSH)
                .map(|i| {
                    let x = (i as f32 + 0.5) / BRUSH as f32;
                    let rise = |cells: &[f32]| {
                        let step = 0.27 / cells.len() as f32;
                        noise(cells, x + step) - noise(cells, x - step)
                    };
                    let height = 0.8 * (noise(&broad, x) - 0.5)
                        + 0.55 * (noise(&fine, x) - 0.5)
                        + 0.35 * (noise(&finest, x) - 0.5);
                    [
                        (0.5 + height).clamp(0., 1.),
                        (0.5 + 0.5 * (rise(&fine) + 0.6 * rise(&finest))).clamp(0., 1.),
                    ]
                })
                .collect()
        })
        .collect()
}
