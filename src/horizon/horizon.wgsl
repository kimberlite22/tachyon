@group(0) @binding(0) var sky: texture_2d<f32>;
@group(0) @binding(1) var mark: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

struct Frame {
    // Page width, height, mark diameter and mark center Y in physical pixels.
    view: vec4f,
    // Milliseconds, light palette, compact layout and normalized 24 s orbit.
    clock: vec4f,
    page: vec4f,
}
@group(0) @binding(3) var<uniform> frame: Frame;
@group(0) @binding(4) var noise_map: texture_2d<f32>;
@group(0) @binding(5) var repeat_sampler: sampler;

const TAU = 6.28318530718;

struct Quad {
    @builtin(position) position: vec4f,
    @location(0) local: vec2f,
    @location(1) @interpolate(flat) data: vec4f,
}

fn center() -> vec2f {
    return vec2f(frame.view.x * 0.5, frame.view.w);
}

fn screen(p: vec2f) -> vec4f {
    return vec4f((p / frame.view.xy - 0.5) * vec2f(2.0, -2.0), 0.0, 1.0);
}

// A perspective star field. The far layer drifts slowly while nearby stars
// stretch into radial trails as the disk ignites. Recycle only at zero opacity.
fn star(corner: vec2f, seed: vec4f) -> Quad {
    let ms = frame.clock.x;
    let phase = frame.clock.w;
    let z = fract(-seed.z + phase);
    let alpha = smoothstep(0.0, 0.14, z) * (1.0 - smoothstep(0.88, 1.0, z));
    let depth = 1.0 / (1.5 - z * 0.96);
    let fall = smoothstep(0.0, 585.0, ms);
    let burst = smoothstep(585.0, 1220.0, ms);
    let rush = fall - burst;
    let angle = (phase + seed.y) * TAU;
    let tilt = 0.035 * sin(angle) + 0.15 * rush;
    let base = (seed.xy - 0.5) * frame.view.xy * 1.33 + vec2f(0.0, 0.5 * frame.view.y - frame.view.w);
    let offset = (base + tilt * vec2f(-base.y, base.x)) * depth * (1.0 - rush * 0.41);
    let axis = offset / max(0.1, length(offset));
    let sideways = vec2f(-axis.y, axis.x);
    let radius = length(offset) / max(1.0, frame.view.z);
    let visibility = smoothstep(0.21, 0.49, radius);
    let near = seed.w * seed.w;
    let glint = smoothstep(0.978, 1.0, seed.w);
    let flicker = 0.72 + 0.28 * sin(5.0 * angle + 31.0 * seed.x);
    let energy = alpha * visibility * (0.25 + 0.86 * near + glint) * flicker;
    let scale = clamp(frame.view.y / 900.0, 0.85, 2.0);
    let width = scale * (0.95 + 0.65 * near + 0.55 * z);
    let streak = rush * rush * (4.0 + 62.0 * near) * scale;
    let extent = width * (1.0 + 6.0 * glint);
    let xy = corner * vec2f(extent + streak, extent);
    let at = center() + offset + axis * xy.x + sideways * xy.y;
    return Quad(screen(at), xy / width, vec4f(streak / width, glint, -1.0, energy));
}

@vertex
fn vertex(@builtin(vertex_index) vertex_id: u32, @location(0) data: vec4f) -> Quad {
    let corner = vec2f(f32(vertex_id & 1u), f32(vertex_id >> 1u)) * 2.0 - 1.0;
    if data.z < 0.0 {
        return star(corner, data);
    }
    if data.z > 0.0 {
        let p = center() + (data.xy + corner * data.z) * (frame.view.z / 256.0);
        return Quad(screen(p), corner, data);
    }
    return Quad(vec4f(corner.x, -corner.y, 0.0, 1.0), corner, data);
}

// Smoothly interpolate a tile of random values. Each channel is independent.
fn noise(p: vec2f) -> vec4f {
    let cell = floor(p);
    let t = fract(p);
    let uv = (cell + t * t * (3.0 - 2.0 * t) + 0.5) / 256.0;
    return textureSampleLevel(noise_map, repeat_sampler, uv, 0.0) - 0.5;
}

