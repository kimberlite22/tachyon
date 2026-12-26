// The dimensions Horizon's renderers share are declared in front of this file by gpu.rs.
// Lengths are in units of the hole's mass, and angles in radians.

struct Frame {
    // Page width and height, then the center of the hole, in physical pixels.
    page: vec4f,
    // Physical pixels per unit of the image one unit from the camera, how far the scene has lit
    // up, how far it is through its repeat, and where the page needs it calmer.
    view: vec4f,
    // Cosine and sine of the camera's roll, then sine and cosine of its height above the disk.
    camera: vec4f,
    paper: vec4f,
}
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var rays: texture_2d<f32>;
@group(0) @binding(2) var lanes: texture_2d<f32>;
@group(0) @binding(3) var wrapped: sampler;
@group(0) @binding(4) var glow: texture_2d<f32>;
@group(0) @binding(5) var clamped: sampler;

const TAU = 6.28318530718;
const PI = 3.14159265359;

struct Pixel {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vertex(@builtin(vertex_index) id: u32) -> Pixel {
    let uv = vec2f(f32((id << 1u) & 2u), f32(id & 2u));
    return Pixel(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), uv);
}

// From one down to zero.
fn fade(from_x: f32, to_x: f32, x: f32) -> f32 {
    return 1.0 - smoothstep(from_x, to_x, x);
}

// The same number for the same lane on every device.
fn chance(lane: f32) -> f32 {
    let a = u32(i32(lane)) * 747796405u + 2891336453u;
    let b = ((a >> ((a >> 28u) + 4u)) ^ a) * 277803737u;
    return f32((b >> 22u) ^ b) / 4294967295.0;
}

// How far from the hole light arriving `psi` off its center was after bending `phi` around it.
// The threads are finer than a filtered texture's steps, so blend its samples here.
fn distance_along(psi: f32, phi: f32) -> f32 {
    let inside = 0.5 - 0.5 * sqrt(max(0.0, 1.0 - psi / RING));
    let outside = 0.5 + 0.5 * sqrt(clamp((psi - RING) / (REACH - RING), 0.0, 1.0));
    let column = select(outside, inside, psi < RING);
    let at = clamp(vec2f(column, phi / TAU) * RAYS - 0.5, vec2f(0.0), RAYS - 1.001);
    let i = vec2i(at);
    let t = fract(at);
    let near = mix(textureLoad(rays, i, 0).x, textureLoad(rays, i + vec2i(1, 0), 0).x, t.x);
    let far = mix(textureLoad(rays, i + vec2i(0, 1), 0).x, textureLoad(rays, i + 1, 0).x, t.x);
    return 1.0 / max(mix(near, far, t.y), 1e-3);
}

// Every lane keeps its own steady orbit, the inner ones faster. Blending neighbors instead of
// shearing one image keeps them from winding up. Lanes too fine for a pixel even out.
fn thread(r: f32, turn: f32, density: f32, row: f32, foot: f32) -> f32 {
    let blur = smoothstep(0.3, 1.0, foot * density);
    if blur == 1.0 {
        return 0.0;
    }
    let x = r * density;
    let i = floor(x);
    let t = fract(x);
    var v = vec2f(0.0);
    for (var k = 0; k < 2; k++) {
        let lane = i + f32(k);
        let orbit = max(INNER, lane / density);
        let near = INNER / orbit;
        let speed = round(TURNS * near * sqrt(near));
        // Wide lanes repeat, so that their light stays as long as it is further in.
        let repeats = max(1.0, round(orbit / 5.0));
        let along = (turn + frame.view.z * speed) * repeats + chance(lane + row);
        v[k] = textureSampleLevel(lanes, wrapped, vec2f(along, (lane + row + 0.5) / TABLE), 0.0).x;
    }
    return (mix(v.x, v.y, t * t * (3.0 - 2.0 * t)) - 0.5) * (1.0 - blur);
}

// Pulses of light, each racing along a thread of its own with a long tail behind it.
fn pulses(r: f32, turn: f32, foot: f32) -> f32 {
    let seen = fade(0.12, 0.38, foot * PULSES);
    let x = r * PULSES + 0.5;
    let lane = floor(x);
    let bright = chance(lane + 7.0);
    if seen == 0.0 || bright < 0.35 {
        return 0.0;
    }
    let orbit = max(INNER, lane / PULSES);
    let speed = round(RACE * pow(INNER / orbit, 1.2) * (0.8 + 0.4 * chance(lane + 3.0)));
    let repeats = max(1.0, round(orbit / 9.0));
    let ahead = fract((turn + frame.view.z * speed) * repeats + chance(lane + 11.0));
    let behind = (1.0 - ahead) * TAU * orbit / repeats;
    let tail = exp(-behind / (1.1 + 0.16 * orbit)) * smoothstep(0.0, 0.1 + 0.012 * orbit, behind);
    let thin = 0.011 + 0.0009 * orbit;
    let wide = max(thin, foot * 0.75);
    let across = (fract(x) - 0.5) / PULSES / wide;
    return tail * exp(-across * across) * thin / wide * (0.4 + 0.9 * bright) * seen;
}

