//! Video frames are taken one decoded frame per page call. Each frame keeps its own
//! time limit, ownership and the user's takeover are checked again before every seek, and
//! frames already taken survive a later timeout, failure or takeover.
use super::*;

/// One page call waits at most this long for its frame, below the script limit.
pub(super) const FRAME_LIMIT_MS: u64 = 8000;
pub(super) const FRAME_DEFAULT_MS: u64 = 4000;
/// Room left for the remaining page calls and the closing status.
const CALL_MARGIN: Duration = Duration::from_secs(4);
const IMAGE_BUDGET: usize = 8_000_000;

/// A missing frame that a later call can retry with the same video.
fn retryable(reason: &str) -> bool {
    !matches!(
        reason,
        "outside duration"
            | "source changed"
            | "video ID mismatch or unavailable"
            | "player does not permit frame export"
            | STOPPED
    )
}

impl Job<'_> {
    pub(super) fn video_frames(
        &self,
        args: &Value,
        out: &mut Vec<Value>,
    ) -> Result<Option<Value>, String> {
        let limit = args["frame_timeout_ms"]
            .as_u64()
            .unwrap_or(FRAME_DEFAULT_MS)
            .min(FRAME_LIMIT_MS);
        let _turn = Turn::acquire(self, Operation::Video)?;
        // The wait for the previous capture counts toward this job. Apply
        // the existing per-frame budget before changing the player at all.
        if !self.can_sample(limit) {
            let source = args.get("resume").unwrap_or(args);
            let times = source["times"].as_array().ok_or("Provide video times")?;
            let mut resume = json!({"times":times});
            if source["video_id"].is_string() {
                resume["video_id"] = source["video_id"].clone();
            }
            let frames: Vec<_> = times
                .iter()
                .map(|time| json!({"requested":time,"missing":"call time limit"}))
                .collect();
            out.push(text(
                json!({"frames":frames,"frames_requested":times.len(),"frames_captured":0,
                "missing":times,"resume":resume,"stopped":"call time limit"}),
            ));
            return Ok(None);
        }
        let token = super::super::generate_token();
        let result = self.capture_video(args, out, limit, &token);
        // Cleanup is token-scoped and runs even when a page reply was lost,
        // the selector no longer matches, the user took over or time ran out.
        match (result, self.send(Op::VideoEnd(token))) {
            (Err(error), Err(cleanup)) => Err(format!("{error} Video cleanup failed: {cleanup}")),
            (Ok(_), Err(cleanup)) => Err(format!("Video cleanup failed: {cleanup}")),
            (result, Ok(_)) => result,
        }
    }

    fn can_sample(&self, limit: u64) -> bool {
        self.deadline.saturating_duration_since(Instant::now())
            >= Duration::from_millis(limit) + CALL_MARGIN
    }

    fn capture_video(
        &self,
        args: &Value,
        out: &mut Vec<Value>,
        limit: u64,
        token: &str,
    ) -> Result<Option<Value>, String> {
        let source = args.get("resume").unwrap_or(args);
        let times = source["times"].as_array().ok_or("Provide video times")?;
        let step = |phase: &str, extra: Value| {
            let mut options = json!({"phase":phase,"token":token,"selector":args["selector"],
                "frame_width":args["frame_width"],"video_id":source["video_id"],
                "allow_playback":args["allow_playback"] == true});
            if let (Some(options), Value::Object(extra)) = (options.as_object_mut(), extra) {
                options.extend(extra);
            }
            let script = self.script("video_frames", &options);
            match self.send(Op::VideoEval {
                token: token.to_owned(),
                prepare: phase == "prepare",
                params: eval_params(&script, true),
            }) {
                Err(e) if e == STOPPED => Ok(None),
                reply => Self::eval_result(reply?).map(Some),
            }
        };
        let mut report = step("prepare", json!({}))?.ok_or(STOPPED)?;
        let fields = report.as_object_mut().ok_or("Missing video report")?;
        if let Some(reason) = fields.remove("unavailable") {
            // Keep the error, codecs and playback support together with the refusal.
            let reason = reason.as_str().unwrap_or("Video unavailable").to_owned();
            report["frames"] = times
                .iter()
                .map(|t| json!({"requested":t,"missing":reason}))
                .collect();
            report["frames_requested"] = json!(times.len());
            report["frames_captured"] = json!(0);
            report["missing"] = json!(times);
            out.push(text(report));
            return Err(reason);
        }
        let expect = fields.remove("expect").unwrap_or_default();
        let start = fields.remove("start").filter(Value::is_number);
        let was_playing = fields.remove("was_playing") == Some(json!(true));
        let (mut frames, mut images, mut size) = (Vec::new(), Vec::new(), 0);
        let mut stopped: Option<String> = None;
        let mut sought = false;
        for time in times {
            let mut frame = if let Some(reason) = &stopped {
                json!({"missing":reason})
            } else if !self.can_sample(limit) {
                json!({"missing":"call time limit","stop":true})
            } else {
                sought = true;
                match step(
                    "frame",
                    json!({"time":time,"expect":expect,"frame_timeout_ms":limit}),
                ) {
                    Ok(Some(frame)) if frame.is_object() => frame,
                    Ok(Some(_)) => json!({"missing":"invalid frame result","stop":true}),
                    Ok(None) => json!({"missing":STOPPED,"stop":true}),
                    // Script errors are this tool's own messages or protocol errors.
                    Err(e) => json!({"missing":format!("page call failed: {e}"),"stop":true}),
                }
            };
            let fields = frame.as_object_mut().ok_or("Invalid frame")?;
            if fields.remove("stop") == Some(json!(true)) {
                stopped = Some(
                    fields
                        .get("missing")
                        .and_then(Value::as_str)
                        .unwrap_or("stopped")
                        .to_owned(),
                );
            }
            if let Some(data) = fields.remove("jpeg") {
                match data.as_str().filter(|s| !s.is_empty()) {
                    Some(data) if size + data.len() <= IMAGE_BUDGET => {
                        size += data.len();
                        images.push(json!({"type":"image","mimeType":"image/jpeg","data":data}));
                        fields.insert("image".into(), json!(images.len()));
                    }
                    Some(_) => {
                        fields.clear();
                        fields.insert("missing".into(), json!("image budget exceeded"));
                    }
                    None => {
                        fields.clear();
                        fields.insert("missing".into(), json!("invalid frame image"));
                    }
                }
            }
            fields.insert("requested".into(), time.clone());
            frames.push(frame);
        }
        // A takeover leaves the player as the user has it now.
        if let Some(start) =
            start.filter(|_| (sought || was_playing) && stopped.as_deref() != Some(STOPPED))
        {
            let restore = || -> Result<Option<Value>, String> {
                let args = json!({"time":start,"expect":expect,"was_playing":was_playing,"frame_timeout_ms":limit});
                let Some(done) = step("restore", args.clone())? else {
                    return Ok(None);
                };
                if was_playing && done["resume"] == true {
                    let Some(mut resumed) = step("resume", args)? else {
                        return Ok(None);
                    };
                    if done["presentation_timeout"] == true && resumed.is_object() {
                        resumed["presentation_timeout"] = json!(true);
                    }
                    return Ok(Some(resumed));
                }
                Ok(Some(done))
            };
            match restore() {
                Ok(Some(done)) => {
                    if done["playing"].is_boolean() {
                        report["playing"] = done["playing"].clone();
                    }
                    if done["presentation_timeout"] == true {
                        report["restore_error"] =
                            json!("The original video frame was not confirmed before timeout.");
                    } else if done["restored"] == true {
                        report["restored_time"] = start;
                    } else if !(was_playing && done["playing"] == true) {
                        report["restore_error"] =
                            json!("Could not restore the original player state");
                    }
                }
                Ok(None) => report["restore_error"] = json!(STOPPED),
                Err(reason) => report["restore_error"] = json!(reason),
            }
        }
        let missing = |retry: bool| {
            frames
                .iter()
                .filter(|f| {
                    f["missing"]
                        .as_str()
                        .is_some_and(|reason| !retry || retryable(reason))
                })
                .map(|f| f["requested"].clone())
                .collect::<Vec<_>>()
        };
        report["missing"] = json!(missing(false));
        let retry = missing(true);
        if !retry.is_empty() {
            let mut resume = json!({"times":retry});
            if expect["video_id"].is_string() {
                resume["video_id"] = expect["video_id"].clone();
            }
            report["resume"] = resume;
        }
        if let Some(reason) = stopped {
            report["stopped"] = json!(reason);
        }
        report["frames_requested"] = json!(times.len());
        report["frames_captured"] = json!(images.len());
        report["frames"] = json!(frames);
        out.push(text(report));
        out.extend(images);
        Ok(None)
    }

    /// Pause every player in the tab and record where it was.
    pub(super) fn park(&self, args: &Value) -> ResultValue {
        let expression = format!(
            "({})(null,{})",
            include_str!("video.js"),
            json!({"phase":"park"})
        );
        let mut place = self.page_eval(&expression)?.ok_or(STOPPED)?;
        let blank = args["blank"] == true;
        // A stop during the pause also cancels blanking.
        self.send(Op::Park(place.clone(), blank))?;
        place["blank"] = json!(blank);
        Ok(place)
    }
}
