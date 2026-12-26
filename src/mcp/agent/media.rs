use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};

/// The longest watch or listen call.
pub(super) const MAX_OBSERVE_SECONDS: u64 = 30;

fn wav(pcm: &[u8], max_seconds: u64) -> ResultValue {
    let max_bytes = (max_seconds as usize + 1) * 32000;
    if pcm.is_empty() || pcm.len() > max_bytes || !pcm.len().is_multiple_of(2) {
        return Err("Invalid or missing PCM audio".into());
    }
    let size = pcm.len() as u32;
    let mut bytes = Vec::with_capacity(pcm.len() + 44);
    bytes.extend(b"RIFF");
    bytes.extend((size + 36).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes()); // signed PCM
    bytes.extend(1u16.to_le_bytes()); // mono
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(32000u32.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(pcm);
    Ok(json!({"type":"audio","mimeType":"audio/wav","data":STANDARD.encode(bytes)}))
}

impl Job<'_> {
    pub(super) fn observe(
        &self,
        name: &str,
        args: &Value,
        out: &mut Vec<Value>,
    ) -> Result<(), String> {
        let seconds = args["seconds"].as_u64().unwrap_or(5);
        let frames = args["frames"].as_u64().unwrap_or(4);
        if !(1..=MAX_OBSERVE_SECONDS).contains(&seconds) || !(1..=12).contains(&frames) {
            return Err(format!(
                "Use 1-{MAX_OBSERVE_SECONDS} seconds and 1-12 frames"
            ));
        }
        let audio = name == "listen" || args["audio"] != false;
        let token = super::super::generate_token();
        let player = |start: bool| {
            self.eval(&format!(
                "({})({})",
                include_str!("media.js"),
                json!({
                    "selector":args["selector"],"start":start,"seconds":seconds,"token":token
                })
            ))
        };
        // A live CEF stream may deliver only zeros when speakers are muted.
        // Keep a player tap for the same interval. Recapturing after the fact
        // would pair sound with the wrong video frames.
        let native =
            audio && args["selector"].is_null() && self.send(Op::Audio(Some(seconds)))? == true;
        let tapped = if audio {
            match player(true) {
                Ok(_) => true,
                Err(_) if native => false,
                Err(e) => return Err(e),
            }
        } else {
            false
        };
        let started = Instant::now();
        let end = Duration::from_secs(seconds);
        let mut next = 0;
        let mut speaker_muted: Option<bool> = None;
        let record = (|| -> Result<(), String> {
            let mut size = 0;
            while started.elapsed() < end {
                // Check interruption between samples without blocking the UI thread.
                let status = self.send(Op::Status)?;
                if let Some(muted) = status["speaker_muted"].as_bool() {
                    speaker_muted = Some(muted);
                }
                let elapsed = started.elapsed();
                if name == "watch"
                    && next < frames
                    && elapsed >= end.mul_f64(next as f64 / frames as f64)
                {
                    let mut params = json!({"format":"jpeg","quality":65,"fromSurface":true,"captureBeyondViewport":false});
                    if args.get("selector").is_some() {
                        let mut clip = self.page("clip", args)?;
                        clip["scale"] =
                            json!((960.0 / clip["width"].as_f64().unwrap_or(960.0)).min(1.0));
                        params["clip"] = clip;
                        params["captureBeyondViewport"] = json!(true);
                    }
                    let frame = self.cdp("Page.captureScreenshot", params)?;
                    let data = frame["data"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or("Missing video frame")?;
                    size += data.len();
                    if size > 12_000_000 {
                        return Err(
                            "Frame budget exceeded. Reduce frames or use a selector.".into()
                        );
                    }
                    out.push(text(json!({"frame_ms":elapsed.as_millis()})));
                    out.push(json!({"type":"image","mimeType":"image/jpeg","data":data}));
                    next += 1;
                }
                std::thread::sleep(
                    Duration::from_millis(100).min(end.saturating_sub(started.elapsed())),
                );
            }
            Ok(())
        })();
        let requested_ms = seconds * 1000;
        // Drain even on frame failure so the next capture can start immediately.
        if audio {
            let tab_sound = native.then(|| self.send(Op::Audio(None)));
            let player_sound = tapped.then(|| player(false));
            record?;
            let (source, pcm, dropped_samples) = choose_sound(tab_sound, player_sound)?;
            let duration_ms = (pcm.len() / 32) as u64;
            let silent = pcm.iter().all(|b| *b == 0);
            let mut summary = json!({
                "source": source,
                "requested_ms": requested_ms,
                "duration_ms": duration_ms,
                "silent": silent,
                "speaker_muted": speaker_muted,
            });
            if duration_ms + 500 < requested_ms {
                summary["shortfall_ms"] = json!(requested_ms.saturating_sub(duration_ms));
            }
            if dropped_samples > 0 {
                summary["dropped_samples"] = json!(dropped_samples);
            }
            if name == "watch" {
                summary["frames_requested"] = json!(frames);
                summary["frames_captured"] = json!(next);
            }
            out.push(text(summary));
            out.push(wav(&pcm, seconds)?);
        } else {
            record?;
            if name == "watch" && next < frames {
                out.push(text(json!({
                    "requested_ms": requested_ms,
                    "frames_requested": frames,
                    "frames_captured": next,
                })));
            }
        }
        Ok(())
    }
}

fn decode_clip(value: Value) -> Result<(Vec<u8>, usize), String> {
    let (encoded, dropped) = match value.as_str() {
        Some(s) => (s, 0),
        None => (
            value["pcm"].as_str().ok_or("Missing PCM")?,
            value["dropped_samples"].as_u64().unwrap_or(0) as usize,
        ),
    };
    let pcm = STANDARD
        .decode(encoded)
        .map_err(|_| "Invalid audio bytes".to_string())?;
    Ok((pcm, dropped))
}

fn choose_sound(
    tab: Option<ResultValue>,
    player: Option<ResultValue>,
) -> Result<(&'static str, Vec<u8>, usize), String> {
    let mut silent = None;
    let mut errors = Vec::new();
    for (name, result) in [("tab", tab), ("player", player)] {
        let Some(result) = result else { continue };
        match result.and_then(decode_clip) {
            Ok((pcm, dropped)) if pcm.iter().any(|b| *b != 0) => return Ok((name, pcm, dropped)),
            Ok((pcm, dropped)) if !pcm.is_empty() => silent = Some((name, pcm, dropped)),
            Ok(_) => errors.push(format!("{name} supplied no samples")),
            Err(e) => errors.push(format!("{name} capture failed: {e}")),
        }
    }
    silent.ok_or_else(|| errors.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_silent_loopback_uses_simultaneous_player_samples() {
        let clip = |b: [u8; 2]| Some(Ok(json!({"pcm": STANDARD.encode(b), "dropped_samples": 3})));
        let raw = |b: [u8; 2]| Some(Ok(json!(STANDARD.encode(b))));
        assert_eq!(
            choose_sound(clip([0, 0]), raw([1, 0])).unwrap(),
            ("player", vec![1, 0], 0)
        );
        assert_eq!(
            choose_sound(clip([2, 0]), raw([1, 0])).unwrap(),
            ("tab", vec![2, 0], 3)
        );
        assert!(choose_sound(Some(Err("closed".into())), None).is_err());
    }
    #[test]
    fn wav_is_length_delimited_mono_pcm() {
        assert!(wav(&[], 5).is_err());
        let clip = wav(&[1, 2, 3, 4], 5).unwrap();
        assert_eq!(clip["mimeType"], "audio/wav");
        let bytes = STANDARD.decode(clip["data"].as_str().unwrap()).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[24..28], &16000u32.to_le_bytes());
        assert_eq!(&bytes[40..], &[4, 0, 0, 0, 1, 2, 3, 4]);
        // A clip may run one second over what was asked for.
        let longest = vec![0u8; (MAX_OBSERVE_SECONDS as usize + 1) * 32000];
        assert!(wav(&longest, MAX_OBSERVE_SECONDS).is_ok());
        assert!(wav(&longest, MAX_OBSERVE_SECONDS - 1).is_err());
    }
}
