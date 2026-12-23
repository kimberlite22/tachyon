//! Read-only Canvas images. Take the composited viewport as it is drawn, then
//! crop and scale on the request thread: nothing on screen moves, reflows or
//! scrolls, and no emulation is applied to the live page.
use super::{canvas, capture, json, Job, Op, Value};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::VecDeque;

const MAX_HEIGHT: f64 = 4096.0;

impl Job<'_> {
    pub(super) fn canvas_images(
        &mut self,
        args: &Value,
        state: &mut Value,
    ) -> Result<Vec<Value>, String> {
        let crop = args["crop"] == true;
        let preview = args.get("preview");
        if !crop && preview.is_none() {
            return Ok(Vec::new());
        }
        if crop {
            if !state["selection"]["region"].is_object() {
                return Err("Select an area on Canvas first".into());
            }
            if state["selection"]["revision"] != state["revision"] {
                return Err(
                    "Selection belongs to an earlier revision. Select the area again.".into(),
                );
            }
        }
        // A read can wait for a minute. Check the owner and the user's Stop again
        // right before each frame is taken.
        let start = self.send(Op::Begin("canvas-capture".into()))?;
        self.generation = start["generation"].as_u64();
        let images = self.canvas_shots(crop, preview, state);
        let end = self.send(Op::End);
        let images = images?;
        end?;
        Ok(images)
    }

    fn canvas_shots(
        &self,
        crop: bool,
        preview: Option<&Value>,
        state: &mut Value,
    ) -> Result<Vec<Value>, String> {
        let mut images = Vec::new();
        if crop {
            let (bytes, shot) = self.checked_shot(&json!({"selection":true}))?;
            let png = capture::crop(&bytes, &shot["view"], &shot["clip"])?;
            images.push(json!({"type":"image","mimeType":"image/png","data":STANDARD.encode(png)}));
        }
        if let Some(spec) = preview {
            let request = json!({"target":spec["target"],"width":spec["width"],
                "badge":spec["badge"],"safe":spec["safe_area"]});
            let (bytes, shot) = self.checked_shot(&request)?;
            let plan = Plan::new(spec, &shot["clip"])?;
            let png = render(&bytes, &shot["view"], &shot["clip"], &plan)?;
            let found = &shot["found"];
            let mut meta = json!({
                "target":spec["target"], "width":plan.width, "height":round(plan.height),
                "pixel_ratio":plan.ratio, "image":[plan.image().0, plan.image().1],
                "source":{"x":round(found["rect"][0].as_f64().unwrap_or_default()),
                    "y":round(found["rect"][1].as_f64().unwrap_or_default()),
                    "width":round(plan.source.0),"height":round(plan.source.1)},
                "scroll":found["scroll"], "page":found["page"],
            });
            for (key, value) in [
                ("badge", plan.badge.map(|b| json!(b.map(round)))),
                ("safe_area", plan.safe.map(|m| json!(m))),
                ("phone", plan.phone.then_some(json!(true))),
                ("covered", found.get("covered").cloned()),
                ("drawn_over", shot.get("drawn_over").cloned()),
            ] {
                if let Some(value) = value {
                    meta[key] = value;
                }
            }
            state["preview"] = meta.clone();
            images.push(json!({"type":"image","mimeType":"image/png",
                "data":STANDARD.encode(png),"_meta":meta}));
        }
        Ok(images)
    }

    /// Measure, take the frame through the ownership-checked operation and
    /// measure again. A moved target, a new revision or another page discards it.
    fn checked_shot(&self, spec: &Value) -> Result<(Vec<u8>, Value), String> {
        let measure = format!(
            "location.href === {} && window.__tachyonCanvasShot?.(JSON.parse({}))",
            json!(canvas::URL),
            json!(spec.to_string())
        );
        for _ in 0..3 {
            let before = self.eval(&measure)?;
            if !before.is_object() {
                return Err("Canvas unavailable. Open a new one with title and html.".into());
            }
            let frame = self.send(Op::CanvasShot)?;
            if self.eval(&measure)? != before {
                continue;
            }
            let data = frame["data"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("No frame was available")?;
            let bytes = STANDARD.decode(data).map_err(|e| e.to_string())?;
            return Ok((bytes, before));
        }
        Err("Canvas kept changing during capture. Retry when it is still.".into())
    }
}

fn round(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}

/// Sizes in preview CSS pixels. `image` is in output pixels.
#[derive(Debug)]
struct Plan {
    width: f64,
    height: f64,
    ratio: f64,
    source: (f64, f64),
    badge: Option<[f64; 4]>,
    safe: Option<[f64; 4]>,
    phone: bool,
}

