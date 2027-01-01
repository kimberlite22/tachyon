//! One drag with real input. Chromium hands a native drag over instead of starting the
//! system's own, which would take the user's mouse. Every step checks ownership and the
//! user's takeover again, and the button is let go on every way out.
use super::*;

const DEFAULT_STEPS: u64 = 12;
const MOVE_PAUSE: Duration = Duration::from_millis(16);
/// Held still after the press and before the drop, as pages look for a deliberate drag.
const HOLD: Duration = Duration::from_millis(100);
/// How long a page that has not reacted yet may still do so.
const SETTLE: Duration = Duration::from_millis(600);
const HANDOVER: Duration = Duration::from_secs(1);

type Point = (f64, f64);

/// Endpoints are one element ID, one selector or one viewport point.
pub(super) fn check(args: &Value) -> Result<(), String> {
    for end in ["from", "to"] {
        let Some(value) = args.get(end) else { continue };
        let named = |key: &str| {
            value[key]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 512)
        };
        let valid = value.as_object().is_some_and(|fields| match fields.len() {
            1 => named("element") || named("selector"),
            2 => value["x"].is_number() && value["y"].is_number(),
            _ => false,
        });
        if !valid {
            return Err(format!(
                "Use one of element, selector or x and y in {end}, for example {{\"selector\":\"#card\"}}"
            ));
        }
    }
    if args
        .get("steps")
        .is_some_and(|v| v.as_u64().is_none_or(|n| n == 0))
    {
        return Err("Use steps of 1 or more".into());
    }
    Ok(())
}

fn point(value: &Value) -> Result<Point, String> {
    value["x"]
        .as_f64()
        .zip(value["y"].as_f64())
        .ok_or_else(|| "Missing drag position".into())
}

/// What the page did, and a notice when that is nothing or cannot be told.
fn reaction(seen: &Value, native: bool) -> (&'static str, Option<&'static str>) {
    // Only after the drop: a page that leaves during the drag cancels it.
    if seen["navigated"] == true {
        ("navigated", None)
    } else if seen["dropped"] == true {
        ("dropped", None)
    } else if seen["framed"] == true || (native && seen["started"] != true) {
        ("unknown", Some("The drag began or ended in an embedded frame, whose reaction is not visible here. Take a capture to check the result."))
    } else if native {
        (
            "drop_refused",
            Some("The page started the drag but did not accept a drop at this point."),
        )
    } else if seen["changes"].as_u64().unwrap_or(0) > 0 {
        ("changed", None)
    } else if seen["cancelled"] == true {
        (
            "drag_refused",
            Some("The page cancelled the drag as it started, and nothing changed after that."),
        )
    } else {
        ("none", Some("The page did not react: no drag started, and neither its elements nor its fields changed. Canvas drawings and shadow roots are not checked, so take a capture if the page uses them."))
    }
}

