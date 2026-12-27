// The dimensions the renderers share are declared in front of this file by gpu.rs.
// Lengths are in radii of the eye, and angles in radians.

struct Frame {
    // Page width and height and how far down the eye is, in physical pixels, then 1 on a light page.
    page: vec4f,
    // Physical pixels per radius of the eye, how far the scene has lit up, how far it is through
    // its repeat, and where the page needs it calmer.
    view: vec4f,
    // Sine and cosine of the camera's pitch, then of its yaw.
    camera: vec4f,
    // How far the vortex has spun, then the surge: how far out it is, how strong it is and how
    // much the rims flare.
    flow: vec4f,
}
@group(0) @binding(0) var<uniform> frame: Frame;
// The brushed surface of the blades: its height across a blade, and its slope.
@group(0) @binding(1) var brush: texture_2d_array<f32>;
@group(0) @binding(2) var wrapped: sampler;
@group(0) @binding(3) var glow: texture_2d<f32>;
@group(0) @binding(4) var clamped: sampler;

const TAU = 6.28318530718;
const PI = 3.14159265359;

// See `Ribbon` in scene.rs.
struct Ribbon {
    @location(0) course: vec4f,
    @location(1) shape: vec4f,
    @location(2) ride: vec4f,
    @location(3) look: vec4f,
}

struct Strip {
    @builtin(position) position: vec4f,
    // Physical pixels from the middle of the strip, half its width, and how soft its edge is.
    @location(0) across: vec3f,
    // Tone, light, how much it covers, and how far along its glints are.
    @location(1) look: vec4f,
    // The two lights and their reflections, against the surface and against its width.
    @location(2) facing: vec4f,
    @location(3) turning: vec4f,
    // The camera against both, then how much of the ring's light arrives here.
    @location(4) view: vec4f,
    @location(5) @interpolate(flat) kind: f32,
    @location(6) @interpolate(flat) row: f32,
}

// The light that shows as this color once it is exposed.
fn ink(r: f32, g: f32, b: f32) -> vec3f {
    return -log(vec3f(1.0 - r, 1.0 - g, 1.0 - b));
}

// Deep blue, royal blue, azure, ice and white, as in the icon.
fn ramp(tone: f32) -> vec3f {
    let k = 4.0 * tone;
    var c = mix(ink(0.03, 0.04, 0.30), ink(0.12, 0.18, 0.86), saturate(k));
    c = mix(c, ink(0.24, 0.50, 0.98), saturate(k - 1.0));
    c = mix(c, ink(0.60, 0.90, 0.988), saturate(k - 2.0));
    return mix(c, ink(0.985, 0.988, 0.988), saturate(k - 3.0));
}

// The funnel everything slides down: shallow far out, plunging at the eye.
fn sink(r: f32) -> f32 {
    return 0.42 * (r - 1.2) - 0.62 * exp(-2.4 * (r - 1.0));
}

fn slope(r: f32) -> f32 {
    return 0.42 + 1.49 * exp(-2.4 * (r - 1.0));
}

fn head(ribbon: Ribbon) -> f32 {
    let life = fract(frame.view.z * ribbon.course.z + ribbon.course.y);
    return 8.2 * pow(life, 1.35) - 0.2;
}

// Half the width of a blade where it is widest.
fn girth(ribbon: Ribbon, r: f32) -> f32 {
    return min(ribbon.shape.w * (0.24 + 0.42 * (r - 1.2)), 0.9);
}

// The spiral a ribbon follows on its way in, and how far around it is.
fn way(ribbon: Ribbon, t: f32) -> vec4f {
    let kind = ribbon.look.x;
    if kind >= HOOP {
        let a = TAU * t;
        return vec4f(ribbon.course.x * cos(a), ribbon.course.x * sin(a), ribbon.course.y, a);
    }
    if kind == WELL {
        // The walls of the eye fall away from the camera.
        let deep = 1.0 - (ribbon.course.x + fract(frame.view.z * FALLS)) / WELLS;
        let a = TAU * t;
        let r = 0.97 - 0.10 * deep;
        return vec4f(r * cos(a), r * sin(a), -0.15 - 7.5 * deep * deep, a);
    }
    let q = head(ribbon) - ribbon.course.w * (1.0 - t);
    var r = 1.2 + ribbon.shape.x * exp(-ribbon.shape.y * q);
    let inside = clamp(t, 0.0, 1.0);
    if kind == BLADE {
        r += girth(ribbon, r) * 3.2 * inside * (1.0 - inside);
    }
    r += ribbon.shape.z;
    let a = ribbon.course.x + frame.flow.x + q;
    let lift = select(ribbon.ride.x * (r - 1.1),
        ribbon.ride.x * smoothstep(1.15, 2.2, r) * min(r - 1.0, 1.6), kind == BLADE);
    let wave = 0.05 * sin(3.0 * q + ribbon.ride.y) * (r - 1.1);
    return vec4f(r * cos(a), r * sin(a), sink(r) + lift + wave, q);
}