impl Plan {
    fn new(spec: &Value, clip: &Value) -> Result<Self, String> {
        let number = |v: &Value| v.as_f64().ok_or("Missing preview geometry");
        let source = (number(&clip["width"])?, number(&clip["height"])?);
        let width = number(&spec["width"])?;
        if source.0 <= 0.0 || source.1 <= 0.0 {
            return Err("Preview target has no size".into());
        }
        let height = width * source.1 / source.0;
        let ratio = spec["pixel_ratio"].as_f64().unwrap_or(1.0);
        if (height * ratio).round() > MAX_HEIGHT {
            return Err("Preview would be over 4096 pixels tall. Use a smaller width.".into());
        }
        let badge = spec["badge"].as_object().map(|b| {
            let get = |k: &str, default: f64| b.get(k).and_then(Value::as_f64).unwrap_or(default);
            let (w, h) = (get("width", 0.0), get("height", 0.0));
            [
                width - get("right", 4.0) - w,
                height - get("bottom", 4.0) - h,
                w,
                h,
            ]
        });
        let safe = spec["safe_area"].as_array().map(|m| {
            let at = |i: usize| m.get(i).and_then(Value::as_f64).unwrap_or_default();
            [at(0), at(1), at(2), at(3)]
        });
        Ok(Self {
            width,
            height,
            ratio,
            source,
            badge,
            safe,
            phone: spec["phone"] == true,
        })
    }

    fn screen(&self) -> (usize, usize) {
        let px = |n: f64| ((n * self.ratio).round() as usize).max(1);
        (px(self.width), px(self.height))
    }

    fn bezel(&self) -> usize {
        if self.phone {
            (10.0 * self.ratio).round() as usize
        } else {
            0
        }
    }

    fn image(&self) -> (usize, usize) {
        let (w, h) = self.screen();
        (w + 2 * self.bezel(), h + 2 * self.bezel())
    }
}

fn span(
    view: &Value,
    clip: &Value,
    pos: &str,
    size: &str,
    pixels: u32,
) -> Result<(f64, f64), String> {
    let number = |n: &Value| n.as_f64().ok_or("Missing viewport geometry");
    let extent = number(&view[size])?;
    let scale = f64::from(pixels) / extent;
    let start = (number(&clip[pos])? - number(&view[pos])?) * scale;
    let end = start + number(&clip[size])? * scale;
    if extent <= 0.0 || start < -0.01 || end <= start || end > f64::from(pixels) + 0.01 {
        return Err("Preview target is outside the drawn Canvas".into());
    }
    Ok((start.max(0.0), end.min(f64::from(pixels))))
}

/// Area weights for each output sample over `start..end` source pixels. This
/// averages when shrinking and blends neighbours when enlarging.
fn weights(start: f64, end: f64, count: usize, pixels: u32) -> Vec<(usize, Vec<f32>)> {
    let step = (end - start) / count as f64;
    let pixels = pixels as usize;
    (0..count)
        .map(|i| {
            let a = start + i as f64 * step;
            let b = a + step;
            let first = (a.floor() as usize).min(pixels - 1);
            let last = (b.ceil() as usize).clamp(first + 1, pixels);
            let mut ws: Vec<f32> = (first..last)
                .map(|p| ((b.min(p as f64 + 1.0) - a.max(p as f64)).max(0.0) / step) as f32)
                .collect();
            let total: f32 = ws.iter().sum();
            if total > 0.0 {
                ws.iter_mut().for_each(|w| *w /= total);
            }
            (first, ws)
        })
        .collect()
}