// Half-width of a glowing filament is one unit.
fn glow(x: f32) -> f32 {
    return 1.0 / (1.0 + x * x);
}

fn space(p: vec2f) -> vec3f {
    let ms = frame.clock.x;
    let phase = frame.clock.w * TAU;
    let drift = vec2f(cos(phase), sin(phase));
    let r = length(p);
    // Launch a refracting wave from the mark at the crossbar strike.
    let sweep = clamp((ms - 590.0) / 1050.0, 0.0, 1.0);
    let front = r - sweep * (1.7 - 0.48 * sweep);
    let strength = smoothstep(0.0, 0.12, sweep) * (1.0 - smoothstep(0.38, 1.0, sweep));
    let wave = glow(front * 28.0) * strength;
    let bend = 0.042 * glow(3.0 * r) + 0.055 * wave;
    let q = vec2f(dot(p, vec2f(0.95233, -0.30506)), dot(p, vec2f(0.30506, 0.95233)));
    let disk = q + vec2f(-q.y, q.x) * bend;

    // Shear the dust along the disk. Warp each layer with the larger clouds
    // above it, so wisps curl and unfold as the two currents move past.
    let broad = noise(disk * 3.1 + drift * 0.48);
    let flow = disk * vec2f(4.5, 8.0) + broad.xy * 0.96 + drift * 0.55;
    let a = noise(flow);
    let b = noise(flow * 2.13 + a.yz * 1.28 - drift * 0.76);
    let c = noise(flow * 4.67 + b.zw * 1.38 + a.yz * 1.65 + drift.yx);
    let fine = noise(flow * 9.5 + c.xy + b.yz * 2.3 - drift);
    let grit = noise(flow * 23.0 + c.xy * 2.0 + drift);
    let dust = noise(flow * 55.0 + b.xy * 3.0 - drift.yx);
    let field = a * 0.43 + b * 0.28 + c * 0.17 + fine * 0.11 + grit * 0.065 + dust * 0.034;

    let x = disk.x;
    let y = disk.y + 0.085 * sin(4.6 * x + 0.56 * drift.y) + 0.10 * broad.z;
    let band = glow(y * 6.5);
    let ridge = y + 0.17 * field.y;
    let clouds = smoothstep(-0.15, 0.38, field.x + 0.13 * broad.w);
    let veil = glow(ridge * 13.0) * (0.36 + clouds);
    let lace = glow((ridge + 0.026 + 0.065 * field.z) * 55.0);
    let shadow = 1.0 - 0.8 * glow((ridge - 0.018) * 43.0);
    let violet = vec3f(0.31, 0.115, 0.70);
    let blue = vec3f(0.045, 0.32, 0.86);
    let tint = mix(violet, blue, smoothstep(-0.38, 0.36, broad.y + 0.38 * sin(x * 5.0 - phase)));
    var light = vec3f(0.006, 0.012, 0.043) + tint * (0.034 + 0.16 * clouds);
    light += tint * (band * (0.14 + 0.74 * clouds) + veil * 0.45) * shadow;
    light += vec3f(0.28, 0.66, 1.0) * lace * clouds * (0.40 + field.w);
    // Fine streams graze both sides of the disk, carrying a traveling flare.
    let stream = disk.y - 0.014 + x * (0.07 * sin(6.0 * x + phase) + 0.07 * field.z);
    let knot = 0.5 + 0.5 * cos(15.0 * x - phase * 4.0 + 0.54 * field.y);
    light += vec3f(0.12, 0.52, 1.0) * (0.12 + 0.4 * knot) *
             (glow(stream * 90.0) + 0.4 * glow((stream + 0.018) * 160.0));
    // Keep the event horizon black and protect labels below it.
    let distance = r * frame.view.y / max(1.0, frame.view.z);
    let clear = smoothstep(0.17, 0.58, distance);
    let below = smoothstep(0.13, 0.38, p.y) * glow(p.x * 3.5);
    let strength_below = mix(0.84, 0.97, frame.clock.z);
    light *= (0.25 + 0.75 * smoothstep(0.0, 980.0, ms)) * clear * (1.0 - strength_below * below);
    light += (vec3f(0.22, 0.60, 1.0) * wave + vec3f(0.50, 0.29, 0.96) *
              glow((front + 0.033) * 165.0) * strength) * (0.44 + clouds) * clear;
    return light;
}