// Violet through periwinkle to a white core.
fn heat(v: f32) -> vec3f {
    return vec3f(0.22 * v + 0.55 * v * v, 0.26 * v + 0.85 * v * v, 1.25 * v + 0.55 * v * v);
}

// The light of the disk at `gas`, which is to the right of the hole and toward the camera, seen
// from this far away.
fn disk(r: f32, gas: vec2f, apart: f32, foot: f32) -> vec3f {
    if r < 2.6 || r > OUTER {
        return vec3f(0.0);
    }
    // Seen edge-on, a sliver of gas behind the hole is bent over the whole arch and would light
    // up all at once. Spread the gas there evenly, so that it streams along the arch.
    let turn = atan2(gas.x, max(gas.y, gas.y * frame.camera.z)) / TAU;
    // What passes close to the camera is out of focus.
    let blur = foot + 0.012 * fade(3.0, 14.0, apart);
    let broad = 0.7 * thread(r, turn, LANES.x, 0.0, blur) + thread(r, turn, LANES.y, 60.0, blur);
    let fine = 1.25 * thread(r, turn, LANES.z, 130.0, blur)
        + 1.15 * thread(r, turn, LANES.w, 200.0, blur);
    let line = min(exp(3.5 * (broad + fine) - 0.45), 5.0);
    let near = INNER / r;
    let inner = smoothstep(INNER - 0.35, INNER + 0.5, r);

    let past = max(0.0, r - 6.7) / 0.95;
    let core = exp(-past * past) * inner;
    var light = 1.7 * heat(1.2 * core * (0.65 + 0.5 * line));
    let body = inner * pow(near, 1.35) * fade(9.0, 18.0, r);
    light += heat(1.0 * body * mix(0.55, line, 0.75));
    // Further out only the hole lights the disk, most of all between it and the camera.
    let side = sin(turn * PI);
    let pool = 0.22 + 0.78 * exp(-22.0 * side * side);
    let plain = pool * pow(near, 0.9) * smoothstep(7.0, 13.0, r) * fade(30.0, 80.0, r)
        * smoothstep(0.0, 8.0, apart);
    light += plain * (vec3f(0.008, 0.016, 0.10) * exp(2.6 * broad)
        + vec3f(0.013, 0.047, 0.143) * line * line);
    light += vec3f(1.43, 3.25, 5.46) * inner * pow(near, 0.55) * fade(26.0, 60.0, r)
        * smoothstep(1.0, 9.0, apart) * pulses(r, turn, foot);
    // Gas that has left the disk and is falling in.
    light += vec3f(0.11, 0.055, 0.52) * smoothstep(3.0, 6.4, r) * (1.0 - inner);

    // A slow swell of light circles the disk.
    let crest = 0.5 + 0.5 * cos(TAU * ARMS * (turn + frame.view.z * SWEEP) + WIND * log(r / INNER));
    // Matter coming toward the camera is brighter. Real beaming would leave the far side black.
    let beam = pow(max(0.05, 1.0 + 0.8 * gas.x / sqrt(r)), 1.5);
    return light * beam * (0.72 + 0.62 * crest * crest);
}

