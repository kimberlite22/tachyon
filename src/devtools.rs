//! Docked DevTools use a second CEF child view pointed at Chromium's local debug server.
//!
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub fn browser_ws_url(port: u16) -> Option<String> {
    parse_browser_ws_url(&http_get(port, "/json/version").ok()?, port)
}

fn parse_browser_ws_url(body: &str, port: u16) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let ws = v["webSocketDebuggerUrl"].as_str()?;
    ws.starts_with(&format!("ws://127.0.0.1:{port}/devtools/browser/"))
        .then(|| ws.to_owned())
}

fn http_get(port: u16, path: &str) -> Result<String, String> {
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connection failed: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    // Chromium's DevTools HTTP server validates the Host header and rejects anything that is not
    // an IP address or "localhost"; it must also carry the port.
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("request failed: {e}"))?;

    // Read until the response is whole or the server closes the connection. A timeout after some
    // data has arrived is not fatal — keep whatever we got and try to parse it.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if response_complete(&raw) || raw.len() > 4 * 1024 * 1024 {
                    break;
                }
            }
            Err(_) if !raw.is_empty() => break,
            Err(e) => return Err(format!("read response failed: {e}")),
        }
    }
    let response = String::from_utf8_lossy(&raw).into_owned();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(&response);
    Ok(dechunk(body))
}

/// Whether `raw` holds a whole HTTP response. Chromium's DevTools server keeps the socket open
/// despite "Connection: close", so waiting for it to hang up froze the window for the whole read
/// timeout on every F12.
fn response_complete(raw: &[u8]) -> bool {
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
    let body = &raw[end + 4..];
    for line in head.lines() {
        if let Some(len) = line.strip_prefix("content-length:") {
            return len.trim().parse().is_ok_and(|n: usize| body.len() >= n);
        }
        if line.starts_with("transfer-encoding:") && line.contains("chunked") {
            return body.ends_with(b"0\r\n\r\n");
        }
    }
    false
}

/// Undoes `Transfer-Encoding: chunked` framing when the server used it.
fn dechunk(body: &str) -> String {
    let trimmed = body.trim_start();
    // A chunked body starts with a hex length line; a JSON list starts with '[' or '{'.
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        return body.to_string();
    }
    let mut out = String::new();
    let mut rest = trimmed;
    while let Some((len_line, after)) = rest.split_once("\r\n") {
        let Ok(len) = usize::from_str_radix(len_line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return body.to_string(); // not chunked after all
        };
        if len == 0 || after.len() < len {
            break;
        }
        out.push_str(&after[..len]);
        rest = after[len..].trim_start_matches("\r\n");
    }
    if out.is_empty() {
        body.to_string()
    } else {
        out
    }
}

/// The page target ID in a Target.getTargetInfo reply sent to that page itself.
pub fn page_target(reply: &serde_json::Value) -> Option<&str> {
    let info = &reply["targetInfo"];
    let id = info["targetId"].as_str()?;
    (info["type"] == "page" && !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(id)
}

/// Target.getTargetInfo is sent to the inspected browser itself. Multiple tabs
/// can have identical URLs, and the inspector must never attach to a different one.
pub fn frontend_url(port: u16, result: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(result).ok()?;
    let id = page_target(&v)?;
    Some(format!(
        "http://127.0.0.1:{port}/devtools/devtools_app.html?ws=127.0.0.1:{port}/devtools/page/{id}"
    ))
}

/// Seed only missing settings for the bundled DevTools frontend.
pub const FRONTEND_DEFAULTS_SCRIPT: &str = r#"(() => {
  const defaults = {
    'panel-selected-tab': '"network"',
    'network-log.preserve-log': 'true',
    'cache-disabled': 'true',
    'closeable-tabs': '{"welcome":false}',
  };
  for (const [key, value] of Object.entries(defaults)) {
    if (localStorage.getItem(key) === null) localStorage.setItem(key, value);
  }
})();"#;

/// The DevTools protocol events [`page_error`] reads.
pub const PAGE_ERROR_EVENTS: [&str; 3] = [
    "Runtime.exceptionThrown",
    "Runtime.consoleAPICalled",
    "Log.entryAdded",
];

/// One log line for what a page reported about itself over the DevTools protocol: an uncaught
/// exception, a console.error, or an error the browser logged for it (a failed request, a CSP
/// block). `None` for anything milder. Where the page says it broke is usually why it broke.
pub fn page_error(event: &str, params: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(params).ok()?;
    let (kind, message, at) = match event {
        "Runtime.exceptionThrown" => {
            let d = &v["exceptionDetails"];
            let message = d["exception"]["description"]
                .as_str()
                .or(d["text"].as_str())?;
            (
                "exception".to_string(),
                message.to_string(),
                location(d).or_else(|| location(&d["stackTrace"]["callFrames"][0])),
            )
        }
        "Runtime.consoleAPICalled" if v["type"] == "error" => {
            let args: Vec<String> = v["args"]
                .as_array()?
                .iter()
                .map(|a| {
                    a["value"]
                        .as_str()
                        .or(a["description"].as_str())
                        .map_or_else(|| a["value"].to_string(), String::from)
                })
                .collect();
            (
                "console.error".to_string(),
                args.join(" "),
                location(&v["stackTrace"]["callFrames"][0]),
            )
        }
        "Log.entryAdded" if v["entry"]["level"] == "error" => {
            let e = &v["entry"];
            (
                format!("{} error", e["source"].as_str().unwrap_or("browser")),
                e["text"].as_str()?.to_string(),
                location(e),
            )
        }
        _ => return None,
    };
    // A stack trace or a data: URL would swamp the log; the first line names the error.
    let first = message.lines().next().unwrap_or_default();
    let line = match at {
        Some(at) => format!("{kind}: {first} @ {at}"),
        None => format!("{kind}: {first}"),
    };
    Some(line.chars().take(400).collect())
}

