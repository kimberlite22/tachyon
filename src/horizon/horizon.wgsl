@group(0) @binding(0) var sky: texture_2d<f32>;
@group(0) @binding(1) var mark: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

struct Quad {
    @builtin(position) position: vec4f,
    @location(0) local: vec2f,
    @location(1) @interpolate(flat) data: vec4f,
}

@vertex
fn vertex(@builtin(vertex_index) vertex_id: u32, @location(0) data: vec4f) -> Quad {
    let corner = vec2f(f32(vertex_id & 1u), f32(vertex_id >> 1u)) * 2.0 - 1.0;
    var pos = corner;
    if data.z > 0.0 {
        pos = (data.xy + corner * data.z) / vec2f(256.0, 128.0);
    }
    return Quad(vec4f(pos.x, -pos.y, 0.0, 1.0), corner, data);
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
    if q.data.z > 0.0 {
        let f = max(0.0, 1.0 - dot(q.local, q.local));
        let v = abs(q.data.w) * f * f;
        // A zero source alpha adds light. On pale themes blend toward indigo instead.
        if q.data.w < 0.0 {
            return vec4f(73.0 / 255.0, 121.0 / 255.0, 1.0, 1.0) * (v / (1.0 + v));
        }
        return vec4f(92.0 / 255.0, 184.0 / 255.0, 1.0, 0.0) * v;
    }

    let ms = q.data.x;
    let size = q.data.y;
    let uv = q.local * 0.5 + 0.5;
    let background = sample_art(sky, uv, size);
    if abs(q.local.x) > 0.5 {
        return vec4f(background.rgb, 1.0);
    }
    let logo = sample_art(mark, vec2f(q.local.x + 0.5, uv.y), size);
    let color = logo.rgb + background.rgb * (1.0 - logo.a);
    let fade = clamp((ms - background.a * 1275.0) / 128.0, 0.0, 1.0);
    if fade >= 1.0 {
        return vec4f(color, 1.0);
    }
    let d = q.local * vec2f(256.0, 128.0) + vec2f(0.0, 5.0);
    let shadow = clamp((ms - 90.0) / 230.0, 0.0, 1.0);
    let radius = 48.0 * (1.0 - pow(1.0 - shadow, 3.0));
    let core = shadow * clamp((radius * radius - dot(d, d)) / 215.0, 0.0, 1.0);
    let bg = mix(background.rgb, vec3f(2.0, 4.0, 12.0) / 255.0, core);
    return vec4f(mix(bg, color, fade), 1.0);
}
