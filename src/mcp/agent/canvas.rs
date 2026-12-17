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
    ["title", "html", "patch", "marks"]
        .iter()
        .all(|k| args.get(k).is_none())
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
            "after":args["after"], "wait":args["wait_ms"], "marks":args["marks"]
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
    fn ready_canvases_can_be_hidden_without_a_connection_failure() {
        for (minimized, shown, active, visible) in [
            (true, true, true, false),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, true),
        ] {
            let mut state = json!({"health":{"ready":true},
                "window":{"minimized":minimized,"visible":shown,"active":active}});
            report_visibility(&mut state);
            assert_eq!(
                state["health"],
                json!({"ready":true,"minimized":minimized,"visible":visible})
            );
        }
        let mut unknown = json!({"health":{"ready":false},"window":{}});
        report_visibility(&mut unknown);
        assert_eq!(unknown["health"], json!({"ready":false}));
    }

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
}
