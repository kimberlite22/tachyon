use super::{json, text, Duration, Instant, Job, Op, ResultValue, Value};
use base64::{engine::general_purpose::STANDARD, Engine};

fn needs_capture_prepare(args: &Value) -> bool {
    args.get("selector").is_some()
        || args.get("element").is_some()
        || args.get("region").is_some()
        || args["hide_popups"] == true
        || args.get("hide").is_some()
        || args["stable_ms"].as_u64().is_some_and(|n| n > 0)
}

/// Returns true when tab metadata suggests an error page so `checked_capture` runs
/// `capture_prepare` and attaches the `page` error note rather than taking the fast path.
/// `layers.js` decides. This must accept every title its pattern does, and may accept more.
fn page_might_be_error(status: &Value) -> bool {
    if status["http_status"]
        .as_i64()
        .is_some_and(|code| code >= 400)
    {
        return true;
    }
    if status["url"]
        .as_str()
        .is_some_and(|u| u.starts_with("chrome-error:"))
    {
        return true;
    }
    if status["error"].is_string() {
        return true;
    }
    status["title"].as_str().is_some_and(|raw| {
        let title = raw
            .split(|c: char| c.is_whitespace() || c == '\u{FEFF}')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        let code = title.strip_prefix("http ").unwrap_or(&title).as_bytes();
        matches!(code, [b'4' | b'5', b'0'..=b'9', b'0'..=b'9', ..])
            || [
                "error",
                "not found",
                "forbidden",
                "denied",
                "unavailable",
                "timeout",
                "bad request",
                "bad gateway",
                "too many requests",
                "something went wrong",
            ]
            .iter()
            .any(|words| title.contains(words))
    })
}

impl Job<'_> {
    /// Checks the page first, so an element capture never silently returns an
    /// error page or the dialog over the target. Popups made transparent on
    /// request come back right after the image, also when the capture fails.
    pub(super) fn checked_capture(&self, args: &Value) -> ResultValue {
        // Plain viewport capture on a healthy page needs no DOM probe or popup restoration:
        // skip injecting page.js + layers.js and capture directly via Page.captureScreenshot.
        if !needs_capture_prepare(args)
            && self
                .send(Op::Status)
                .ok()
                .is_none_or(|status| !page_might_be_error(&status))
        {
            return Ok(Value::Array(vec![self.capture(args)?]));
        }
        let token = super::super::generate_token();
        let mut prepare = args.clone();
        prepare["token"] = json!(token);
        let check = if args["hide_popups"] == true || args.get("hide").is_some() {
            self.interruptible_page("capture_prepare", &prepare)?
                .ok_or(super::STOPPED)?
        } else {
            self.page("capture_prepare", &prepare)?
        };
        let shot = refusal(args, &check).map_or_else(|| self.capture(args), Err);
        let restored = if check.get("hidden").is_some() {
            self.page("capture_restore", &json!({ "token": token }))
                .map(|_| ())
        } else {
            Ok(())
        };
        let restored = restored.map_err(|e| {
            format!("Could not restore hidden popups ({e}). They return within 70 seconds.")
        });
        let image = match (shot, restored) {
            (Ok(image), Ok(())) => image,
            (Ok(_), Err(hidden)) => return Err(hidden),
            (Err(e), Ok(())) => return Err(e),
            (Err(e), Err(hidden)) => {
                return Err(format!("{}. {hidden}", e.trim_end_matches('.')));
            }
        };
        let mut note = serde_json::Map::new();
        for key in [
            "page",
            "covered",
            "partly_covered",
            "hidden",
            "hidden_omitted",
        ] {
            if !check[key].is_null() {
                note.insert(key.into(), check[key].clone());
            }
        }
        let mut out = Vec::new();
        if !note.is_empty() {
            out.push(text(Value::Object(note)));
        }
        out.push(image);
        Ok(Value::Array(out))
    }

    // CDP's beyond-viewport capture can cause a responsive layout to reflow. For a
    // stable capture ask for the ordinary viewport, then crop on the request thread.
    pub(super) fn stable_capture(&self, args: &Value, delay: Duration) -> ResultValue {
        let mut last = Value::Null;
        let mut since = Instant::now();
        let geometry = self.until(args, "stable capture layout", || {
            let current = self.page("measure", args)?;
            if last != current {
                last = current;
                since = Instant::now();
                return Ok(None);
            }
            Ok((since.elapsed() >= delay).then_some(current))
        })?;
        let shot = self.cdp(
            "Page.captureScreenshot",
            json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}),
        )?;
        if self.page("measure", args)? != geometry {
            return Err("Layout changed during capture. Retry after the page settles.".into());
        }
        let data = shot["data"].as_str().ok_or("No frame was available")?;
        let bytes = STANDARD.decode(data).map_err(|e| e.to_string())?;
        let viewport = &geometry["viewport"];
        let clip = &geometry["clip"];
        let cropped = crop(&bytes, viewport, clip)?;
        Ok(
            json!({"type":"image","mimeType":"image/png","data":STANDARD.encode(cropped),
            "_meta":{"viewport":viewport,"clip":clip}}),
        )
    }
}

/// Why an element capture would show something other than its target.
fn refusal(args: &Value, check: &Value) -> Option<String> {
    let page = &check["page"];
    if check["missing"] == true {
        let failed = if page.is_object() {
            format!(" The page failed to load: {page}")
        } else {
            String::new()
        };
        return Some(format!(
            "Element missing or stale. Request a fresh snapshot.{failed}"
        ));
    }
    let targeted = args.get("selector").is_some() || args.get("element").is_some();
    if !targeted || args["allow_blocked"] == true {
        return None;
    }
    if page.is_object() {
        return Some(format!(
            "Nothing captured. The page failed to load: {page}. Set allow_blocked to capture it anyway."
        ));
    }
    let layer = &check["covered"];
    layer.is_object().then(|| {
        format!(
            "Nothing captured. A {} covers the target in the current view: {layer}. \
            Inspect a picture by URL with image, make the layer transparent for this capture with hide \
            in a tab this session opened, or set allow_blocked to capture it anyway.",
            layer["role"].as_str().unwrap_or("layer")
        )
    })
}

