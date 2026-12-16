//! A canvas lives in one private tab. Its shell owns the controls and feedback queue.
//! Only the sandboxed child receives the agent's document.
use super::{Job, Op, ResultValue};
use crate::theme::ThemeConfig;
use serde_json::{json, Value};

// An initial about:blank can lack a SiteInstance site when Chromium creates
// the sandboxed srcdoc frame. Commit a real, local document before mounting.
pub(crate) const URL: &str = "data:text/html,%3C!doctype%20html%3E#tachyon-canvas";

pub(crate) fn shell(theme: &ThemeConfig) -> String {
    format!(
        "({})({}, {}, {})",
        include_str!("canvas.js"),
        json!(URL),
        json!(include_str!("canvas.html")),
        json!({
            "surface":theme.surface, "field":theme.field, "hover":theme.field_hover,
            "text":theme.text, "icon":theme.icon, "border":theme.border,
            "purple":theme.agent_accent, "badge":theme.agent_badge_bg,
            "badgeText":theme.agent_badge_fg, "danger":theme.danger,
        })
    )
}

fn validate(args: &Value) -> Result<(), String> {
    let creating = args.get("tab").is_none();
    let html = args.get("html").and_then(Value::as_str);
    let patch = args.get("patch").and_then(Value::as_object);
    let title = args.get("title").and_then(Value::as_str);
    if creating && (title.is_none() || html.is_none()) {
        return Err("Supply title and html to open a canvas, or tab to update one".into());
    }
    if !creating && (args.get("activate").is_some() || args.get("label").is_some()) {
        return Err("Use activate and label only when opening a canvas".into());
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
    if let Some(ms) = args["wait_ms"].as_u64() {
        if ms > 8000 || title.is_some() || html.is_some() || patch.is_some() {
            return Err("Use wait_ms up to 8000 only when reading a canvas".into());
        }
    }
    Ok(())
}

impl Job<'_> {
    pub(super) fn canvas(&mut self, args: &Value) -> ResultValue {
        validate(args)?;
        if self.tab.is_none() {
            if self.who.label.is_empty() {
                self.who.label = "Canvas".into();
            }
            let opened = self.send(Op::Open {
                url: URL.into(),
                activate: args["activate"] == true,
                muted: true,
                private: true,
                canvas: true,
            })?;
            self.tab = opened["tab"].as_u64();
        }
        let start = self.send(Op::Begin("canvas".into()))?;
        self.generation = start["generation"].as_u64();
        let reply = self.update_canvas(args, &start);
        self.send(Op::End)?;
        let mut reply = reply.map_err(|e| format!("Canvas tab {}: {e}", start["tab"]))?;
        reply["tab"] = json!(self.tab);
        Ok(reply)
    }

    fn update_canvas(&self, args: &Value, start: &Value) -> ResultValue {
        if start["loaded"] != true || start["loading"] == true {
            self.ready(args)?;
        }
        // Never send the session or agent identity to the page. A navigated-away
        // tab must fail even if the UI has not yet received its address change.
        let request = json!({
            "title":args["title"], "html":args["html"], "patch":args["patch"],
            "after":args["after"], "wait":args["wait_ms"]
        });
        let value = self.eval(&format!(
            "location.href === {} && window.__tachyonCanvas?.(JSON.parse({}))",
            json!(URL),
            json!(request.to_string())
        ))?;
        if !value.is_object() {
            return Err("Canvas unavailable. Open a new one with title and html.".into());
        }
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
            json!({"tab":1, "wait_ms":8001}),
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
                assert!(private && muted && canvas && !activate);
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
