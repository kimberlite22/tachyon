use crate::url_input::host_of;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Characters of a path kept for each request.
const PATH_LIMIT: usize = 240;

/// A web address without query or fragment, as the scheme, the authority and the path.
fn parts(raw: &str) -> Option<(&str, &str, &str)> {
    let raw = raw.split(['?', '#']).next()?;
    let (scheme, rest) = raw.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    Some((scheme, authority, path))
}

/// Two long paths can share their first characters, so say when [`url`] cut one.
pub(super) fn url_truncated(value: &Value) -> bool {
    value
        .as_str()
        .and_then(parts)
        .is_some_and(|(_, _, path)| path.chars().count() > PATH_LIMIT)
}

/// The script position of a DevTools call frame or exception, counted from 1 like an editor.
pub(super) fn place(frame: &Value) -> Option<String> {
    let line = frame["lineNumber"].as_u64()? + 1;
    let column = frame["columnNumber"].as_u64()? + 1;
    Some(format!("{}:{line}:{column}", url(&frame["url"])?))
}

// Remove query, fragment and credentials before the event enters the tab's buffer.
pub(crate) fn redact_url(raw: &str) -> Option<String> {
    let (scheme, authority, path) = parts(raw)?;
    let server = authority.rsplit('@').next()?;
    if server.is_empty() || server.len() > 260 || server.contains('\\') {
        return None;
    }
    Some(format!(
        "{scheme}://{server}{}",
        path.chars().take(PATH_LIMIT).collect::<String>()
    ))
}

pub(super) fn url(value: &Value) -> Option<String> {
    redact_url(value.as_str()?)
}

/// Why a page load went to this URL, where its host, path or query names it.
/// Read before the query is removed. Only parameter names are inspected.
pub(crate) fn navigation_reason(url: &str) -> Option<&'static str> {
    let lower = url.to_ascii_lowercase();
    let rest = lower.split_once("://")?.1.split('#').next()?;
    let (location, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = location.split_at(location.find('/').unwrap_or(location.len()));
    let label = host.rsplit('@').next()?.split('.').next()?;
    let segments: Vec<_> = path
        .split('/')
        .filter_map(|s| s.split('.').next().filter(|s| !s.is_empty()))
        .collect();
    if label.starts_with("consent")
        || path.contains("consent")
        || path.contains("gdpr")
        || segments.iter().any(|s| s.starts_with("cookie"))
    {
        return Some("consent");
    }
    const SIGN_IN: [&str; 12] = [
        "login",
        "log-in",
        "logon",
        "signin",
        "sign-in",
        "sign_in",
        "servicelogin",
        "auth",
        "oauth",
        "oauth2",
        "authorize",
        "sso",
    ];
    if matches!(label, "accounts" | "login" | "signin" | "auth" | "sso")
        || segments.iter().any(|s| SIGN_IN.contains(s))
    {
        return Some("sign-in");
    }
    let locale = |s: &str| {
        let b = s.as_bytes();
        b.len() == 5
            && matches!(b[2], b'-' | b'_')
            && b[..2].iter().chain(&b[3..]).all(u8::is_ascii_alphabetic)
    };
    let region_key = query
        .split('&')
        .filter_map(|pair| pair.split('=').next())
        .any(|key| matches!(key, "gl" | "region" | "country" | "locale" | "cc"));
    (region_key || segments.first().is_some_and(|s| *s == "intl" || locale(s))).then_some("region")
}

pub(super) fn response(r: &Value, document: bool) -> Value {
    let mut detail = json!({"status":r["status"],"url":url(&r["url"])});
    if url_truncated(&r["url"]) {
        detail["url_truncated"] = json!(true);
    }
    if document {
        detail["document"] = json!(true);
        if matches!(
            r["protocol"].as_str(),
            Some("h3" | "h2" | "http/1.1" | "http/1.0")
        ) {
            detail["protocol"] = r["protocol"].clone();
        }
        if detail["url"].as_str().and_then(host_of).as_deref() == Some("test.automatoes.dev") {
            let stage = r["headers"]
                .as_object()
                .and_then(|headers| {
                    headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("x-automatoes-stage"))
                })
                .and_then(|(_, v)| v.as_str())
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()));
            if let Some(sha) = stage {
                detail["stage"] = json!(sha);
            }
        }
    }
    detail
}