/// Crop and scale streaming rows, keeping only a few output rows in flight.
fn render(bytes: &[u8], view: &Value, clip: &Value, plan: &Plan) -> Result<Vec<u8>, String> {
    let mut reader = png::Decoder::new(bytes)
        .read_info()
        .map_err(|e| e.to_string())?;
    let info = reader.info();
    let channels = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return Err("Unsupported viewport color format".into()),
    };
    if info.bit_depth != png::BitDepth::Eight
        || info.interlaced
        || u64::from(info.width) * u64::from(info.height) > 32_000_000
    {
        return Err("Unsupported viewport or over 32 megapixels".into());
    }
    let (x0, x1) = span(view, clip, "x", "width", info.width)?;
    let (y0, y1) = span(view, clip, "y", "height", info.height)?;
    let (w, h) = plan.screen();
    let columns = weights(x0, x1, w, info.width);
    let rows = weights(y0, y1, h, info.height);
    let mut screen = vec![0u8; w * h * 4];
    let mut line = vec![0f32; w * 3];
    let mut open: VecDeque<Vec<f32>> = VecDeque::new();
    let mut next = 0;
    let end = rows.last().map_or(0, |(first, ws)| first + ws.len());
    for r in 0..end {
        let row = reader
            .next_row()
            .map_err(|e| e.to_string())?
            .ok_or("Incomplete screenshot")?;
        if next >= h || r < rows[next].0 {
            continue;
        }
        let data = row.data();
        for (out, (first, ws)) in line.as_chunks_mut::<3>().0.iter_mut().zip(&columns) {
            out.fill(0.0);
            for (k, weight) in ws.iter().enumerate() {
                let at = (first + k) * channels;
                for c in 0..3 {
                    out[c] += f32::from(data[at + c]) * weight;
                }
            }
        }
        let mut k = 0;
        while next + k < h && rows[next + k].0 <= r {
            let (first, ws) = &rows[next + k];
            if open.len() <= k {
                open.push_back(vec![0f32; w * 3]);
            }
            if let Some(weight) = ws.get(r - first) {
                for (sum, value) in open[k].iter_mut().zip(&line) {
                    *sum += value * weight;
                }
            }
            k += 1;
        }
        while next < h && rows[next].0 + rows[next].1.len() <= r + 1 {
            let sums = open.pop_front().unwrap_or_else(|| vec![0f32; w * 3]);
            let out = &mut screen[next * w * 4..(next + 1) * w * 4];
            for (pixel, rgb) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(sums.as_chunks::<3>().0)
            {
                for c in 0..3 {
                    pixel[c] = rgb[c].round().clamp(0.0, 255.0) as u8;
                }
                pixel[3] = 255;
            }
            next += 1;
        }
    }
    if next < h {
        return Err("Incomplete screenshot".into());
    }
    draw_overlays(&mut screen, w, h, plan);
    let (iw, ih) = plan.image();
    let image = if plan.phone {
        frame_phone(&screen, w, h, plan)
    } else {
        screen
    };
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, iw as u32, ih as u32);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&image).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// Signed distance from a pixel centre to a rounded rectangle, negative inside.
fn distance(px: usize, py: usize, [x, y, w, h]: [f64; 4], radius: f64) -> f64 {
    let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);
    let qx = (px as f64 + 0.5 - (x + w / 2.0)).abs() - (w / 2.0 - r);
    let qy = (py as f64 + 0.5 - (y + h / 2.0)).abs() - (h / 2.0 - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn coverage(d: f64) -> f32 {
    (0.5 - d).clamp(0.0, 1.0) as f32
}

fn blend(pixel: &mut [u8], color: [u8; 3], alpha: f32) {
    for c in 0..3 {
        let mixed = f32::from(pixel[c]) * (1.0 - alpha) + f32::from(color[c]) * alpha;
        pixel[c] = mixed.round().clamp(0.0, 255.0) as u8;
    }
}

fn draw_overlays(screen: &mut [u8], w: usize, h: usize, plan: &Plan) {
    let scale = |r: [f64; 4]| r.map(|n| n * plan.ratio);
    if let Some([top, right, bottom, left]) = plan.safe {
        let inner = scale([
            left,
            top,
            plan.width - left - right,
            plan.height - top - bottom,
        ]);
        // Draw a boundary only on sides with a margin, not along the image edge.
        let [x, y, iw, ih] = inner;
        let t = plan.ratio.max(1.0);
        let lines: Vec<[f64; 4]> = [
            (top, [x, y - t / 2.0, iw, t]),
            (bottom, [x, y + ih - t / 2.0, iw, t]),
            (left, [x - t / 2.0, y, t, ih]),
            (right, [x + iw - t / 2.0, y, t, ih]),
        ]
        .into_iter()
        .filter(|(margin, _)| *margin > 0.0)
        .map(|(_, line)| line)
        .collect();
        for (i, pixel) in screen.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (px, py) = (i % w, i / w);
            let outside = 1.0 - coverage(distance(px, py, inner, 0.0));
            let edge = lines
                .iter()
                .map(|line| coverage(distance(px, py, *line, 0.0)))
                .fold(0.0, f32::max);
            blend(pixel, [255, 82, 82], 0.3 * outside);
            blend(pixel, [255, 82, 82], 0.9 * edge);
        }
    }
    if let Some(badge) = plan.badge {
        let rect = scale(badge);
        let radius = (badge[3] / 4.0).min(3.0) * plan.ratio;
        let x0 = (rect[0].floor().max(0.0) as usize).min(w);
        let y0 = (rect[1].floor().max(0.0) as usize).min(h);
        let x1 = ((rect[0] + rect[2]).ceil().max(0.0) as usize).min(w);
        let y1 = ((rect[1] + rect[3]).ceil().max(0.0) as usize).min(h);
        for y in y0..y1 {
            for x in x0..x1 {
                let alpha = 0.8 * coverage(distance(x, y, rect, radius));
                blend(&mut screen[(y * w + x) * 4..][..4], [0, 0, 0], alpha);
            }
        }
    }
}