fn starlight(q: Quad) -> vec4f {
    let p = abs(q.local);
    let streak = q.data.x;
    let d = vec2f(max(0.0, p.x - streak), p.y);
    let point = max(0.0, 1.0 - dot(d, d));
    let tail = 1.0 - 0.82 * smoothstep(0.0, 1.0 + streak, p.x);
    let rays = glow(5.0 * min(d.x, d.y)) * glow(0.46 * max(d.x, d.y));
    let halo = glow(1.15 * length(d));
    let sparkle = (point * point + q.data.y * (0.32 * rays + 0.21 * halo)) * tail * q.data.w;
    if frame.clock.y > 0.5 {
        return vec4f(0.18, 0.24, 0.75, 1.0) * min(0.67, sparkle);
    }
    return vec4f(0.64, 0.83, 1.0, 0.0) * sparkle;
}

// Four bilinear taps cover the pixel footprint on small windows. Start
// from a prefiltered mip for the compact mark to keep thin rings continuous.
fn sample_art(tex: texture_2d<f32>, uv: vec2f, size: f32) -> vec4f {
    let ratio = f32(textureDimensions(tex).y) / size;
    if ratio <= 1.25 {
        return textureSampleLevel(tex, linear_sampler, uv, 0.0);
    }
    let lod = max(log2(ratio) - 1.0, 0.0);
    let step = 0.25 * ratio / vec2f(textureDimensions(tex));
    return 0.25 * (
        textureSampleLevel(tex, linear_sampler, uv + step, lod) +
        textureSampleLevel(tex, linear_sampler, uv - step, lod) +
        textureSampleLevel(tex, linear_sampler, uv + vec2f(step.x, -step.y), lod) +
        textureSampleLevel(tex, linear_sampler, uv + vec2f(-step.x, step.y), lod)
    );
}

@fragment
fn fragment(q: Quad) -> @location(0) vec4f {
    if q.data.z < 0.0 {
        return starlight(q);
    }
    if q.data.z > 0.0 {
        let f = max(0.0, 1.0 - dot(q.local, q.local));
        let v = abs(q.data.w) * f * f;
        // A zero source alpha adds light. On pale themes blend toward indigo instead.
        if q.data.w < 0.0 {
            return vec4f(73.0 / 255.0, 121.0 / 255.0, 1.0, 1.0) * (v / (1.0 + v));
        }
        return vec4f(92.0 / 255.0, 184.0 / 255.0, 1.0, 0.0) * v;
    }

    let ms = frame.clock.x;
    let size = frame.view.z;
    let offset = q.position.xy - center();
    let gas = space(offset / frame.view.y);
    let light = select(gas, -gas.bgr * 0.32, frame.clock.y > 0.5);
    let local = offset / max(1.0, size) * vec2f(1.0, 2.0);
    if size == 0.0 || any(abs(local) >= vec2f(1.0)) {
        return vec4f(frame.page.rgb + light, 1.0);
    }
    let uv = local * 0.5 + 0.5;
    let background = sample_art(sky, uv, size);
    let base = background.rgb + light;
    if abs(local.x) > 0.5 {
        return vec4f(base, 1.0);
    }
    let logo = sample_art(mark, vec2f(local.x + 0.5, uv.y), size);
    let color = logo.rgb + base * (1.0 - logo.a);
    let fade = clamp((ms - background.a * 1275.0) / 128.0, 0.0, 1.0);
    if fade >= 1.0 {
        return vec4f(color, 1.0);
    }
    let d = local * vec2f(256.0, 128.0) + vec2f(0.0, 5.0);
    let shadow = clamp((ms - 90.0) / 230.0, 0.0, 1.0);
    let radius = 48.0 * (1.0 - pow(1.0 - shadow, 3.0));
    let core = shadow * clamp((radius * radius - dot(d, d)) / 215.0, 0.0, 1.0);
    let bg = mix(base, vec3f(2.0, 4.0, 12.0) / 255.0, core);
    return vec4f(mix(bg, color, fade), 1.0);
}
