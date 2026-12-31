//! A canvas lives in one private tab. Its shell owns the controls and feedback queue.
//! Only the sandboxed child receives the agent's document.
use super::{Job, Op, ResultValue};
use crate::theme::ThemeConfig;
use serde_json::{json, Value};

// An initial about:blank can lack a SiteInstance site when Chromium creates
// the sandboxed srcdoc frame. Commit a real, local document before mounting.
pub(crate) const URL: &str = "data:text/html,%3C!doctype%20html%3E#tachyon-canvas";

pub(crate) fn shell(theme: &ThemeConfig, token: &str) -> String {
    format!(
        "({})({}, {}, {}, {}, {})",
        include_str!("canvas.js"),
        json!(URL),
        json!(include_str!("canvas.html")),
        json!({
            "surface":theme.surface, "field":theme.field, "hover":theme.field_hover,
            "text":theme.text, "icon":theme.icon, "border":theme.border,
            "purple":theme.agent_accent, "badge":theme.agent_badge_bg,
            "badgeText":theme.agent_badge_fg, "danger":theme.danger,
        }),
        include_str!("canvas-content.js"),
        json!(token)
    )
}

fn validate(args: &Value) -> Result<(), String> {
    let creating = args.get("tab").is_none();
    let html = args.get("html").and_then(Value::as_str);
    let patch = args.get("patch").and_then(Value::as_object);
    let title = args.get("title").and_then(Value::as_str);
    if args["recent"] == true {
        if args
            .as_object()
            .unwrap()
            .keys()
            .any(|k| !matches!(k.as_str(), "session" | "recent"))
        {
            return Err("Use recent alone to list kept canvases".into());
        }
        return Ok(());
    }
    let restoring = args.get("restore").is_some();
    if restoring && (!creating || !read_only(args) || args.get("wait_ms").is_some()) {
        return Err("Use restore with a saved Canvas ID and optional display or activate".into());
    }
    if args["crop"] == true && (creating || !read_only(args)) {
        return Err("Use crop on a Canvas read".into());
    }
    if let Some(preview) = args.get("preview") {
        if creating || !read_only(args) {
            return Err("Use preview on a Canvas read".into());
        }
        check_preview(preview)?;
    }
    if let Some(choice) = args.get("choose") {
        let others = ["title", "html", "patch", "marks"];
        if creating
            || others.iter().any(|k| args.get(k).is_some())
            || choice
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 200)
        {
            return Err(
                "Use choose alone on an open Canvas with a label or ID of 1 to 200 characters"
                    .into(),
            );
        }
    }
    if creating && !restoring && (title.is_none() || patch.is_some()) {
        return Err("Supply title to open a canvas, or tab to patch one".into());
    }
    if !creating
        && (args["activate"] == true
            || args.get("display").is_some()
            || args.get("label").is_some())
    {
        return Err("Use a display, activate=true and label only when opening a canvas".into());
    }
    if title.is_some_and(|s| s.trim().is_empty() || s.chars().count() > 100) {
        return Err("Use a canvas title of 1 to 100 characters".into());
    }
    if html.is_some_and(|s| s.trim().is_empty() || s.len() > 2 * 1024 * 1024) {
        return Err("Supply non-empty self-contained html up to 2 MiB".into());
    }
    if let Some(items) = patch {
        if html.is_some()
            || items.is_empty()
            || items.len() > 128
            || items
                .iter()
                .any(|(id, v)| id.trim().is_empty() || id.len() > 128 || !v.is_string())
        {
            return Err(
                "Supply either html or a patch of 1 to 128 element IDs mapped to HTML strings"
                    .into(),
            );
        }
    }
    if let Some(marks) = args["marks"].as_array() {
        if marks.len() > 64 || !marks.iter().all(valid_mark) {
            return Err("Use up to 64 marks, each with 1 to 128 [x,y] percent points and an optional short label".into());
        }
    }
    if let Some(ms) = args["wait_ms"].as_u64() {
        if ms > 60000 || !read_only(args) {
            return Err("Use wait_ms up to 60000 only when reading a canvas".into());
        }
    }
    Ok(())
}

fn read_only(args: &Value) -> bool {
    ["title", "html", "patch", "marks", "choose"]
        .iter()
        .all(|k| args.get(k).is_none())
}

