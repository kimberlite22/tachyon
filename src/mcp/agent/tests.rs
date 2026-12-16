use super::*;
use std::sync::{Arc, Mutex};

#[test]
fn catalog_matches_dispatch_and_validates_every_step_before_input() {
    let tools = tools();
    let mut names = std::collections::HashSet::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        assert!(known(name) && names.insert(name));
        for key in tool["inputSchema"]["required"].as_array().unwrap() {
            assert!(tool["inputSchema"]["properties"][key.as_str().unwrap()].is_object());
        }
    }
    let dispatch: Dispatcher = Arc::new(|c| match c {
        Call::Agent(Command {
            op: Op::Begin(_) | Op::End,
            ..
        }) => Ok(json!({"generation":0})),
        _ => panic!("invalid batch touched the page"),
    });
    let args = json!({"session":"a","tab":9,"actions":[{"action":"click","selector":"button"},{"action":"go"}]});
    let r = call("perform", &args, &Value::Null, &dispatch).unwrap();
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("Step 2"));
    assert!(call("cleanup", &json!({}), &Value::Null, &dispatch).is_err());
}

#[test]
fn batch_uses_one_tab_stops_on_failure_and_reports_human_activity() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let dispatch: Dispatcher = Arc::new(move |c| {
        let Call::Agent(cmd) = c else { panic!() };
        assert_eq!(cmd.tab, Some(8));
        assert_eq!(cmd.who.session, "session-1");
        record.lock().unwrap().push(cmd.op.clone());
        match cmd.op {
            Op::Cdp(_, _) => Err("page closed".into()),
            _ => Ok(json!({"important":true,"generation":0})),
        }
    });
    let args = json!({"tab":8,"actions":[{"action":"mute","muted":true},{"action":"press","key":"Enter"},{"action":"mute","muted":false}]});
    let r = call(
        "perform",
        &args,
        &json!({"tachyon/session":"session-1"}),
        &dispatch,
    )
    .unwrap();
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("Tim interacted"));
    assert!(r.to_string().contains("Step 2"));
    let seen = seen.lock().unwrap();
    assert!(matches!(
        seen.as_slice(),
        [Op::Begin(_), Op::Mute(true), Op::Cdp(..), Op::End]
    ));
}

#[test]
fn label_renames_or_clears_the_group_without_touching_a_tab() {
    let dispatch: Dispatcher = Arc::new(|c| match c {
        Call::Agent(Command {
            who,
            tab: None,
            op: Op::Label,
            ..
        }) => Ok(json!({ "label": who.label })),
        _ => panic!("label touched a tab"),
    });
    let meta = json!({"tachyon/session":"session-1"});
    let r = call(
        "label",
        &json!({"label":" Switch card\n to Revolut "}),
        &meta,
        &dispatch,
    )
    .unwrap();
    assert!(r.to_string().contains("Switch card to Revolut"));
    let r = call("label", &json!({"label":""}), &meta, &dispatch).unwrap();
    assert!(r.to_string().contains(r#"\"label\":\"\""#));
    assert!(call("label", &json!({}), &meta, &dispatch).is_err());
    assert!(!catalog::batchable("label"));
}

#[test]
fn request_summaries_do_not_include_headers_or_bodies() {
    let v=diagnostic("Network.requestWillBeSent",br#"{"requestId":"5","request":{"method":"POST","url":"https://example.com","headers":{"Authorization":"secret"},"postData":"secret"}}"#).unwrap();
    assert_eq!(v["id"], "5");
    assert!(!v.to_string().contains("secret"));
}