// Light arriving at this point of the page, and how much of the page it covers.
fn scene(uv: vec2f) -> vec4f {
    let at = (uv * frame.page.xy - frame.page.zw) / frame.view.x;
    let px = fwidth(at.x);
    // Along the disk, and up from it.
    let roll = frame.camera.xy;
    let p = vec2f(at.x * roll.x - at.y * roll.y, -at.x * roll.y - at.y * roll.x);
    let off = max(length(p), 1e-5);
    let psi = atan(off);
    let way = p / off;

    // Where the ray meets the plane of the disk: once directly, and again after the hole has
    // bent it half a turn further around.
    let height = frame.camera.zw;
    let phi = atan2(height.x, -height.y * way.y);
    let gas = vec2f(sin(phi) * way.x, cos(phi) * height.y - sin(phi) * way.y * height.x);
    let r = vec2f(distance_along(psi, phi), distance_along(psi, phi + PI));
    // Where a lane turns back the radius holds still for a pixel, but the pixel has a size.
    let toward = vec2f(gas.y, -gas.y) * height.y;
    let apart = sqrt(max(vec2f(0.0), CAMERA * CAMERA + r * r - 2.0 * CAMERA * r * toward));
    let least = 0.9 * px * apart;
    let foot = clamp(fwidth(r), min(least, vec2f(0.1)), vec2f(3.0));
    let front = disk(r.x, gas, apart.x, foot.x);
    let hidden = clamp(0.8 * max(front.g, front.b), 0.0, 1.0);
    let around = smoothstep(RING, RING * 1.05, psi)
        * fade(-1.7 * height.x, -1.05 * height.x, way.y);
    var light = front;
    if around > 0.0 {
        light += 0.55 * (1.0 - hidden) * around * disk(r.y, -gas, apart.y, foot.y);
    }

    // The ring of light that circled the hole before escaping.
    let sharp = max(0.0011, 0.75 * px);
    let e = (psi - RING) / sharp;
    light += vec3f(0.5, 1.05, 1.9) * (1.5 * exp(-e * e) + 0.05 / (1.0 + 0.05 * e * e))
        * min(1.0, 0.0024 / sharp) * (1.0 - 0.8 * hidden);

    // The stem of the T, a jet that leaves from the near edge of the disk.
    let y = -p.y * CAMERA - INNER * height.x;
    if y > 0.0 && y < STEM {
        let k = y / STEM;
        let width = 0.62 * pow(1.0 - k, 0.8) + 1.2 * exp(-1.9 * y);
        let pixel = px * CAMERA;
        let c = p.x * CAMERA / max(width, pixel);
        let along = 0.5 * k - frame.view.z * vec2f(24.0, 36.0);
        let row = (c * vec2f(9.0, 27.0) + vec2f(128.5, 40.5)) / TABLE;
        let fibers = vec2f(textureSampleLevel(lanes, wrapped, vec2f(along.x, row.x), 0.0).x,
            textureSampleLevel(lanes, wrapped, vec2f(along.y, row.y), 0.0).x) - 0.5;
        let strands = 3.2 * fibers.x + 2.4 * fibers.y * smoothstep(20.0, 60.0, width / pixel);
        let jet = (0.95 * exp(-4.0 * c * c) + 0.95 * exp(-1.1 * c * c + strands))
            * pow(1.0 - k, 1.2) * smoothstep(0.0, 0.2, y);
        light = light * (1.0 - 0.5 * min(jet, 1.0)) + vec3f(0.14, 0.62, 1.35) * jet
            + vec3f(0.35, 0.45, 0.40) * jet * jet;
    }
    // Nothing shines through the hole, or through the dark between it and the disk.
    let hole = max(fade(RING - px, RING, psi), 0.94 * fade(RING * 1.02, RING * 1.3, psi));
    return vec4f(light, hole);
}

// The glow starts from a small copy of the scene, which is halved until only its light is left
// and then added back up.
@fragment
fn gather(q: Pixel) -> @location(0) vec4f {
    return vec4f(scene(q.uv).rgb, 1.0);
}

fn sampled(uv: vec2f) -> vec3f {
    return textureSampleLevel(glow, clamped, uv, 0.0).rgb;
}

@fragment
fn shrink(q: Pixel) -> @location(0) vec4f {
    let d = 1.0 / vec2f(textureDimensions(glow));
    let corners = sampled(q.uv + d) + sampled(q.uv - d)
        + sampled(q.uv + vec2f(d.x, -d.y)) + sampled(q.uv + vec2f(-d.x, d.y));
    return vec4f((4.0 * sampled(q.uv) + corners) / 8.0, 1.0);
}

fn spread(uv: vec2f) -> vec3f {
    let d = 0.5 / vec2f(textureDimensions(glow));
    let corners = sampled(uv + d) + sampled(uv - d)
        + sampled(uv + vec2f(d.x, -d.y)) + sampled(uv + vec2f(-d.x, d.y));
    let sides = sampled(uv + vec2f(2.0 * d.x, 0.0)) + sampled(uv - vec2f(2.0 * d.x, 0.0))
        + sampled(uv + vec2f(0.0, 2.0 * d.y)) + sampled(uv - vec2f(0.0, 2.0 * d.y));
    return (2.0 * corners + sides) / 12.0;
}

@fragment
fn grow(q: Pixel) -> @location(0) vec4f {
    return vec4f(0.85 * spread(q.uv), 0.0);
}

@fragment
fn show(q: Pixel) -> @location(0) vec4f {
    let lit = scene(q.uv);
    let halo = spread(q.uv) * vec3f(0.075, 0.070, 0.115);
    let calm = 1.0 - 0.6 * smoothstep(-0.02, 0.06, q.uv.y - frame.view.w / frame.page.y);
    let light = 1.0 - exp(-1.15 * frame.view.y * calm * (lit.rgb + halo));
    let cover = max(lit.a * smoothstep(0.0, 0.3, frame.view.y), max(light.r, max(light.g, light.b)));
    let grain = fract(52.9829189 * fract(dot(q.position.xy, vec2f(0.06711056, 0.00583715)))) - 0.5;
    return vec4f(light + frame.paper.rgb * (1.0 - cover) + grain / 255.0, 1.0);
}