// As the camera sees it, looking down the third axis.
fn turned(p: vec3f) -> vec3f {
    let x = p.x * frame.camera.w + p.z * frame.camera.z;
    let z = p.z * frame.camera.w - p.x * frame.camera.z;
    return vec3f(x, p.y * frame.camera.y - z * frame.camera.x,
        p.y * frame.camera.x + z * frame.camera.y);
}

// On the page, in physical pixels, and how far from the camera.
fn seen(p: vec3f) -> vec3f {
    let q = turned(p);
    let far = max(CAMERA - q.z, 0.25);
    return vec3f(vec2f(0.5 * frame.page.x, frame.page.z) + vec2f(q.x, -q.y) * CAMERA / far * frame.view.x, far);
}

@vertex
fn ribbon(@builtin(vertex_index) id: u32, ribbon: Ribbon) -> Strip {
    let kind = ribbon.look.x;
    let day = frame.page.w > 0.5;
    let segments = select(select(48.0, 64.0, kind == BLADE), 128.0, kind >= WELL);
    let side = f32(id & 1u) * 2.0 - 1.0;
    let t = f32(id >> 1u) / segments;
    let here = way(ribbon, t);
    let before = way(ribbon, t - 0.5 / segments).xyz;
    let after = way(ribbon, t + 0.5 / segments).xyz;
    let at = here.xyz;
    let q = here.w;
    let r = max(length(at.xy), 1e-4);

    var half = ribbon.shape.w;
    var roll = ribbon.ride.x;
    var tone = ribbon.ride.w;
    var light = ribbon.look.y;
    var cover = 1.0;
    var drift = 0.0;
    if kind == WELL {
        let deep = 1.0 - (ribbon.course.x + fract(frame.view.z * FALLS)) / WELLS;
        half = 0.010 + 0.02 * deep;
        light = 0.16 * pow(1.0 - deep, 1.4) * smoothstep(0.0, 0.12, 1.0 - deep)
            * smoothstep(0.0, 0.10, deep);
    } else if kind >= HOOP {
        light += frame.flow.w * step(0.1, light);
    } else {
        let life = fract(frame.view.z * ribbon.course.z + ribbon.course.y);
        let born = smoothstep(0.0, 0.16, life) * (1.0 - smoothstep(0.90, 1.0, life));
        let near = pow(1.0 - smoothstep(1.3, ribbon.look.w, r), 1.7);
        let e = log(r / frame.flow.y) / 0.22;
        let surge = frame.flow.z * exp(-e * e) * smoothstep(1.0, 1.25, r)
            * (1.0 - smoothstep(1.5, 3.0, r));
        let inside = clamp(t, 0.0, 1.0);
        if kind == BLADE {
            let crest = ribbon.look.y;
            let open = 1.2 + ribbon.shape.x * exp(-ribbon.shape.y * q);
            half = girth(ribbon, open) * 3.4 * pow(inside, 1.15) * pow(1.0 - inside, 0.95)
                * mix(1.0, 0.5, crest);
            roll = 0.48 * sin(1.3 * q + ribbon.ride.z) * smoothstep(1.2, 2.2, r) + 0.10;
            // Twice around the eye the arms turn to the light, as in the icon.
            let sheen = 0.13 * cos(2.0 * (atan2(at.y, at.x) - frame.flow.x - 2.15));
            tone = mix(tone + 0.10 * frame.page.w + sheen + 0.13 * surge, mix(0.30, 0.70, smoothstep(0.05, 0.6, near)),
                crest);
            // Far out it goes dark, or fades into a light page.
            light = mix(select(0.03, 0.75, day), 1.0, near) + 0.12 * surge;
            cover = born * smoothstep(0.0, select(0.12, 0.60, day), near + 0.12 * surge);
            drift = 0.07 * q - frame.view.z * GLINTS + ribbon.ride.y;
        } else {
            half = ribbon.shape.w * (0.5 + 0.35 * r) * pow(max(sin(PI * inside), 0.0), 0.6);
            tone = 0.4 + 0.4 * near;
            light *= born * (0.09 + 0.91 * near + 0.6 * surge);
        }
    }

    // The ribbon lies in the funnel and rolls around its own length.
    let along = normalize(after - before + vec3f(1e-7, 0.0, 0.0));
    let up = normalize(vec3f(-at.xy / r * select(slope(r), 0.0, kind == PUPIL), 1.0));
    let flat_width = normalize(cross(up, along));
    let width = flat_width * cos(roll) + cross(along, flat_width) * sin(roll);
    let normal = turned(cross(along, width));
    let breadth = turned(width);

    // On the page it follows its own middle, and is as wide as it looks from here.
    let middle = seen(at);
    let some = max(half, 0.002);
    let left = seen(at + width * some).xy;
    let right = seen(at - width * some).xy;
    let run = normalize(seen(after).xy - seen(before).xy + vec2f(1e-5, 0.0));
    let square = vec2f(-run.y, run.x);
    let wide = dot(left - right, square);
    let looks = 0.5 * abs(wide) * half / some;
    let pixels = max(looks, 0.45);
    let blur = 1.0 + 0.05 * frame.page.y * abs(1.0 / middle.z - 1.0 / CAMERA);
    let gone = cover == 0.0 || light < 0.002 && kind < HOOP;
    let reach = select(pixels + blur + select(0.0, SHADE * pixels, kind == BLADE), 0.0, gone);
    var place = 0.5 * (left + right) + square * side * reach * select(-1.0, 1.0, wide >= 0.0);
    if kind == PUPIL {
        // Its strips meet in the middle without overlapping. The rims cover its edge.
        place = seen(at + width * half * side).xy;
    }

    var strip: Strip;
    strip.position = vec4f(place.x / frame.page.x * 2.0 - 1.0, 1.0 - place.y / frame.page.y * 2.0,
        0.0, 1.0);
    strip.across = vec3f(side * reach, pixels, blur);
    strip.look = vec4f(tone, light, cover * min(looks / pixels, 1.0), drift);

    // The ring lights everything around it, and a colder light falls from the upper left.
    let place3 = turned(at);
    let to_eye = turned(vec3f(0.0, 0.0, 0.35)) - place3;
    let distance2 = dot(to_eye, to_eye);
    let ring = to_eye / sqrt(distance2);
    let sky = normalize(vec3f(-0.55, 0.62, 0.56));
    let camera = normalize(vec3f(0.0, 0.0, CAMERA) - place3);
    let ring_half = normalize(ring + camera);
    let sky_half = normalize(sky + camera);
    strip.facing = vec4f(dot(normal, ring), dot(normal, sky), dot(normal, ring_half),
        dot(normal, sky_half));
    strip.turning = vec4f(dot(breadth, ring), dot(breadth, sky), dot(breadth, ring_half),
        dot(breadth, sky_half));
    strip.view = vec4f(dot(normal, camera), dot(breadth, camera), 1.0 / (1.55 + 0.30 * distance2),
        1.0 / (1.70 + 0.35 * distance2));
    strip.kind = kind;
    strip.row = ribbon.look.z;
    return strip;
}

