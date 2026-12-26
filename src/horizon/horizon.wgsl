// Horizon's shared dimensions are declared in front of this file by gpu.rs. Lengths
// around the hole are in units of its mass.

struct Frame {
    // Page width, height, mark diameter and mark center Y in physical pixels.
    view: vec4f,
    // Milliseconds since the opening began, how far the sky is through its repeat,
    // whether the page is bright, and physical pixels per logical pixel.
    clock: vec4f,
}
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var rays: texture_2d<f32>;
@group(0) @binding(2) var lanes: texture_2d<f32>;
@group(0) @binding(3) var clamped: sampler;
@group(0) @binding(4) var wrapped: sampler;

const TAU = 6.28318530718;
const PI = 3.14159265359;
// Nothing around the hole shines further out than this.
const EDGE = 21.0;

struct Quad {
    @builtin(position) position: vec4f,
    @location(0) @interpolate(flat) star: vec4f,
    @location(1) @interpolate(flat) shape: vec4f,
}

// Physical pixels per unit of the hole's mass.
fn unit() -> f32 {
    return max(1.0, frame.view.z) / SPAN;
}

fn center() -> vec2f {
    return vec2f(frame.view.x * 0.5, frame.view.w);
}

// From one down to zero.
fn fade(from_x: f32, to_x: f32, x: f32) -> f32 {
    return 1.0 - smoothstep(from_x, to_x, x);
}

fn ease(from_ms: f32, to_ms: f32) -> f32 {
    let t = clamp((frame.clock.x - from_ms) / (to_ms - from_ms), 0.0, 1.0);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

// Sine and cosine of the viewer's height above the disk. They swing down into its plane as it
// lights up, then drift up and back, so the bent light keeps changing shape.
fn viewer() -> vec2f {
    let drift = 0.5 - 0.5 * cos(TAU * 20.0 * frame.clock.y);
    let angle = asin(VIEW.x) + radians(5.5 * drift + 16.0 * (1.0 - ease(-200.0, 2600.0)));
    return vec2f(sin(angle), cos(angle));
}

@vertex
fn vertex(@builtin(vertex_index) id: u32, @location(0) seed: vec4f) -> Quad {
    let corner = vec2f(f32(id & 1u), f32(id >> 1u)) * 2.0 - 1.0;
    if seed.w < 0.0 {
        let clip = (center() + corner * EDGE * unit()) / frame.view.xy * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0);
        return Quad(vec4f(clip, 0.0, 1.0), vec4f(viewer(), 0.0, 0.0), vec4f(0.0));
    }
    // The sky slides along the disk as the viewer orbits. A mass bends the light
    // of every star around it, so none can cross the hole: they part and pass.
    let far = max(center(), frame.view.xy - center());
    let reach = 2.0 * length(far) + 80.0;
    let along = (fract(seed.x + frame.clock.y * (3.0 + floor(seed.z * 3.0))) - 0.5) * reach;
    let across = (seed.y - 0.5) * reach;
    let source = vec2f(along * TILT.x + across * TILT.y, across * TILT.x - along * TILT.y);
    let bend = RING * RING * unit() * unit() * step(1.0, frame.view.z);
    let beta = max(0.5, length(source));
    let theta = 0.5 * (beta + sqrt(beta * beta + 4.0 * bend));
    let dir = source / beta;
    let bright = seed.w;
    let px = max(1.0, frame.clock.w);
    let width = px * (1.25 + 0.6 * bright);
    let stretch = min(theta / beta, 14.0);
    let squeeze = 1.0 / (1.0 + bend / (theta * theta));
    let size = vec2f(width * stretch, max(width * squeeze, 0.75 * px));
    let bulge = size.x * size.x / (2.0 * theta);
    let local = corner * (size * 2.2 + vec2f(0.0, bulge * 3.0) + 1.0);
    let at = center() + dir * (theta + local.y) + vec2f(-dir.y, dir.x) * local.x;
    let clip = (at / frame.view.xy - 0.5) * vec2f(2.0, -2.0);
    return Quad(vec4f(clip, 0.0, 1.0), vec4f(dir * theta, size), vec4f(bright, seed.z, theta, 1.0));
}

fn dither(p: vec2f) -> f32 {
    return (fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715)))) - 0.5) / 255.0;
}

fn starlight(q: Quad, p: vec2f) -> vec4f {
    let r = length(p);
    let theta = q.shape.z;
    let c = dot(p, q.star.xy) / (r * theta);
    let s = (p.y * q.star.x - p.x * q.star.y) / (r * theta);
    let d = vec2f(atan2(s, c) * theta, r - theta) / q.star.zw;
    let light = exp(-1.6 * dot(d, d)) * q.shape.x * ease(-200.0, 1000.0);
    let warm = smoothstep(0.80, 1.0, fract(q.shape.y * 7.31));
    let tint = mix(vec3f(0.62, 0.78, 1.0), vec3f(1.0, 0.90, 0.80), warm);
    if frame.clock.z > 0.5 {
        return vec4f(0.20, 0.27, 0.62, 1.0) * light * 0.42;
    }
    return vec4f(tint * light, 0.0);
}