fn reason(row: &Value) -> String {
    if row["event"] == "Network.loadingFailed" {
        let error = row["detail"].as_str().unwrap_or_default();
        return match error.strip_prefix("net::ERR_") {
            Some(code)
                if !code.is_empty()
                    && code.len() <= 60
                    && code
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') =>
            {
                error.to_owned()
            }
            _ => "failed".into(),
        };
    }
    match row["detail"]["status"].as_u64() {
        Some(code @ 400..=599) => format!("HTTP {code}"),
        Some(_) => "response".into(),
        None => "pending".into(),
    }
}

pub(super) fn report(mut result: Value, args: &Value) -> Value {
    let Some(events) = result["events"].as_array_mut() else {
        return result;
    };
    let mut window = std::mem::take(events);
    let window_full = window.len() >= 150;
    let filter = args["host"].as_str();
    let summary = args["summary"] == true;
    let mut rows = Vec::new();
    if !summary && filter.is_none() {
        rows = std::mem::take(&mut window);
    }
    let mut requests: BTreeMap<&str, (String, &Value)> = BTreeMap::new();
    let mut documents = Vec::new();
    let mut unmatched = 0;
    for event in &window {
        let Some(id) = event["id"].as_str() else {
            continue;
        };
        let detail = &event["detail"];
        let host = match event["event"].as_str() {
            Some("Network.requestWillBeSent" | "Network.responseReceived") => {
                // Redirects can reuse an ID on a different host.
                requests.remove(id);
                detail["url"].as_str().and_then(host_of)
            }
            Some("Network.loadingFailed") => requests.remove(id).map(|(host, _)| host),
            _ => continue,
        };
        let Some(host) = host else {
            if event["event"] == "Network.loadingFailed" {
                unmatched += 1;
            }
            continue;
        };
        if filter.is_none_or(|f| host.eq_ignore_ascii_case(f)) {
            if !summary {
                rows.push(event.clone());
            } else if detail["document"] == true && event["event"] == "Network.responseReceived" {
                documents.push(json!({"host":host,"status":detail["status"],"protocol":detail["protocol"],"stage":detail["stage"]}));
            }
        }
        requests.insert(id, (host, event));
    }
    if summary {
        let mut counts = BTreeMap::new();
        for (host, event) in requests.into_values() {
            if filter.is_none_or(|f| host.eq_ignore_ascii_case(f)) {
                *counts.entry((host, reason(event))).or_insert(0) += 1;
            }
        }
        rows = counts
            .into_iter()
            .map(|((host, outcome), count)| json!({"host":host,"outcome":outcome,"count":count}))
            .collect();
        result.as_object_mut().unwrap().remove("events");
        // The newest five. The total covers the retained events, see window_full.
        result["documents_total"] = json!(documents.len());
        result["documents"] = json!(documents.into_iter().rev().take(5).collect::<Vec<_>>());
        if filter.is_none() {
            result["unmatched_failures"] = json!(unmatched);
        }
    }
    let total = rows.len();
    let start = args["offset"].as_u64().unwrap_or(0).min(total as u64) as usize;
    let count = args["limit"].as_u64().unwrap_or(30).min(150) as usize;
    let end = (start + count).min(total);
    result["total"] = json!(total);
    result["next"] = json!((end < total).then_some(end));
    result["window_full"] = json!(window_full);
    result[if summary { "requests" } else { "events" }] =
        Value::Array(rows.drain(start..end).collect());
    result
}