// Light comes up from the dark, but a light page lets it through at once and covers it instead.
fn exposed(light: vec3f) -> vec3f {
    return 1.0 - exp(-max(frame.view.y, frame.page.w) * light);
}

fn arrived() -> f32 {
    return select(smoothstep(0.0, 0.05, frame.view.y), frame.view.y, frame.page.w > 0.5);
}

// Everything below the scene's own part of the page is calmer.
fn calm(y: f32) -> f32 {
    return 1.0 - 0.6 * smoothstep(-0.02, 0.06, (y - frame.view.w) / frame.page.y);
}

// Light that adds to what is under it.
@fragment
fn strand(strip: Strip) -> @location(0) vec4f {
    let edge = (strip.across.y - abs(strip.across.x)) / strip.across.z;
    let soft = min(1.0, strip.across.y / strip.across.z + 0.3);
    let light = ramp(strip.look.x) * strip.look.y * strip.look.z * soft * saturate(edge + 0.5);
    return vec4f(exposed(light * calm(strip.position.y)), 1.0);
}

// A solid blade that is lit, and shades what lies under it.
@fragment
fn blade(strip: Strip) -> @location(0) vec4f {
    let pixels = strip.across.y;
    let v = strip.across.x / pixels;
    let edge = (1.0 - abs(v)) * pixels;
    let cover = saturate(edge / strip.across.z + 0.5);
    let shown = arrived() * calm(strip.position.y);
    if strip.kind == PUPIL {
        // On a light page it darkens through blue.
        let blue = vec3f(0.0, 0.10, 0.60) * (1.0 - shown) * frame.page.w;
        return vec4f(vec3f(0.006, 0.008, 0.020) + blue, 1.0) * shown;
    }
    if strip.kind == WELL {
        return vec4f(exposed(ramp(0.3) * strip.look.y * cover) * shown, 0.0);
    }
    let x = clamp(v, -1.0, 1.0);
    let row = i32(strip.row) % BRUSHES;
    let stroke = textureSample(brush, wrapped, vec2f(0.5 * x + 0.31 * strip.row, 0.5), row).xy;
    let glint = textureSample(brush, wrapped, vec2f(strip.look.w, 0.5), (row + 7) % BRUSHES).x;
    // Curved across its width, and brushed along its length.
    let large = smoothstep(2.5, 10.0, pixels);
    let bend = 0.95 * x + 1.5 * (stroke.y - 0.5) * large;
    let square = inverseSqrt(1.0 + bend * bend);
    let facing = (strip.facing + bend * strip.turning) * square;
    let ring = max(0.7 * facing.x + 0.3, 0.0) * strip.view.z;
    let sky = max(facing.y, 0.0);
    let ring_shine = pow(max(facing.z, 0.0), 26.0) * strip.view.w;
    let sky_shine = pow(max(facing.w, 0.0), 36.0);
    let tone = strip.look.x;
    let light = strip.look.y;
    if strip.kind >= HOOP {
        let c = ramp(tone * (0.45 + 0.55 * sky + 0.25 * ring + 0.10 * stroke.x))
            * (0.42 + 0.60 * sky) * (0.8 + 0.4 * light)
            + ramp(0.9) * (0.9 * sky_shine + 0.25 * ring_shine) * step(0.1, tone);
        return vec4f(exposed(c), 1.0) * cover * shown;
    }
    let grazing = 1.0 - abs(strip.view.x + bend * strip.view.y) * square;
    var c = ramp(tone + 0.30 * ring + 0.18 * sky + 0.20 * (stroke.x - 0.5) * large)
        * (0.16 + 0.85 * sky + 0.55 * ring);
    c += ramp(0.8) * (0.70 * sky_shine + 0.55 * ring_shine) * (0.3 + 0.7 * stroke.x);
    c += ramp(0.5) * 0.22 * grazing * grazing * grazing;
    // Sparks of light run in along the brush strokes.
    c += ramp(0.74) * 1.2 * smoothstep(0.58, 0.98, glint) * smoothstep(0.62, 0.95, stroke.x) * large;
    c *= smoothstep(0.0, 2.0, 0.5 * edge + 0.2) * 0.6 * large + 1.0 - 0.6 * large;
    // Its edge has a thickness that catches the light.
    let rim = (1.0 - abs(v)) * pixels / 1.3;
    c += ramp(0.82) * 1.1 * exp(-rim * rim) * max(strip.turning.y * sign(v), 0.0) * large
        * (0.25 + 0.9 * sky);
    let body = cover * strip.look.z;
    let past = max(abs(v) - 1.0, 0.0) / SHADE;
    let shadow = mix(0.62, 0.34, frame.page.w) * (1.0 - smoothstep(0.0, 1.0, past)) * strip.look.z * large * (1.0 - cover);
    // Shadows on something this bright are blue, not gray.
    return vec4f(exposed(c * light) * body + vec3f(0.01, 0.03, 0.22) * shadow, body + shadow) * shown;
}