// Every lane of the disk keeps its own steady orbit, the inner ones faster.
// Blending neighbors instead of shearing one image keeps the lanes from winding up.
fn orbiting(r: f32, turn: f32, density: f32, row: f32, footprint: f32) -> f32 {
    let x = r * density;
    let i = floor(x);
    let t = fract(x);
    var v = vec2f(0.0);
    for (var k = 0; k < 2; k++) {
        let lane = i + f32(k);
        let speed = round(TURNS * pow(INNER / max(INNER, lane / density), 1.5));
        v[k] = textureSampleLevel(lanes, wrapped, vec2f(turn + frame.clock.y * speed, (lane + row + 0.5) / TABLE), 0.0).x;
    }
    let sharp = mix(v.x, v.y, t * t * (3.0 - 2.0 * t));
    return mix(sharp, 0.5, clamp(footprint * density - 0.75, 0.0, 1.0));
}

// Deep indigo through electric blue to a white core.
fn heat(v: f32) -> vec3f {
    return vec3f(0.15 * v + 0.40 * v * v * v, 0.28 * v + 0.66 * v * v, 1.35 * v + 0.3 * v * v);
}

// How far around the disk this gas is, from 0 to 1. Seen edge-on, a sliver of it behind the hole
// is bent over the whole arch and would light up all at once. Spread the gas there evenly
// instead, so that it streams along the arch.
fn around(gas: vec2f, height: f32) -> f32 {
    return atan2(gas.x, max(gas.y, gas.y * height)) / TAU;
}

fn disk(r: f32, foot: f32, turn: f32, x: f32) -> f32 {
    if r < INNER - 0.6 || r > OUTER {
        return 0.0;
    }
    let broad = orbiting(r, turn, LANES.x, ROWS.x, foot) - 0.5;
    let mid = orbiting(r, turn, LANES.y, ROWS.y, foot) - 0.5;
    let fine = orbiting(r, turn, LANES.z, ROWS.z, foot) - 0.5;
    let grain = 0.70 * broad + 1.15 * mid + 1.05 * fine;
    let soft = max(0.28, foot);
    let inner = smoothstep(INNER - soft, INNER + soft, r);
    let rim = fade(INNER + 2.0, OUTER, r);
    let fall = pow(INNER / max(r, INNER), 3.4);
    // Matter coming toward the viewer is brighter. Real beaming would leave the far side black.
    let beam = pow(1.0 + x / (r * sqrt(r)), 1.25);
    let thread = exp(3.5 * grain - 0.42);
    let crest = 0.5 + 0.5 * cos(TAU * ARMS * (turn + frame.clock.y * SWEEP) + WIND * log(r / INNER));
    let wave = 1.0 + SWELL * (2.0 * smoothstep(0.0, 1.0, crest) - 1.0);
    // The hottest gas hugs the inner edge.
    let core = exp(-pow((r - INNER - 0.35) / 0.62, 2.0));
    return inner * rim * beam * wave * (1.05 * fall * mix(1.0, thread, 0.85) + 0.19 * thread
        + 0.42 * core * mix(1.0, thread, 0.6));
}