/// Where `clip` starts and ends along one axis of an image of the viewport, in fractional
/// pixels, or None when either is empty. Callers decide how far outside the image it may lie.
pub(super) fn project(
    view: &Value,
    clip: &Value,
    pos: &str,
    size: &str,
    pixels: u32,
) -> Result<Option<(f64, f64)>, String> {
    let number = |n: &Value| n.as_f64().ok_or("Missing viewport geometry");
    let extent = number(&view[size])?;
    let scale = f64::from(pixels) / extent;
    let start = (number(&clip[pos])? - number(&view[pos])?) * scale;
    let end = start + number(&clip[size])? * scale;
    Ok((extent > 0.0 && end > start).then_some((start, end)))
}

/// Opens a viewport screenshot and returns its rows with the bytes per pixel.
pub(super) fn open_viewport(bytes: &[u8]) -> Result<(png::Reader<&[u8]>, usize), String> {
    let reader = png::Decoder::new(bytes)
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
    Ok((reader, channels))
}

/// Whole pixels, rounded outward so a crop keeps its fractional edges.
fn bounds(
    view: &Value,
    clip: &Value,
    pos: &str,
    size: &str,
    pixels: u32,
) -> Result<(usize, usize), String> {
    let (start, end) = project(view, clip, pos, size, pixels)?
        .filter(|(start, end)| *start >= 0.0 && *end <= f64::from(pixels) + 0.001)
        .ok_or("Crop outside the composited viewport")?;
    Ok((
        start.floor() as usize,
        (end.ceil() as usize).min(pixels as usize),
    ))
}

// Keep only the selected rows. No full-size uncompressed copy besides the decoder.
pub(super) fn crop(bytes: &[u8], view: &Value, clip: &Value) -> Result<Vec<u8>, String> {
    let (mut reader, channels) = open_viewport(bytes)?;
    let info = reader.info();
    let (left, right) = bounds(view, clip, "x", "width", info.width)?;
    let (top, bottom) = bounds(view, clip, "y", "height", info.height)?;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, (right - left) as u32, (bottom - top) as u32);
    encoder.set_color(info.color_type);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    let mut stream = writer.stream_writer().map_err(|e| e.to_string())?;
    for row in 0..bottom {
        let line = reader
            .next_row()
            .map_err(|e| e.to_string())?
            .ok_or("Incomplete screenshot")?;
        if row >= top {
            use std::io::Write;
            stream
                .write_all(&line.data()[left * channels..right * channels])
                .map_err(|e| e.to_string())?;
        }
    }
    stream.finish().map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_includes_fractional_edges_after_scroll_and_display_scaling() {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 6, 4);
        encoder.set_color(png::ColorType::Rgb);
        let raw: Vec<u8> = (0..72).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&raw)
            .unwrap();
        let view = json!({"x":2,"y":50,"width":3,"height":2});
        let clip = json!({"x":3.25,"y":50.5,"width":1,"height":1});
        let result = crop(&bytes, &view, &clip).unwrap();
        let mut decoder = png::Decoder::new(result.as_slice()).read_info().unwrap();
        let mut data = vec![0; decoder.output_buffer_size()];
        let info = decoder.next_frame(&mut data).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(data, [&raw[24..33], &raw[42..51]].concat());
        assert!(crop(&bytes, &view, &json!({"x":1,"y":50,"width":2,"height":1})).is_err());
    }

    #[test]
    fn plain_viewport_capture_skips_prepare_while_targeted_or_hidden_captures_keep_it() {
        assert!(!needs_capture_prepare(&json!({"session":"s","tab":1})));
        assert!(!needs_capture_prepare(&json!({"hide_popups":false})));
        for args in [
            json!({"selector":"#btn"}),
            json!({"element":"a-1"}),
            json!({"region":{"x":0,"y":0,"width":10,"height":10}}),
            json!({"hide_popups":true}),
            json!({"hide":".banner"}),
            json!({"stable_ms":200}),
        ] {
            assert!(needs_capture_prepare(&args), "expected prepare for {args}");
        }
        assert!(!page_might_be_error(
            &json!({"http_status":200,"url":"https://example.com","title":"Home"})
        ));
        assert!(page_might_be_error(&json!({"http_status":404})));
        assert!(page_might_be_error(
            &json!({"url":"chrome-error://chromewebdata/"})
        ));
        assert!(page_might_be_error(&json!({"title":"Error Page"})));
        assert!(!page_might_be_error(&json!({"title":"40 recipes"})));
    }

    #[test]
    fn every_error_title_the_page_check_knows_leaves_the_fast_path() {
        let named = include_str!("layers.js")
            .split_once("/^(?:")
            .and_then(|(_, rest)| rest.split_once(")$|"))
            .unwrap()
            .0;
        assert!(named.contains("access denied"));
        for title in named.split('|') {
            assert!(page_might_be_error(&json!({"title":title})), "{title}");
        }
        for code in 400..600 {
            for title in [format!("{code}"), format!("HTTP  {code}: Unauthorized")] {
                assert!(page_might_be_error(&json!({"title":title})), "{title}");
            }
        }
        for title in ["\u{FEFF}511", "HTTP\u{FEFF}451"] {
            assert!(page_might_be_error(&json!({"title":title})), "{title:?}");
        }
    }
}