fn check_preview(spec: &Value) -> Result<(), String> {
    let fields = spec.as_object().ok_or("Use a preview object")?;
    let number =
        |v: &Value, min: f64, max: f64| v.as_f64().is_some_and(|n| (min..=max).contains(&n));
    let valid = fields.iter().all(|(key, v)| match key.as_str() {
        "width" => v.as_u64().is_some_and(|n| (48..=1600).contains(&n)),
        "target" => v
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 128),
        "pixel_ratio" => number(v, 1.0, 3.0),
        "phone" => v.is_boolean(),
        "safe_area" => v
            .as_array()
            .is_some_and(|m| m.len() == 4 && m.iter().all(|n| number(n, 0.0, 2000.0))),
        "badge" => v.as_object().is_some_and(|b| {
            b.iter().all(|(k, n)| match k.as_str() {
                "width" | "height" => number(n, 1.0, 2000.0),
                "right" | "bottom" => number(n, 0.0, 2000.0),
                _ => false,
            }) && b.contains_key("width")
                && b.contains_key("height")
        }),
        _ => false,
    });
    let pixels =
        spec["width"].as_f64().unwrap_or_default() * spec["pixel_ratio"].as_f64().unwrap_or(1.0);
    if !valid || spec.get("width").is_none() || pixels > 2048.0 {
        return Err("Use a preview width of 48 to 1600 CSS pixels, at most 2048 image pixels wide, with an optional target, pixel_ratio 1 to 3, badge {width,height,right,bottom}, safe_area [top,right,bottom,left] and phone".into());
    }
    Ok(())
}

// Rendering can be healthy in a background tab or a minimized window.
fn report_visibility(state: &mut Value) {
    let window = &state["window"];
    let (Some(minimized), Some(shown), Some(active)) = (
        window["minimized"].as_bool(),
        window["visible"].as_bool(),
        window["active"].as_bool(),
    ) else {
        return;
    };
    if let Some(health) = state["health"].as_object_mut() {
        health.insert("minimized".into(), json!(minimized));
        health.insert("visible".into(), json!(active && shown && !minimized));
    }
}

fn valid_mark(mark: &Value) -> bool {
    mark.as_object()
        .is_some_and(|obj| obj.keys().all(|k| matches!(k.as_str(), "label" | "points")))
        && mark
            .get("label")
            .is_none_or(|v| v.as_str().is_some_and(|s| s.chars().count() <= 100))
        && mark["points"].as_array().is_some_and(|points| {
            (1..=128).contains(&points.len())
                && points.iter().all(|p| {
                    p.as_array().is_some_and(|xy| {
                        xy.len() == 2
                            && xy
                                .iter()
                                .all(|n| n.as_f64().is_some_and(|n| (0.0..=100.0).contains(&n)))
                    })
                })
        })
}