impl Job<'_> {
    pub(super) fn drag(&self, args: &Value, progress: &mut Progress) -> ResultValue {
        let _turn = Turn::acquire(self, Operation::Drag)?;
        let token = super::super::generate_token();
        let mut held = None;
        let result = self
            .send(Op::DragStart(token.clone()))
            .and_then(|_| self.drag_held(args, progress, &mut held, &token));
        // The view cleans up this drag only, even after timeout or takeover.
        let released = self.send(Op::DragEnd(token, held));
        match (result, released) {
            (Ok(mut answer), Err(e)) => {
                answer["cleanup_error"] = json!(e);
                Ok(answer)
            }
            (Err(e), Err(cleanup)) if cleanup != e => {
                Err(format!("{e} Cleaning up after the drag failed: {cleanup}"))
            }
            (result, _) => result,
        }
    }

    fn drag_held(
        &self,
        args: &Value,
        progress: &mut Progress,
        held: &mut Option<Point>,
        token: &str,
    ) -> ResultValue {
        let (from, to) = self.drag_ends(args)?;
        let probe = |phase: &str| {
            self.eval_sync(&format!(
                "({})({})",
                include_str!("drag.js"),
                json!({"phase":phase,"token":token,
                    "points":[{"x":from.0,"y":from.1},{"x":to.0,"y":to.1}]})
            ))
        };
        // Check the page observer as well as the browser's document generation.
        let same_page = || {
            let seen = probe("read")?;
            if seen["navigated"] == true {
                return Err("the page navigated, so nothing was dropped.".to_owned());
            }
            Ok(seen)
        };
        let mouse = |kind: &str, (x, y): Point| {
            same_page()?;
            let mut event = json!({"type":kind,"x":x,"y":y,"button":"left","clickCount":1});
            event["buttons"] = json!(u8::from(kind != "mouseReleased"));
            self.cdp("Input.dispatchMouseEvent", event)
        };
        let native = |kind: &str, (x, y): Point, data: &Value| {
            same_page()?;
            self.cdp(
                "Input.dispatchDragEvent",
                json!({"type":kind,"x":x,"y":y,"data":data}),
            )
        };
        probe("watch")?;
        self.cdp(
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved","x":from.0,"y":from.1}),
        )?;
        progress.delivery = Some("unknown");
        *held = Some(from);
        mouse("mousePressed", from)?;
        std::thread::sleep(HOLD);
        same_page().map_err(|e| format!("Drag cancelled before it moved: {e}"))?;
        probe("pressed")?;

        let steps = args["steps"].as_u64().unwrap_or(DEFAULT_STEPS);
        let mut data = Value::Null;
        for step in 1..=steps {
            let part = step as f64 / steps as f64;
            let at = (
                from.0 + (to.0 - from.0) * part,
                from.1 + (to.1 - from.1) * part,
            );
            let moved = if data.is_null() {
                mouse("mouseMoved", at)
                    .and_then(|_| self.send(Op::DragData))
                    .and_then(|taken| {
                        data = taken;
                        if data.is_null() {
                            return Ok(Value::Null);
                        }
                        native("dragEnter", at, &data)
                    })
            } else {
                native("dragOver", at, &data)
            }
            .and_then(|_| same_page());
            if let Err(e) = moved {
                return Err(if e == STOPPED {
                    e
                } else {
                    format!("Drag let go after {} of {steps} moves: {e}", step - 1)
                });
            }
            std::thread::sleep(MOVE_PAUSE);
        }
        std::thread::sleep(HOLD);
        // The renderer reports a drag just after the move that started it.
        if data.is_null() {
            let started = same_page()
                .map_err(|e| format!("Drag cancelled before the drop: {e}"))?["started"]
                == true;
            let until = Instant::now() + HANDOVER;
            loop {
                data = self.send(Op::DragData)?;
                if !data.is_null() {
                    native("dragEnter", to, &data)?;
                    break;
                }
                if !started {
                    break;
                }
                if Instant::now() >= until {
                    return Err("The page started a drag that Tachyon could not take over, so it was let go without a drop.".into());
                }
                std::thread::sleep(MOVE_PAUSE);
            }
        }
        let is_native = !data.is_null();
        if is_native {
            native("dragOver", to, &data)?;
        }
        same_page().map_err(|e| format!("Drag cancelled before the drop: {e}"))?;
        if is_native {
            native("drop", to, &data)?;
        } else {
            mouse("mouseReleased", to)?;
        }
        *held = None;
        progress.sent();

        let until = Instant::now() + SETTLE;
        loop {
            let seen = probe("read")?;
            if matches!(
                reaction(&seen, is_native).0,
                "navigated" | "dropped" | "changed"
            ) || Instant::now() >= until
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let (reaction, notice) = reaction(&probe("end")?, is_native);
        let mut answer = json!({
            "from":{"x":from.0,"y":from.1},"to":{"x":to.0,"y":to.1},"steps":steps,
            "drag":if is_native {"native"} else {"pointer"},"reaction":reaction
        });
        if let Some(notice) = notice {
            answer["notice"] = json!(notice);
        }
        Ok(answer)
    }

    /// Both ends in one viewport. A given point refers to the current scroll position, so
    /// nothing scrolls then.
    fn drag_ends(&self, args: &Value) -> Result<(Point, Point), String> {
        let find = |end: &str, scroll: &str| {
            let mut target = args[end].clone();
            target["scroll"] = json!(scroll);
            self.locate_point(&target)
                .and_then(|found| point(&found))
                .map_err(|e| {
                    if e == STOPPED {
                        e
                    } else {
                        format!("Cannot use {end}: {e}")
                    }
                })
        };
        if ["from", "to"]
            .iter()
            .all(|end| args[end].get("x").is_none())
        {
            find("from", "center")?;
            find("to", "nearest")?;
        }
        let ends = find("from", "none").and_then(|from| Ok((from, find("to", "none")?)));
        ends.map_err(|e| {
            if e.contains("outside the") {
                format!("{e}. Both ends must be in the viewport at once.")
            } else {
                e
            }
        })
    }
}