struct Pixel {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn everywhere(@builtin(vertex_index) id: u32) -> Pixel {
    let uv = vec2f(f32((id << 1u) & 2u), f32(id & 2u));
    return Pixel(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), uv);
}

fn sampled(uv: vec2f) -> vec3f {
    return textureSampleLevel(glow, clamped, uv, 0.0).rgb;
}

// The glow starts from a small copy of the page, which is halved until only its light is left
// and then added back up.
@fragment
fn gather(q: Pixel) -> @location(0) vec4f {
    let d = 1.0 / vec2f(textureDimensions(glow));
    let c = 0.25 * (sampled(q.uv + d) + sampled(q.uv - d) + sampled(q.uv + vec2f(d.x, -d.y))
        + sampled(q.uv + vec2f(-d.x, d.y)));
    return vec4f(-log(1.0 - 0.985 * c), 1.0);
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
    return vec4f(0.9 * spread(q.uv), 0.0);
}

@fragment
fn shine(q: Pixel) -> @location(0) vec4f {
    let d = 0.75 / vec2f(textureDimensions(glow));
    let light = 0.25 * (sampled(q.uv + d) + sampled(q.uv - d) + sampled(q.uv + vec2f(d.x, -d.y))
        + sampled(q.uv + vec2f(-d.x, d.y)));
    let halo = light * vec3f(0.028, 0.030, 0.042);
    let grain = fract(52.9829189 * fract(dot(q.position.xy, vec2f(0.06711056, 0.00583715))));
    return vec4f(1.0 - exp(-halo) + grain / 255.0, 1.0);
}
