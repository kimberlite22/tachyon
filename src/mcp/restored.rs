//! An agent whose tabs came back after Tachyon restarted hears so once, on its next tool
//! result, whatever bridge or client it reconnects with. The notice names each tab's old and
//! new ID, so the agent never has to guess which of its tabs is which.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// The field a tool result carries the notice in. Bridges add their own `browser_restart`
/// line unless they find this one.
pub const KEY: &str = "browser_restarted";

struct Restored {
    at: Instant,
    /// Each agent session's tabs that came back, as (old ID, new ID).
    sessions: HashMap<String, Vec<(u64, u64)>>,
}

// Set once at startup, emptied as agents call. Holds nothing for a start without agent tabs.
static RESTORED: Mutex<Option<Restored>> = Mutex::new(None);

pub fn record(sessions: HashMap<String, Vec<(u64, u64)>>) {
    if sessions.is_empty() {
        return;
    }
    if let Ok(mut restored) = RESTORED.lock() {
        restored
            .get_or_insert_with(|| Restored {
                at: Instant::now(),
                sessions: HashMap::new(),
            })
            .sessions
            .extend(sessions);
    }
}

/// The notice for `session`, the first time it asks.
pub fn take(session: &str) -> Option<Value> {
    let mut guard = RESTORED.lock().ok()?;
    let restored = guard.as_mut()?;
    let tabs = restored.sessions.remove(session)?;
    let ago = crate::storage::relative_time(0, restored.at.elapsed().as_secs());
    if restored.sessions.is_empty() {
        *guard = None;
    }
    Some(json!({
        "message": format!("Tachyon restarted {ago}. Your tabs came back where they were, not loaded yet, under new IDs. Use the new IDs and take a fresh snapshot before continuing. Anything you were doing in them stopped; check it before trying again."),
        "tabs": tabs
            .iter()
            .map(|(old, new)| json!({"previous_tab": old, "tab": new}))
            .collect::<Vec<_>>(),
    }))
}

/// Adds the notice to a tool result: into its leading JSON block, as bridges do, or else as a
/// block of its own, so image and page text blocks keep their place.
pub fn annotate(result: &mut Value, notice: Value, raw: bool) {
    let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    let status = content
        .first()
        .filter(|block| !raw && block["type"] == "text")
        .and_then(|block| block["text"].as_str())
        .filter(|text| text.starts_with('{'))
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object);
    if let Some(mut status) = status {
        status[KEY] = notice;
        content[0]["text"] = json!(status.to_string());
    } else {
        content.push(json!({"type":"text","text":json!({KEY: notice}).to_string()}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_agent_hears_once_which_tabs_came_back_as_which() {
        record(HashMap::from([
            ("notice-one".to_owned(), vec![(44, 900), (45, 901)]),
            ("notice-two".to_owned(), vec![(46, 902)]),
        ]));
        assert!(take("notice-other").is_none());
        let notice = take("notice-one").unwrap();
        assert_eq!(
            notice["tabs"],
            json!([{"previous_tab":44,"tab":900},{"previous_tab":45,"tab":901}])
        );
        let message = notice["message"].as_str().unwrap();
        assert!(message.starts_with("Tachyon restarted ") && message.contains("new IDs"));
        assert!(take("notice-one").is_none(), "only once");
        assert!(take("notice-two").is_some());
        assert!(take("notice-two").is_none());
    }

    #[test]
    fn the_notice_joins_the_leading_status_or_follows_the_blocks() {
        let notice = json!({"tabs":[]});
        let mut status = json!({"content":[{"type":"text","text":"{\"tab\":7}"},
            {"type":"image","data":"","mimeType":"image/png"}]});
        annotate(&mut status, notice.clone(), false);
        let first: Value =
            serde_json::from_str(status["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(first, json!({"tab":7, KEY: notice}));
        assert_eq!(status["content"].as_array().unwrap().len(), 2);

        // Plain text, and raw page text even when it looks like JSON, stay as they are.
        for (text, raw) in [("Tab 3 not found", false), ("{\"page\":1}", true)] {
            let mut reply = json!({"content":[{"type":"text","text":text}]});
            annotate(&mut reply, notice.clone(), raw);
            assert_eq!(reply["content"][0]["text"], text);
            let added: Value =
                serde_json::from_str(reply["content"][1]["text"].as_str().unwrap()).unwrap();
            assert_eq!(added, json!({KEY: notice}));
        }
    }
}
