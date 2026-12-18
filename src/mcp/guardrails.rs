//! Limits Tachyon puts on agents, and each agent's switch to turn one off for its own session.
//! A switch-off lasts until Tachyon restarts, is logged with the agent's reason and shows in
//! browser_status, so Tim and other agents can see it.

use super::agent::Identity;
use crate::logging::log;
use serde_json::{json, Value};
use std::sync::Mutex;

pub struct Guardrail {
    pub id: &'static str,
    what: &'static str,
    why: &'static str,
}

pub const SITE_SPACING: &str = "site_spacing";
pub const CHALLENGE_PAGES: &str = "challenge_pages";
pub const SENSITIVE_SCROLL: &str = "sensitive_scroll";
pub const DEVTOOLS_SCOPE: &str = "devtools_scope";

pub const ALL: &[Guardrail] = &[
    Guardrail {
        id: SITE_SPACING,
        what: "Agent page loads to one site go one at a time, at least agent_interval_ms apart (agent_sensitive_interval_ms on Google Search, YouTube and TikTok; defaults 1000 and 3000). A load that would wait longer than agent_max_wait_ms (5000) returns paced. Popups from agent pages follow the same spacing.",
        why: "Agents share the user's internet address and logins, so bursts can make a site show captchas to the user too.",
    },
    Guardrail {
        id: CHALLENGE_PAGES,
        what: "A page showing a captcha, bot check, Google's unusual traffic page, HTTP 429 or a cookie consent wall comes back as status challenge instead of its content.",
        why: "Those pages are for a person to answer; the user can do it in the tab.",
    },
    Guardrail {
        id: SENSITIVE_SCROLL,
        what: "No automated scrolling on Google Search, YouTube and TikTok: scroll returns scroll_refused, clicks don't scroll their target into view, and images reports only what is on screen.",
        why: "Added with site spacing to lower the chance of bot checks on those sites.",
    },
    Guardrail {
        id: DEVTOOLS_SCOPE,
        what: "The devtools tool refuses Target.* and Browser.* methods.",
        why: "Those reach other tabs, including the user's and other agents', and the whole browser.",
    },
];

struct Off {
    session: String,
    name: String,
    id: &'static str,
    reason: String,
}

static OFF: Mutex<Vec<Off>> = Mutex::new(Vec::new());

fn off_list() -> std::sync::MutexGuard<'static, Vec<Off>> {
    OFF.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether this agent session switched the guardrail off.
pub fn is_off(session: &str, id: &str) -> bool {
    off_list()
        .iter()
        .any(|o| o.id == id && o.session == session)
}

fn find(id: &str) -> Result<&'static Guardrail, String> {
    ALL.iter().find(|g| g.id == id).ok_or_else(|| {
        let ids: Vec<_> = ALL.iter().map(|g| g.id).collect();
        format!("Unknown guardrail {id}; use one of {}", ids.join(", "))
    })
}

fn ids(args: &Value, key: &str) -> Result<Vec<&'static str>, String> {
    match &args[key] {
        Value::Null => Ok(Vec::new()),
        Value::String(id) => Ok(vec![find(id)?.id]),
        Value::Array(list) => list
            .iter()
            .map(|v| find(v.as_str().unwrap_or_default()).map(|g| g.id))
            .collect(),
        _ => Err(format!("{key} takes guardrail IDs")),
    }
}

/// The `guardrails` tool: list them, or switch some off or back on for this session.
pub fn call(who: &Identity, args: &Value) -> Result<Value, String> {
    let off = ids(args, "off")?;
    let on = ids(args, "on")?;
    let reason = args["reason"].as_str().unwrap_or_default().trim();
    if !off.is_empty() && reason.is_empty() {
        return Err("Give a reason for switching a guardrail off; it is logged".into());
    }
    {
        let mut list = off_list();
        for id in on {
            let before = list.len();
            list.retain(|o| !(o.id == id && o.session == who.session));
            if list.len() < before {
                log!("{} switched the {id} guardrail back on", who.name);
            }
        }
        for id in off {
            if !list.iter().any(|o| o.id == id && o.session == who.session) {
                log!("{} switched the {id} guardrail off: {reason}", who.name);
                list.push(Off {
                    session: who.session.clone(),
                    name: who.name.clone(),
                    id,
                    reason: reason.into(),
                });
            }
        }
    }
    Ok(report(&who.session))
}

fn report(session: &str) -> Value {
    let rows: Vec<Value> = ALL
        .iter()
        .map(|g| json!({"id":g.id,"what":g.what,"why":g.why,"off":is_off(session, g.id)}))
        .collect();
    json!({"guardrails":rows,
        "note":"Switches apply to this session until Tachyon restarts. Every switch-off is logged with its reason and listed in browser_status."})
}

/// Every switch-off by any agent, for browser_status.
pub fn status() -> Value {
    off_list()
        .iter()
        .map(|o| json!({"agent":o.name,"guardrail":o.id,"reason":o.reason}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_off_needs_a_reason_and_stays_in_its_session() {
        let one = Identity::new("guardrail-test-one", "Codex", "");
        let two = Identity::new("guardrail-test-two", "Claude", "");
        assert!(call(&one, &json!({"off":[SITE_SPACING]})).is_err());
        assert!(call(&one, &json!({"off":"nonsense","reason":"x"})).is_err());
        let listed = call(
            &one,
            &json!({"off":[SITE_SPACING],"reason":"bulk check of my own site"}),
        )
        .unwrap();
        assert!(listed["guardrails"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["id"] == SITE_SPACING && g["off"] == true));
        assert!(is_off(&one.session, SITE_SPACING));
        assert!(!is_off(&two.session, SITE_SPACING));
        assert!(status()
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["agent"] == "Codex" && o["reason"] == "bulk check of my own site"));
        call(&one, &json!({"on":SITE_SPACING})).unwrap();
        assert!(!is_off(&one.session, SITE_SPACING));
    }
}