@fragment
fn fragment(q: Quad) -> @location(0) vec4f {
    let at = q.position.xy - center();
    if q.shape.w > 0.5 {
        return starlight(q, at);
    }
    let view = q.star.xy;
    // The view settles toward the hole as it lights up.
    let m = at / (unit() * (0.94 + 0.06 * ease(-1500.0, 1500.0)));
    // Along the disk, and up from it.
    let p = vec2f(m.x * TILT.x - m.y * TILT.y, -m.x * TILT.y - m.y * TILT.x);
    let b = length(p);
    let px = 1.0 / unit();
    let sin_a = p.y / max(b, 1e-3);
    let cos_a = p.x / max(b, 1e-3);

    // Where the ray meets the plane of the disk: once directly, and again after
    // the hole has bent it half a turn further around.
    let phi = atan2(view.x, -view.y * sin_a);
    let col = b - RING;
    let u = 0.5 + 0.5 * sign(col) * sqrt(min(1.0, abs(col) / 12.0));
    let first = 1.0 / max(1e-3, textureSampleLevel(rays, clamped, vec2f(u, phi / TAU), 0.0).x);
    let second = 1.0 / max(1e-3, textureSampleLevel(rays, clamped, vec2f(u, (phi + PI) / TAU), 0.0).x);
    let gas = vec2f(sin(phi) * cos_a, cos(phi) * view.y - sin(phi) * sin_a * view.x);

    // Lanes pack tighter where the image is compressed. Fade what no longer fits in a pixel.
    let foot = clamp(vec2f(fwidth(first), fwidth(second)), vec2f(0.0), vec2f(2.0));
    // Seen edge-on, the near side of the disk is the crossbar of the T.
    let bar = 1.0 + 0.75 * fade(0.5, 1.7, phi) * fade(3.0, 9.0, abs(p.x));
    let front = disk(first, foot.x, around(gas, view.x), p.x) * bar;
    let behind = disk(second, foot.y, around(-gas, view.x), p.x) * smoothstep(RING, RING + 0.5, b) * fade(-0.9, 0.1, p.y);
    // A small mark has no room for faint threads.
    let gain = mix(1.7, 1.0, smoothstep(120.0, 1000.0, frame.view.z));
    // The disk heats from its inner edge outward, from indigo to white.
    let spread = ease(60.0, 1300.0);
    let later = 45.0 * (min(vec2f(first, second), vec2f(OUTER)) - INNER);
    let near = front * ease(60.0, 900.0 + later.x);
    let far = behind * ease(200.0, 1000.0 + later.y);
    var light = heat(near * gain) + heat(far * 0.5 * gain) * (1.0 - min(near, 1.0));

    // The ring of light that circled the hole before escaping.
    let sharp = max(0.045, 0.62 * px);
    let e = (b - RING) / sharp;
    let ring = (exp(-e * e) + 0.05 / (1.0 + 0.10 * e * e)) * min(1.0, 0.085 / sharp) * (1.0 + 0.45 * cos_a);
    light += vec3f(0.42, 0.95, 1.9) * ring * 0.72 * ease(-250.0, 550.0);

    // The jet that makes the T. It leaves from the near inner edge, behind the gas in front of it.
    var jet = 0.0;
    let y = -p.y - INNER * view.x + 0.02;
    if y > 0.0 && y < 12.6 {
        let k = y / 12.6;
        let w = 0.66 * pow(1.0 - k, 0.72) + 1.35 * exp(-y * 2.0);
        let c = p.x / max(w, px * 0.9);
        let flow = textureSampleLevel(lanes, wrapped, vec2f(k * 0.3 - frame.clock.y * 36.0, (c * 4.0 + 128.5) / TABLE), 0.0).x;
        let thin = min(1.0, w / (px * 0.9));
        let head = smoothstep(0.0, 0.35, 1.35 * ease(450.0, 1500.0) - k);
        jet = (1.25 * exp(-4.5 * c * c) + 0.72 * exp(-1.2 * c * c + 4.0 * min(1.0, 0.25 * w / px) * (flow - 0.5)))
            * pow(1.0 - k, 1.1) * smoothstep(0.0, 0.25, y) * thin * head
            * (1.0 - 0.8 * min(near * gain, 1.0) * smoothstep(0.08, 0.16, view.x));
        light = light * (1.0 - 0.6 * clamp(jet, 0.0, 1.0)) + vec3f(0.10, 0.52, 1.25) * jet + vec3f(0.30, 0.42, 0.40) * jet * jet;
    }

    // Light spilled into the surrounding dark, further along the plane of the disk.
    let arc = max(0.0, b - 6.4);
    let plane = exp(-abs(p.y + 0.5) * 1.1 / (1.0 + 0.05 * abs(p.x))) / (1.0 + 0.016 * p.x * p.x);
    let halo = (0.11 * exp(-arc * 0.5) + 0.036 / (1.0 + arc * arc * 0.035) + 0.05 * plane)
        * smoothstep(RING, RING + 2.0, b) * fade(9.0, EDGE, b) * mix(1.0, 0.45, frame.clock.z);
    light += vec3f(0.12, 0.26, 1.0) * halo * spread;

    light = 1.0 - exp(-1.2 * light);
    let glow = max(light.r, max(light.g, light.b));
    let hole = fade(RING - px, RING, b) * ease(0.0, 500.0);
    if frame.clock.z > 0.5 {
        // On a bright page the shadow runs up to the disk, and light tints instead of adding.
        let shade = max(hole, 0.94 * fade(RING + 0.2, 7.0, b) * ease(0.0, 700.0));
        let a = max(shade, glow);
        let ink = vec3f(0.012, 0.010, 0.06) * shade + vec3f(0.10, 0.12, 1.1) * shade * (1.0 - shade);
        return vec4f(light + ink + dither(q.position.xy), a);
    }
    let solid = clamp(1.6 * (max(front, behind) * spread + jet), 0.0, 1.0);
    return vec4f(light + dither(q.position.xy), max(hole, solid));
}
