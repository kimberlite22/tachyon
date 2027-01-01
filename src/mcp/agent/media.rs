use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};

const MAX_OBSERVE_SECONDS: u64 = 300;

fn wav(pcm: &[u8], max_seconds: u64) -> ResultValue {
    let max_bytes = (max_seconds.clamp(1, MAX_OBSERVE_SECONDS) as usize + 1) * 32000;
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
    // Chromium's history is independent of page scripts. Never echo signed addresses.
    fn matches_url(&self, expected: &url::Url) -> Result<bool, String> {
        let history = self.cdp("Page.getNavigationHistory", json!({}))?;
        let actual = history["currentIndex"]
            .as_u64()
            .and_then(|i| history["entries"][i as usize]["url"].as_str())
            .ok_or("Cannot read the page address")?;
        Ok(url::Url::parse(actual).is_ok_and(|actual| actual == *expected))
    }

    pub(super) fn observe(
        &self,
        name: &str,
        args: &Value,
        out: &mut Vec<Value>,
    ) -> Result<(), String> {
        let seconds = args["seconds"].as_u64().unwrap_or(5);
        let frames = args["frames"].as_u64().unwrap_or(4);
        if !(1..=30).contains(&seconds) || !(1..=12).contains(&frames) {
            return Err("Use 1-30 seconds and 1-12 frames".into());
        }
        let expected = args["expected_url"]
            .as_str()
            .map(url::Url::parse)
            .transpose()
            .map_err(|_| "expected_url must be a full URL")?;
        let document = || {
            self.send(Op::Status)?["document"]
                .as_u64()
                .ok_or_else(|| "Cannot track the captured document".to_owned())
        };
        // Bracket the first URL read so that a same-address reload cannot race setup.
        let initial = expected.as_ref().map(|_| document()).transpose()?;
        if let Some(expected) = &expected {
            if !self.matches_url(expected)? || Some(document()?) != initial {
                return Err(
                    "Nothing was captured. The page changed or differs from expected_url.".into(),
                );
            }
        }
        let stay = || -> Result<(), String> {
            if let Some(expected) = &expected {
                if !self.matches_url(expected)? || Some(document()?) != initial {
                    return Err("Capture stopped. The page or a frame changed. Only earlier frames are returned, without sound.".into());
                }
            }
            Ok(())
        };
        let audio = name == "listen" || args["audio"] != false;
        let token = super::super::generate_token();
        let player_clock = std::cell::Cell::new((0, 0));
        let player = |start: bool| {
            self.eval(&format!(
                "({})({})",
                include_str!("media.js"),
                json!({
                    "selector":args["selector"],"start":start,"seconds":seconds,"token":token,
                    "watch":name == "watch","guarded":initial.is_some()
                })
            ))
            .inspect(|value| {
                if !start {
                    player_clock.set((
                        value["clock_gap_samples"].as_u64().unwrap_or(0),
                        value["clock_overlap_samples"].as_u64().unwrap_or(0),
                    ));
                }
            })
        };
        let playback = |begin: bool| {
            self.eval(&format!(
                "({})({})",
                include_str!("playback.js"),
                json!({"selector":args["selector"],"token":token,"begin":begin,
                    "interval":seconds * 1000 / frames})
            ))
        };
        let tracking = (name == "watch").then(|| playback(true));
        let cancel = || self.send(Op::AudioCancel(token.clone()));
        let unwind = |reason: String| match cancel() {
            Ok(_) => reason,
            Err(error) => format!("{reason} Capture cleanup failed: {error}"),
        };
        // The probe can wait for playback to advance. Even a failed probe can
        // return on a different document. Check before opening either tap.
        stay().map_err(unwind)?;
        // A live CEF stream may deliver only zeros when speakers are muted.
        // Keep a player tap for the same interval. Recapturing after the fact
        // would pair sound with the wrong video frames.
        // A watch selector crops the image. Only listen explicitly scopes sound.
        let native = audio
            && (name == "watch" || args["selector"].is_null())
            && self
                .send(Op::Audio {
                    token: token.clone(),
                    seconds: Some(seconds),
                    document: initial,
                })
                .map_err(unwind)?
                == true;
        if audio {
            stay().map_err(unwind)?;
        }
        let tap = audio.then(|| player(true));
        if let (false, "listen", Some(Err(reason))) = (native, name, &tap) {
            return Err(unwind(reason.clone()));
        }
        let started = Instant::now();
        let end = Duration::from_secs(seconds);
        let mut next = 0;
        let mut speaker_muted: Option<bool> = None;
        let record = (|| -> Result<(), String> {
            let mut size = 0;
            while started.elapsed() < end {
                // Check interruption between samples without blocking the UI thread.
                let status = self.send(Op::Status)?;
                stay()?;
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
                    let frame = if let Some(document) = initial {
                        // A selector lookup can finish on a different document.
                        stay()?;
                        self.send(Op::WatchShot { document, params })?
                    } else {
                        self.cdp("Page.captureScreenshot", params)?
                    };
                    // The page can move on while the picture is taken.
                    stay()?;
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
            stay()
        })();
        let requested_ms = seconds * 1000;
        let report = || {
            let start = tracking?;
            let mut details = json!({});
            match start {
                Ok(Value::Bool(true)) => {
                    details["playback"] = playback(false).unwrap_or_else(|e| json!({"error":e}));
                }
                Err(error) => details["playback"] = json!({"error":error}),
                _ => {}
            }
            if next < frames {
                let missed: Vec<_> = (next..frames).map(|i| i * requested_ms / frames).collect();
                details["missed_frame_offsets_ms"] = json!(missed);
            }
            details
                .as_object()
                .is_some_and(|o| !o.is_empty())
                .then(|| text(details))
        };
        // Drain even on frame failure so the next capture can start immediately.
        if audio {
            let tab_sound = native.then(|| {
                self.send(Op::Audio {
                    token: token.clone(),
                    seconds: None,
                    document: None,
                })
            });
            let player_sound = tap.map(|start| start.and_then(|_| player(false)));
            let details = report();
            if tab_sound.as_ref().is_some_and(Result::is_err)
                || player_sound.as_ref().is_some_and(Result::is_err)
            {
                cancel()?;
            }
            stay()?;
            out.extend(details);
            record?;
            let (source, pcm, dropped_samples) = match choose_sound(tab_sound, player_sound) {
                Ok(sound) => sound,
                Err(reason) if name == "watch" && next > 0 => {
                    out.push(text(json!({
                        "requested_ms":requested_ms,
                        "frames_requested":frames,
                        "frames_captured":next,
                        "audio_unavailable":reason,
                    })));
                    return Ok(());
                }
                Err(reason) => return Err(reason),
            };
            let duration_ms = (pcm.len() / 32) as u64;
            let silent = pcm.iter().all(|b| *b == 0);
            let mut summary = json!({
                "source": source,
                "requested_ms": requested_ms,
                "duration_ms": duration_ms,
                "silent": silent,
                "speaker_muted": speaker_muted,
            });
            let block_samples = if source == "player" { 1024 } else { 512 };
            let repeated = repeated_blocks(&pcm, block_samples);
            if repeated > 0 {
                summary["repeated_blocks"] = json!(repeated);
                summary["block_samples"] = json!(block_samples);
            }
            if source == "player" {
                let (gap, overlap) = player_clock.get();
                if gap > 0 || overlap > 0 {
                    summary["clock_gap_samples"] = json!(gap);
                    summary["clock_overlap_samples"] = json!(overlap);
                }
            }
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
            let sound = wav(&pcm, seconds)?;
            stay()?;
            out.push(text(summary));
            out.push(sound);
        } else {
            let details = report();
            stay()?;
            out.extend(details);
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

// Identical adjacent blocks are evidence of repetition, not proof of its
// cause. Silence and steady DC levels carry no information about continuity.
fn repeated_blocks(pcm: &[u8], samples: usize) -> usize {
    let chunks = pcm.chunks_exact(2 * samples);
    chunks
        .clone()
        .zip(chunks.skip(1))
        .filter(|(a, b)| {
            let (values, _) = a.as_chunks::<2>();
            a == b && values.iter().any(|v| *v != values[0])
        })
        .count()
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
    fn distinguishes_repeated_waveforms_from_constant_or_partial_blocks() {
        let signal = [1, 0, 2, 0];
        assert_eq!(repeated_blocks(&signal.repeat(3), 2), 2);
        assert_eq!(repeated_blocks(&[0; 16], 2), 0);
        assert_eq!(repeated_blocks(&[1, 0].repeat(8), 2), 0);
        assert_eq!(repeated_blocks(&[1, 0, 2, 0, 1, 0], 2), 0);
    }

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
        // Longer clips scale above the old 31 s limit.
        let long_pcm = vec![0u8; 40 * 32000];
        assert!(wav(&long_pcm, 30).is_err());
        assert!(wav(&long_pcm, 60).is_ok());
    }
}