impl Job<'_> {
    pub(super) fn canvas(&mut self, args: &Value) -> ResultValue {
        validate(args)?;
        // A listener must not mark the agent busy or redraw the tab strip.
        if args["recent"] == true {
            return self.send(Op::CanvasLibrary(None));
        }
        if self.tab.is_some() && read_only(args) {
            let mut state = self.update_canvas(args, None, &Value::Null)?;
            report_visibility(&mut state);
            return Ok(state);
        }
        let mut saved = if let Some(key) = args["restore"].as_str() {
            self.send(Op::CanvasLibrary(Some(key.to_owned())))?
        } else {
            Value::Null
        };
        if self.tab.is_none() {
            if self.who.label.is_empty() {
                self.who.label = "Canvas".into();
            }
            let opened = self.send(Op::Open {
                url: URL.into(),
                activate: args["activate"] == true,
                muted: true,
                private: true,
                unblock: None,
                canvas: Some(Box::new(
                    json!({"display":args["display"],"restore":args["restore"],
                    "previous_tab":saved["previous_tab"],"window":saved["window"]}),
                )),
            })?;
            self.tab = opened["tab"].as_u64();
            if opened["existing"] == true {
                saved = Value::Null;
            }
        }
        let start = self.send(Op::Begin("canvas".into()))?;
        self.generation = start["generation"].as_u64();
        let mut reply = self.update_canvas(args, Some(&start), &saved["snapshot"]);
        let end = self.send(Op::End)?;
        if let (Ok(state), Some(window)) = (&mut reply, end.get("window")) {
            state["window"] = window.clone();
            report_visibility(state);
        }
        reply.map_err(|e| format!("Canvas tab {}: {e}", start["tab"]))
    }

    fn update_canvas(&self, args: &Value, start: Option<&Value>, saved: &Value) -> ResultValue {
        if start.is_some_and(|s| s["loaded"] != true || s["loading"] == true) {
            self.ready(args)?;
        }
        // Never send the session or agent identity to the page. A navigated-away
        // tab must fail even if the UI has not yet received its address change.
        let request = json!({
            "saved":saved, "title":args["title"], "html":args["html"], "patch":args["patch"],
            "after":args["after"], "wait":args["wait_ms"], "marks":args["marks"],
            "choose":args["choose"]
        });
        let expression = format!(
            "location.href === {} && window.__tachyonCanvas?.(JSON.parse({}))",
            json!(URL),
            json!(request.to_string())
        );
        let mut value = if start.is_none() {
            Self::eval_result(self.send(Op::CanvasRead(expression))?)?
        } else {
            self.eval(&expression)?
        };
        if !value.is_object() {
            return Err("Canvas unavailable. Open a new one with title and html.".into());
        }
        value["tab"] = json!(self.tab);
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::agent::{call, catalog, Command};
    use crate::mcp::{Call, Dispatcher};
    use std::sync::Arc;

    #[test]
    fn rejects_invalid_requests_before_opening_or_touching_any_tab() {
        let dispatch: Dispatcher = Arc::new(|_| panic!("unexpected browser operation"));
        for args in [
            json!({"html":"hello"}),
            json!({"tab":1, "html":"a", "patch":{"price":"42"}}),
            json!({"tab":1, "patch":{"value":true}}),
            json!({"tab":1, "patch":{}}),
            json!({"tab":1, "wait_ms":60001}),
            json!({"tab":1,"wait_ms":150,"marks":[]}),
            json!({"title":"Sketch","marks":[{"points":[]}]}),
            json!({"title":"Sketch","marks":[{"points":[[12,101]]}]}),
            json!({"title":"Sketch","marks":[{"points":[[12,13,14]]}]}),
            json!({"title":"Sketch","marks":[{"points":[[12,13]],"label":3}]}),
            json!({"tab":1, "activate":true}),
            json!({"tab":1, "html":"hello", "wait_ms":10}),
            json!({"tab":1, "preview":{"width":20}}),
            json!({"tab":1, "preview":{"width":1000,"pixel_ratio":3}}),
            json!({"tab":1, "preview":{"width":168,"badge":{"width":30}}}),
            json!({"tab":1, "preview":{"width":168,"safe_area":[1,2,3]}}),
            json!({"tab":1, "preview":{"width":168,"zoom":2}}),
            json!({"tab":1, "preview":{"target":"cover"}}),
            json!({"tab":1, "preview":true}),
            json!({"title":"Sketch", "preview":{"width":168}}),
            json!({"tab":1, "patch":{"a":"b"}, "preview":{"width":168}}),
            json!({"tab":1, "choose":" "}),
            json!({"tab":1, "choose":"A", "patch":{"a":"b"}}),
            json!({"title":"Sketch", "choose":"A"}),
            json!({"tab":1, "choose":"A", "wait_ms":100}),
            json!({"tab":1, "choose":"A", "crop":true}),
        ] {
            assert!(call(
                "canvas",
                &args,
                &json!({"tachyon/session":"one"}),
                &dispatch
            )
            .is_err());
        }
        assert!(!catalog::batchable("canvas"));
        for good in [
            json!({"tab":1,"preview":{"width":168,"target":"cover","pixel_ratio":2.5,
                "badge":{"width":34,"height":18,"right":4},"safe_area":[0,0,8,8],"phone":false}}),
            json!({"tab":1,"after":3,"wait_ms":500,"crop":true,"preview":{"width":390}}),
            json!({"tab":1,"choose":"Branch 3","after":2}),
        ] {
            assert!(catalog::validate("canvas", &good).is_ok() && validate(&good).is_ok());
        }
    }

    #[test]
    fn a_choice_is_an_update_checked_when_it_is_made() {
        let dispatch: Dispatcher = Arc::new(|request| {
            let Call::Agent(Command { op, generation, .. }) = request else {
                panic!()
            };
            match op {
                Op::Begin(action) => {
                    assert_eq!(action, "canvas");
                    Ok(json!({"loaded":true,"generation":4}))
                }
                Op::End => Ok(json!({})),
                Op::Cdp(_, args) => {
                    assert_eq!(generation, Some(4));
                    let expression = args["expression"].as_str().unwrap();
                    assert!(
                        expression.contains("Branch 3") && expression.starts_with("location.href")
                    );
                    Ok(
                        json!({"result":{"value":{"revision":2,"chosen":{"label":"Branch 3","selected":true}}}}),
                    )
                }
                _ => panic!("a choice must not use the unchecked read"),
            }
        });
        let args = json!({"session":"one","tab":7,"choose":"Branch 3"});
        let reply = call("canvas", &args, &Value::Null, &dispatch).unwrap();
        assert!(reply.to_string().contains("selected"));
    }

    #[test]
    fn opens_private_in_background_and_routes_content_only_to_the_new_tab() {
        let dispatch: Dispatcher = Arc::new(|request| {
            let Call::Agent(Command { tab, op, .. }) = request else {
                panic!()
            };
            if let Op::Open {
                url,
                private,
                muted,
                activate,
                canvas,
                ..
            } = op
            {
                assert!(private && muted && canvas.is_some() && !activate);
                assert_eq!(url, URL);
                return Ok(json!({"tab":7}));
            }
            assert_eq!(tab, Some(7));
            match op {
                Op::Begin(_) | Op::End => Ok(json!({"loaded":true,"generation":1})),
                Op::Cdp(method, args) => {
                    assert_eq!(method, "Runtime.evaluate");
                    let expression = args["expression"].as_str().unwrap();
                    assert!(expression.contains("price"));
                    assert!(!expression.contains("test-session"));
                    Ok(json!({"result":{"value":{"revision":1}}}))
                }
                _ => panic!(),
            }
        });
        let args =
            json!({"session":"test-session","title":"Parts","html":"<div id='price'>42</div>"});
        let reply = call("canvas", &args, &Value::Null, &dispatch).unwrap();
        let state: Value =
            serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(state, json!({"tab":7,"revision":1}));
    }

    #[test]
    fn failed_canvas_read_never_returns_empty_events_or_advances_cursor() {
        use std::sync::Mutex;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let attempt = Arc::new(Mutex::new(0usize));
        let counter = attempt.clone();
        let dispatch: Dispatcher = Arc::new(move |request| {
            let Call::Agent(Command { tab, op, .. }) = request else {
                panic!()
            };
            let Op::CanvasRead(expression) = op else {
                panic!("read-only canvas poll must not open, begin, or end a draft: {op:?}");
            };
            sink.lock().unwrap().push((tab, expression.clone()));
            match tab {
                Some(7) => {
                    let mut n = counter.lock().unwrap();
                    *n += 1;
                    if *n == 1 {
                        Err("Browser response channel closed before replying".into())
                    } else {
                        assert!(expression.contains(r#"\"after\":3"#));
                        Ok(json!({
                            "result": {"value": {
                                "revision": 2,
                                "cursor": 4,
                                "events": [{"id": 4, "name": "pick", "value": "A"}]
                            }}
                        }))
                    }
                }
                Some(8) => {
                    assert!(expression.contains(r#"\"after\":1"#));
                    Ok(json!({
                        "result": {"value": {
                            "revision": 5,
                            "cursor": 2,
                            "events": [{"id": 2, "name": "pick", "value": "B"}]
                        }}
                    }))
                }
                _ => panic!("unexpected tab {tab:?}"),
            }
        });

        let err = call(
            "canvas",
            &json!({"session":"s1","tab":7,"after":3,"wait_ms":42000}),
            &Value::Null,
            &dispatch,
        )
        .unwrap_err();
        assert_eq!(err, "Browser response channel closed before replying");

        // The other Canvas tab keeps its independent cursor and event stream.
        let other = call(
            "canvas",
            &json!({"session":"s1","tab":8,"after":1,"wait_ms":42000}),
            &Value::Null,
            &dispatch,
        )
        .unwrap();
        let other_state: Value =
            serde_json::from_str(other["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(other_state["tab"], 8);
        assert_eq!(other_state["cursor"], 2);
        assert_eq!(
            other_state["events"],
            json!([{"id":2,"name":"pick","value":"B"}])
        );

        // Retrying tab 7 with the same cursor receives event 4 without duplicates or drafts.
        let retry = call(
            "canvas",
            &json!({"session":"s1","tab":7,"after":3,"wait_ms":42000}),
            &Value::Null,
            &dispatch,
        )
        .unwrap();
        let retry_state: Value =
            serde_json::from_str(retry["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(retry_state["tab"], 7);
        assert_eq!(retry_state["cursor"], 4);
        assert_eq!(
            retry_state["events"],
            json!([{"id":4,"name":"pick","value":"A"}])
        );
        assert_eq!(seen.lock().unwrap().len(), 3);
    }
}
