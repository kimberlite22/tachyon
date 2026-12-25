//! Limits Tachyon puts on agents, and each agent's switch to turn one off for its own session.
//! A switch-off lasts until Tachyon restarts, is logged with the agent's reason and shows in
//! browser_status, so the user and other agents can see it.

use super::agent::Identity;
use crate::logging::log;
use serde_json::{json, Value};
use std::sync::Mutex;

pub struct Guardrail {
    pub id: &'static str,
    what: &'static str,
    why: &'static str,
}

pub const DEVTOOLS_SCOPE: &str = "devtools_scope";
pub const AUTOFILL_PROTECTED: &str = "autofill_protected";

pub const ALL: &[Guardrail] = &[
    Guardrail {
        id: DEVTOOLS_SCOPE,
        what: "The devtools tool refuses Target.* and Browser.* methods.",
        why: "Those reach other tabs, including the user's and other agents', and the whole browser.",
    },
    Guardrail {
        id: AUTOFILL_PROTECTED,
        what: "Protected autofill entries ask the user for approval before agents read, fill, edit, or delete them.",
        why: "Protected entries include payment methods and credentials marked protected by the user.",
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
        return Err("Switching a guardrail off needs a reason, which is logged.".into());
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
        assert!(call(&one, &json!({"off":[DEVTOOLS_SCOPE]})).is_err());
        assert!(call(&one, &json!({"off":"nonsense","reason":"x"})).is_err());
        let listed = call(
            &one,
            &json!({"off":[DEVTOOLS_SCOPE],"reason":"inspect browser target list"}),
        )
        .unwrap();
        assert!(listed["guardrails"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["id"] == DEVTOOLS_SCOPE && g["off"] == true));
        assert!(is_off(&one.session, DEVTOOLS_SCOPE));
        assert!(!is_off(&two.session, DEVTOOLS_SCOPE));
        assert!(status()
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["agent"] == "Codex" && o["reason"] == "inspect browser target list"));
        call(&one, &json!({"on":DEVTOOLS_SCOPE})).unwrap();
        assert!(!is_off(&one.session, DEVTOOLS_SCOPE));
    }
}