/// Remove credentials and query strings in prose, including V8 stack frames.
pub(super) fn clean(raw: &str) -> String {
    let mut rest = raw;
    let mut out = String::new();
    while let Some(i) = rest.find("://") {
        let start = rest[..i]
            .char_indices()
            .rfind(|(_, c)| !c.is_ascii_alphanumeric())
            .map_or(0, |(j, c)| j + c.len_utf8());
        let end = i
            + 3
            + rest[i + 3..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
                .unwrap_or(rest.len() - i - 3);
        out.push_str(&rest[..start]);
        out.push_str(&redact_url(&rest[start..end]).unwrap_or_else(|| "[redacted]".into()));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

pub(super) fn clean_fields(value: &mut Value) {
    match value {
        Value::String(s) if s.contains("://") => *s = clean(s),
        Value::Array(values) => values.iter_mut().for_each(clean_fields),
        Value::Object(fields) => {
            fields.values_mut().for_each(clean_fields);
            let names: Vec<_> = fields
                .keys()
                .filter(|s| s.contains("://"))
                .cloned()
                .collect();
            // Many signed variants of one path may occur in a response.
            // Continue numbering collisions instead of rescanning every key.
            let mut suffixes = BTreeMap::new();
            for name in names {
                let key = clean(&name);
                if key == name {
                    continue;
                }
                if let Some(value) = fields.remove(&name) {
                    let mut unique = key.clone();
                    let suffix = suffixes.entry(key.clone()).or_insert(2usize);
                    while fields.contains_key(&unique) {
                        unique = format!("{key} ({suffix})");
                        *suffix += 1;
                    }
                    fields.insert(unique, value);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::agent::{catalog, diagnostic};

    #[test]
    fn signed_address_after_unicode_keeps_the_intro() {
        let line = clean("Résumé…https://user:pw@example.org/app.js?token=secret#frag");
        assert_eq!(line, "Résumé…https://example.org/app.js");
    }

    #[test]
    fn signed_paths_with_parentheses_and_nested_keys_do_not_leak() {
        let mut fields = json!({
            "nested": [
                "Error at (https://a.test/clip(1).js?token=cannot-show:2:3)",
                "https://a.test/d'Art?sig=cannot-show",
                "https://a.test/a?token=first)and=cannot-show"
            ],
            "https://a.test/u?token=cannot-show": 1,
            "https://a.test/u?token=cannot-show-too": 2,
            "https://a.test/u": 3
        });
        clean_fields(&mut fields);
        assert!(!fields.to_string().contains("cannot-show"));
        assert_eq!(fields.as_object().unwrap().len(), 4);
        assert_eq!(fields["https://a.test/u"], 3);
    }

    fn event(kind: &str, v: Value) -> Value {
        diagnostic(kind, &serde_json::to_vec(&v).unwrap()).unwrap()
    }

    #[test]
    fn only_a_valid_test_revision_and_document_protocol_are_retained() {
        let mut reply = json!({"status":200,"protocol":"h3","url":"https://name:secret@test.automatoes.dev/pr/5/?token=secret#secret",
            "headers":{"X-Automatoes-Stage":"a".repeat(40),"Set-Cookie":"secret"}});
        let detail = response(&reply, true);
        assert_eq!(detail["stage"], "a".repeat(40));
        assert_eq!(detail["protocol"], "h3");
        assert_eq!(detail["url"], "https://test.automatoes.dev/pr/5/");
        assert!(!detail.to_string().contains("secret"));
        assert!(response(&reply, false).get("stage").is_none());
        reply["headers"]["X-Automatoes-Stage"] = json!("not a revision");
        assert!(response(&reply, true).get("stage").is_none());
        reply["url"] = json!("https://test.automatoes.dev.example.org");
        reply["headers"]["X-Automatoes-Stage"] = json!("b".repeat(40));
        assert!(response(&reply, true).get("stage").is_none());
        assert!(url(&json!("data:text/plain,private")).is_none());
    }

    #[test]
    fn summaries_match_failures_to_hosts_without_returning_paths_or_console_text() {
        let mut events = vec![json!({"event":"Log.entryAdded","detail":"private"})];
        for id in ["one", "two", "three"] {
            events.push(event(
                "Network.requestWillBeSent",
                json!({"requestId":id,"request":{"url":"https://a.org/private?token=hidden"}}),
            ));
            if id != "three" {
                events.push(event(
                    "Network.loadingFailed",
                    json!({"requestId":id,"errorText":"net::ERR_BLOCKED_BY_CLIENT"}),
                ));
            }
        }
        events.push(event(
            "Network.loadingFailed",
            json!({"requestId":"expired","errorText":"private"}),
        ));
        events.push(event("Network.responseReceived",json!({"requestId":"else","type":"Document","response":{"status":404,"url":"https://b.org/private","protocol":"h2"}})));
        let result = json!({"events":events,"enabled":true});
        let summary = report(result.clone(), &json!({"summary":true}));
        assert_eq!(summary["unmatched_failures"], 1);
        assert_eq!(
            summary["requests"],
            json!([
                {"host":"a.org","outcome":"net::ERR_BLOCKED_BY_CLIENT","count":2},
                {"host":"a.org","outcome":"pending","count":1},
                {"host":"b.org","outcome":"HTTP 404","count":1}
            ])
        );
        assert_eq!(summary["documents"][0]["protocol"], "h2");
        assert!(!summary.to_string().contains("private"));
        let only = report(result, &json!({"host":"A.org"}));
        assert_eq!(only["total"], 5);
        assert!(!only.to_string().contains("hidden"));
    }

    #[test]
    fn cut_details_are_counted_and_keep_a_clean_script_position() {
        let args: Vec<_> = (0..8).map(|i| json!({"value":i})).collect();
        let console = event(
            "Runtime.consoleAPICalled",
            json!({"type":"error","args":args,"stackTrace":{"callFrames":[
                {"url":"https://me:pw@a.org/app.js?token=secret","lineNumber":9,"columnNumber":4}]}}),
        );
        assert_eq!(console["arguments_omitted"], 2);
        assert_eq!(console["at"], "https://a.org/app.js:10:5");
        assert!(console.get("characters_omitted").is_none());
        assert!(!console.to_string().contains("secret"));
        let thrown = event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails":{"url":"https://a.org/b.js","lineNumber":0,"columnNumber":0,
                "exception":{"description":"x".repeat(600)}}}),
        );
        assert_eq!(thrown["characters_omitted"], 88);
        assert_eq!(thrown["at"], "https://a.org/b.js:1:1");
        let brief = event("Log.entryAdded", json!({"entry":{"text":"fine"}}));
        assert_eq!(
            brief,
            json!({"event":"Log.entryAdded","id":null,"detail":"fine"})
        );

        let long = format!("https://a.org/{}?key=secret", "p".repeat(300));
        let request = event(
            "Network.requestWillBeSent",
            json!({"requestId":"1","request":{"url":long}}),
        );
        assert_eq!(request["detail"]["url_truncated"], true);
        assert!(!request.to_string().contains("secret"));
        let responses: Vec<_> = (0..7)
            .map(|i| {
                event(
                    "Network.responseReceived",
                    json!({"requestId":i.to_string(),"type":"Document",
                    "response":{"status":200,"url":format!("https://a.org/{i}")}}),
                )
            })
            .collect();
        assert!(responses[0]["detail"].get("url_truncated").is_none());
        let summary = report(json!({"events":responses}), &json!({"summary":true}));
        assert_eq!(summary["documents"].as_array().unwrap().len(), 5);
        assert_eq!(summary["documents_total"], 7);
    }

    #[test]
    fn diagnostics_paginate_and_reject_bad_bounds_before_collection() {
        let rows = json!({"events":vec![json!({"event":"sample"}); 31]});
        let first = report(rows.clone(), &json!({}));
        assert_eq!(first["events"].as_array().unwrap().len(), 30);
        assert_eq!(first["next"], 30);
        let last = report(rows, &json!({"offset":30}));
        assert_eq!(last["events"].as_array().unwrap().len(), 1);
        assert!(last["next"].is_null());
        for bad in [
            json!({"host":"https://a.org"}),
            json!({"limit":151}),
            json!({"limit":0}),
        ] {
            assert!(catalog::validate_step("diagnostics", &bad).is_err());
        }
    }
}