/// A plain bezel with rounded screen corners. Outside the body is transparent.
fn frame_phone(screen: &[u8], w: usize, h: usize, plan: &Plan) -> Vec<u8> {
    let pad = plan.bezel();
    let (iw, ih) = plan.image();
    let outer = [0.0, 0.0, iw as f64, ih as f64];
    let inner = [pad as f64, pad as f64, w as f64, h as f64];
    let radius = 22.0 * plan.ratio;
    let mut image = vec![0u8; iw * ih * 4];
    for (i, pixel) in image.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % iw, i / iw);
        let body = coverage(distance(x, y, outer, radius + pad as f64));
        if body == 0.0 {
            continue;
        }
        *pixel = [22, 22, 26, (body * 255.0).round() as u8];
        let glass = coverage(distance(x, y, inner, radius));
        if glass > 0.0 && (pad..pad + w).contains(&x) && (pad..pad + h).contains(&y) {
            let at = ((y - pad) * w + x - pad) * 4;
            blend(pixel, [screen[at], screen[at + 1], screen[at + 2]], glass);
        }
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_rgb(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        let pixel = &pixel;
        let raw: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| pixel(x, y)))
            .collect();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&raw).unwrap();
        writer.finish().unwrap();
        bytes
    }

    fn decode(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut decoder = png::Decoder::new(bytes).read_info().unwrap();
        let mut data = vec![0; decoder.output_buffer_size()];
        let info = decoder.next_frame(&mut data).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        (info.width, info.height, data)
    }

    #[test]
    fn scales_only_the_target_from_a_high_density_viewport() {
        // A 2x screenshot of a 100 by 50 CSS viewport. The target's left half
        // is red and its right half blue. Everything else is green.
        let shot = png_rgb(200, 100, |x, y| {
            if !(40..120).contains(&x) || !(20..60).contains(&y) {
                [0, 255, 0]
            } else if x < 80 {
                [255, 0, 0]
            } else {
                [0, 0, 255]
            }
        });
        let view = json!({"x":0,"y":0,"width":100,"height":50});
        let clip = json!({"x":20,"y":10,"width":40,"height":20});
        let plan = Plan::new(&json!({"width":8}), &clip).unwrap();
        let (w, h, data) = decode(&render(&shot, &view, &clip, &plan).unwrap());
        assert_eq!((w, h), (8, 4));
        let at = |x: usize, y: usize| &data[(y * 8 + x) * 4..][..4];
        assert_eq!(at(0, 0), [255, 0, 0, 255]);
        assert_eq!(at(3, 3), [255, 0, 0, 255]);
        assert_eq!(at(4, 0), [0, 0, 255, 255]);
        assert_eq!(at(7, 3), [0, 0, 255, 255]);
        // Enlarging stays inside the target too.
        let plan = Plan::new(&json!({"width":80,"pixel_ratio":2}), &clip).unwrap();
        let (w, h, data) = decode(&render(&shot, &view, &clip, &plan).unwrap());
        assert_eq!((w, h), (160, 80));
        assert!(data
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[1] == 0 && p[3] == 255));
        let outside = json!({"x":80,"y":10,"width":40,"height":20});
        assert!(render(
            &shot,
            &view,
            &outside,
            &Plan::new(&json!({"width":8}), &outside).unwrap()
        )
        .is_err());
    }

    #[test]
    fn previews_are_checked_when_taken_and_a_moving_frame_is_discarded() {
        use crate::mcp::agent::{call, Command};
        use crate::mcp::{Call, Dispatcher};
        use std::sync::{Arc, Mutex};
        let data = STANDARD.encode(png_rgb(96, 48, |_, _| [200, 10, 10]));
        let stable = json!({"revision":3,"loads":1,"view":{"x":0,"y":0,"width":96,"height":48},
            "clip":{"x":0,"y":0,"width":96,"height":48},
            "found":{"rect":[0,0,96,48],"scroll":[0,40],"page":[96,400],
                "covered":{"badge":[{"id":"cover","text":"RAIN","chars":"IN"}]}}});
        for navigates in [false, true] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let seen = log.clone();
            let (frame, stable) = (data.clone(), stable.clone());
            let dispatch: Dispatcher = Arc::new(move |request| {
                let Call::Agent(Command { op, generation, .. }) = request else {
                    panic!()
                };
                let mut log = seen.lock().unwrap();
                match op {
                    Op::CanvasRead(_) => Ok(json!({"result":{"value":{"revision":3}}})),
                    Op::Begin(action) => {
                        assert_eq!(action, "canvas-capture");
                        Ok(json!({"generation":8}))
                    }
                    Op::End => Ok(json!({})),
                    Op::Cdp(method, args) => {
                        assert_eq!((method.as_str(), generation), ("Runtime.evaluate", Some(8)));
                        assert!(args["expression"]
                            .as_str()
                            .unwrap()
                            .contains("__tachyonCanvasShot"));
                        log.push("measure");
                        let shots = log.iter().filter(|s| **s == "shot").count();
                        // The first frame is taken while the target moves.
                        let value = match (shots, log.len()) {
                            (_, 3) => json!({"moved":true}),
                            (1.., _) if navigates => json!(false),
                            _ => stable.clone(),
                        };
                        Ok(json!({"result":{"value":value}}))
                    }
                    Op::CanvasShot => {
                        assert_eq!(generation, Some(8));
                        log.push("shot");
                        Ok(json!({"data":frame}))
                    }
                    _ => panic!("unexpected operation"),
                }
            });
            let args = json!({"session":"one","tab":7,"preview":{"width":48,"badge":{"width":10,"height":6}}});
            let reply = call("canvas", &args, &Value::Null, &dispatch);
            if navigates {
                let error = reply.unwrap_err();
                assert!(error.contains("unavailable") && !error.contains(&data));
                continue;
            }
            let reply = reply.unwrap();
            assert_eq!(
                *log.lock().unwrap(),
                ["measure", "shot", "measure", "measure", "shot", "measure"]
            );
            let state: Value =
                serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(state["preview"]["image"], json!([48, 24]));
            assert_eq!(state["preview"]["badge"], json!([34.0, 14.0, 10.0, 6.0]));
            assert_eq!(state["preview"]["covered"]["badge"][0]["chars"], "IN");
            assert_eq!(state["preview"]["scroll"], json!([0, 40]));
            let image = STANDARD
                .decode(reply["content"][1]["data"].as_str().unwrap())
                .unwrap();
            let (w, h, pixels) = decode(&image);
            assert_eq!((w, h), (48, 24));
            assert_eq!(&pixels[..4], [200, 10, 10, 255]);
        }
    }

    #[test]
    fn overlays_use_preview_pixels_and_phone_corners_are_transparent() {
        let shot = png_rgb(64, 36, |_, _| [255, 255, 255]);
        let view = json!({"x":0,"y":0,"width":64,"height":36});
        let clip = json!({"x":0,"y":0,"width":64,"height":36});
        let spec = json!({"width":64,"badge":{"width":20,"height":10},"safe_area":[4,0,0,0]});
        let plan = Plan::new(&spec, &clip).unwrap();
        assert_eq!(plan.badge, Some([40.0, 22.0, 20.0, 10.0]));
        let (w, _, data) = decode(&render(&shot, &view, &clip, &plan).unwrap());
        let at = |x: usize, y: usize| &data[(y * w as usize + x) * 4..][..4];
        assert!(at(50, 27)[0] < 80, "inside the badge");
        assert_eq!(at(20, 27), [255, 255, 255, 255]);
        assert_eq!(at(20, 1), [255, 203, 203, 255], "tinted margin");
        assert_eq!(at(0, 20), [255, 255, 255, 255], "no line without a margin");
        let phone = Plan::new(&json!({"width":64,"phone":true,"pixel_ratio":2}), &clip).unwrap();
        let (w, h, data) = decode(&render(&shot, &view, &clip, &phone).unwrap());
        assert_eq!((w, h), (168, 112));
        assert_eq!(data[3], 0, "outside the rounded body");
        let centre = &data[((56 * 168) + 84) * 4..][..4];
        assert_eq!(centre, [255, 255, 255, 255]);
        let tall = json!({"x":0,"y":0,"width":10,"height":1000});
        assert!(Plan::new(&json!({"width":100}), &tall).is_err());
    }
}