/// `url:line:column` (1-based) of a CDP location, without the query string, which can hold tokens.
fn location(v: &serde_json::Value) -> Option<String> {
    let url = v["url"].as_str().filter(|u| !u.is_empty())?;
    let url = &url[..url.find(['?', '#']).unwrap_or(url.len())];
    Some(match v["lineNumber"].as_u64() {
        Some(line) => format!(
            "{url}:{}:{}",
            line + 1,
            v["columnNumber"].as_u64().unwrap_or(0) + 1
        ),
        None => url.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_errors_name_the_error_and_where_it_happened() {
        let exception = r#"{"exceptionDetails":{"text":"Uncaught","lineNumber":0,"columnNumber":41,
            "url":"https://cdn.oaistatic.com/app.js?v=1","exception":{"description":"TypeError: x is not a function\n    at f (app.js:1:42)"}}}"#;
        assert_eq!(
            page_error("Runtime.exceptionThrown", exception).unwrap(),
            "exception: TypeError: x is not a function @ https://cdn.oaistatic.com/app.js:1:42"
        );
        let console = r#"{"type":"error","args":[{"type":"string","value":"stream failed"},{"type":"number","value":429}],
            "stackTrace":{"callFrames":[{"url":"https://chatgpt.com/c.js","lineNumber":9,"columnNumber":0}]}}"#;
        assert_eq!(
            page_error("Runtime.consoleAPICalled", console).unwrap(),
            "console.error: stream failed 429 @ https://chatgpt.com/c.js:10:1"
        );
        let network = r#"{"entry":{"source":"network","level":"error","text":"Failed to load resource: net::ERR_CONNECTION_RESET",
            "url":"https://chatgpt.com/backend-api/conversation?token=secret"}}"#;
        assert_eq!(
            page_error("Log.entryAdded", network).unwrap(),
            "network error: Failed to load resource: net::ERR_CONNECTION_RESET @ https://chatgpt.com/backend-api/conversation"
        );
        // console.log and browser warnings are not errors; they would bury the ones that are.
        assert_eq!(
            page_error("Runtime.consoleAPICalled", r#"{"type":"log","args":[]}"#),
            None
        );
        assert_eq!(
            page_error(
                "Log.entryAdded",
                r#"{"entry":{"source":"violation","level":"warning","text":"x"}}"#
            ),
            None
        );
    }

    #[test]
    fn inspector_uses_the_selected_page_id_and_local_frontend() {
        let reply = r#"{"targetInfo":{"targetId":"AB12","type":"page","url":"https://example.com","devtoolsFrontendUrl":"https://example.org"}}"#;
        assert_eq!(frontend_url(51234, reply).unwrap(),
            "http://127.0.0.1:51234/devtools/devtools_app.html?ws=127.0.0.1:51234/devtools/page/AB12");
        assert!(frontend_url(51234, &reply.replace("AB12", "../other")).is_none());
        assert!(frontend_url(51234, &reply.replace("page", "service_worker")).is_none());
    }

    #[test]
    fn duplicate_urls_do_not_alias_targets() {
        let reply = r#"{"targetInfo":{"targetId":"AAA","type":"page","url":"about:blank"}}"#;
        assert_ne!(
            frontend_url(9222, reply),
            frontend_url(9222, &reply.replace("AAA", "BBB"))
        );
    }

    #[test]
    fn dechunks_a_chunked_body() {
        let chunked = "2\r\n[]\r\n0\r\n\r\n";
        assert_eq!(dechunk(chunked), "[]");
        assert_eq!(dechunk("[1]"), "[1]");
    }

    #[test]
    fn stops_reading_once_the_response_is_whole() {
        // The server never hangs up, so the declared length (or the last chunk) is the only end.
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n";
        assert!(!response_complete(b"HTTP/1.1 200 OK\r\nContent-Le"));
        assert!(!response_complete(head.as_bytes()));
        assert!(!response_complete(format!("{head}[").as_bytes()));
        assert!(response_complete(format!("{head}[]").as_bytes()));
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n";
        assert!(!response_complete(chunked.as_bytes()));
        assert!(response_complete(format!("{chunked}0\r\n\r\n").as_bytes()));
    }

    #[test]
    fn non_json_is_reported_not_silently_dropped() {
        assert!(frontend_url(9222, "Invalid target").is_none());
    }

    #[test]
    fn cdp_endpoint_must_be_local_to_the_running_browser() {
        let body = r#"{"webSocketDebuggerUrl":"ws://127.0.0.1:51899/devtools/browser/abc"}"#;
        assert!(parse_browser_ws_url(body, 51899).is_some());
        assert!(parse_browser_ws_url(body, 9222).is_none());
        assert!(parse_browser_ws_url(&body.replace("127.0.0.1", "example.com"), 51899).is_none());
    }
}
