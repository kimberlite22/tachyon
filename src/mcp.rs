//! An MCP server so an LLM can drive the browser.
//!
//! Speaks JSON-RPC 2.0 over HTTP POST, on localhost unless the user picks another address. The
//! request path carries a token generated at startup, so another program cannot drive the browser
//! by guessing the port.
//!
//! The HTTP side lives on its own thread; every tool call is handed to the UI thread through
//! `dispatch`, because Chromium may only be touched there.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) mod agent;
pub(crate) mod guardrails;
pub(crate) mod restored;
mod session;

/// What an LLM asked the browser to do. Executed on the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// Authenticated caller for operations that can also target personal tabs.
    As(agent::Identity, Box<Call>),
    ListTabs,
    NewTab(NewTab),
    /// Explicit close by the verified caller given by [`Call::As`].
    CloseTab {
        tab: u64,
        force: bool,
    },
    CloseAgentTabs {
        owner: agent::Identity,
        group: Option<String>,
    },
    ActivateTab {
        tab: u64,
    },
    Navigate {
        tab: Option<u64>,
        url: String,
    },
    Back {
        tab: Option<u64>,
    },
    Forward {
        tab: Option<u64>,
    },
    Reload {
        tab: Option<u64>,
        bypass_cache: bool,
    },
    PageText {
        tab: Option<u64>,
    },
    PageHtml {
        tab: Option<u64>,
    },
    ExecuteJs {
        tab: Option<u64>,
        script: String,
    },
    Screenshot {
        tab: Option<u64>,
    },
    CdpInfo,
    Agent(agent::Command),
}

/// Legacy agent tabs carry an owner even when the caller provides no group or label.
#[derive(Clone, Debug, PartialEq)]
pub struct NewTab {
    pub owner: agent::Identity,
    pub url: Option<String>,
    pub activate: bool,
    pub group: Option<String>,
}

fn legacy_tabs(owner: agent::Identity, args: &Value, open: bool) -> Call {
    // A group is only a subdivision of the verified owner's tabs. Its name
    // cannot select or rename the native group or another client's group.
    let group = args["group"]
        .as_str()
        .filter(|g| !g.is_empty())
        .map(|g| format!("legacy:{}:{g}", owner.session));
    if open {
        Call::NewTab(NewTab {
            owner,
            url: args["url"].as_str().map(str::to_string),
            activate: args["activate"].as_bool().unwrap_or(false),
            group,
        })
    } else {
        Call::CloseAgentTabs { owner, group }
    }
}

/// Runs a [`Call`] and returns its result, or a message explaining why it could not run.
pub type Dispatcher = Arc<dyn Fn(Call) -> Result<Value, String> + Send + Sync>;

pub const SERVER_NAME: &str = "tachyon";
const DEFAULT_PROTOCOL: &str = "2025-06-18";
const SERVER_INSTRUCTIONS: &str = "Tachyon browser MCP. Open background silent tabs with new_page (pass private=true for a clean in-memory profile and a short label for the tab group) and close them with close_page or cleanup when done. Pass ready conditions on navigation and clicks to wait for target content instead of polling. Use read (view=\"article\" or find) for prose, snapshot with changes=true for incremental updates, and perform to batch up to 40 steps on one tab. guardrails lists active limits and switches them for this session with a logged reason shown in browser_status.";

/// The previous process may still own the preferred port during an update.
/// Let the OS choose and reserve a replacement in one operation on the same
/// interface. Do not mask permission, invalid address or other bind failures.
fn bind_listener(addr: SocketAddr) -> std::io::Result<TcpListener> {
    match TcpListener::bind(addr) {
        Err(e) if addr.port() != 0 && e.kind() == std::io::ErrorKind::AddrInUse => {
            let mut fallback = addr;
            fallback.set_port(0);
            TcpListener::bind(fallback)
        }
        result => result,
    }
}

/// Starts the server, preferring `addr`, and returns the address it actually bound.
/// The listener thread runs until the process exits.
pub fn serve(
    addr: SocketAddr,
    token: String,
    key: [u8; 32],
    dispatch: Dispatcher,
) -> std::io::Result<SocketAddr> {
    let listener = bind_listener(addr)?;
    let bound = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let token = token.clone();
            let dispatch = dispatch.clone();
            // One connection at a time is plenty for a single LLM session, but a slow page should
            // not wedge the listener, so each connection gets its own thread.
            std::thread::spawn(move || handle_connection(stream, &token, &key, &dispatch));
        }
    });
    Ok(bound)
}

fn handle_connection(stream: TcpStream, token: &str, key: &[u8; 32], dispatch: &Dispatcher) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut out = stream;
    let Some(request) = read_request(&mut reader) else {
        let _ = write_response(&mut out, 400, "application/json", b"{}");
        return;
    };
    let clean_path = request.path.trim_end_matches('/');
    if clean_path == "/health" {
        let body = serde_json::to_vec(&json!({ "ok": true, "browser": "tachyon", "agent_mcp": 1 }))
            .unwrap_or_else(|_| b"{}".to_vec());
        let _ = write_response(&mut out, 200, "application/json", &body);
        return;
    }
    if clean_path == format!("/api/{token}/cdp") {
        let body = match dispatch(Call::CdpInfo) {
            Ok(v) => serde_json::to_vec(&v).unwrap_or_else(|_| b"{}".to_vec()),
            Err(e) => serde_json::to_vec(&json!({ "ok": false, "error": e }))
                .unwrap_or_else(|_| b"{}".to_vec()),
        };
        let _ = write_response(&mut out, 200, "application/json", &body);
        return;
    }
    let open = clean_path == format!("/api/{token}/open");
    if request.method == "POST" && (open || clean_path == format!("/api/{token}/close-agent")) {
        let args = serde_json::from_str::<Value>(&request.body).unwrap_or_default();
        let result = session::identity(&args["_meta"], &args, key)
            .and_then(|owner| owner.ok_or(session::REQUIRED))
            .map_err(str::to_string)
            .and_then(|owner| dispatch(legacy_tabs(owner, &args, open)));
        let body = match result {
            Ok(res) => serde_json::to_vec(&res).unwrap_or_else(|_| b"{}".to_vec()),
            Err(e) => serde_json::to_vec(&json!({ "ok": false, "error": e }))
                .unwrap_or_else(|_| b"{}".to_vec()),
        };
        let _ = write_response(&mut out, 200, "application/json", &body);
        return;
    }
    if clean_path != format!("/mcp/{token}") {
        let _ = write_response(&mut out, 404, "text/plain", b"not found");
        return;
    }
    if request.method != "POST" {
        // A GET is how some clients probe the endpoint; say it is alive but needs POST.
        let _ = write_response(&mut out, 405, "text/plain", b"POST JSON-RPC to this URL");
        return;
    }
    let response = match serde_json::from_str::<Value>(&request.body) {
        Ok(message) => handle_message(&message, key, dispatch),
        Err(e) => Some(error_response(
            Value::Null,
            -32700,
            &format!("parse error: {e}"),
        )),
    };
    match response {
        // Notifications get no body, just an acknowledgement.
        None => {
            let _ = write_response(&mut out, 202, "application/json", b"");
        }
        Some(value) => {
            let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
            let _ = write_response(&mut out, 200, "application/json", &body);
        }
    }
}

struct Request {
    method: String,
    path: String,
    body: String,
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut start = String::new();
    reader.read_line(&mut start).ok()?;
    let mut parts = start.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; content_length.min(16 * 1024 * 1024)];
    if !body.is_empty() {
        reader.read_exact(&mut body).ok()?;
    }
    Some(Request {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn write_response(
    out: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    out.write_all(header.as_bytes())?;
    out.write_all(body)?;
    out.flush()
}

/// Handles one JSON-RPC message. Returns `None` for notifications (no reply expected).
fn handle_message(message: &Value, key: &[u8; 32], dispatch: &Dispatcher) -> Option<Value> {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(json!({}));
    let is_notification = message.get("id").is_none();

    let result = match method {
        "initialize" => {
            let protocol = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL)
                .to_string();
            Ok(json!({
                "protocolVersion": protocol,
                "capabilities": { "tools": {}, "experimental": { "tachyon/deskSlots": {} } },
                "serverInfo": { "name": SERVER_NAME, "version": crate::update::VERSION },
                "instructions": SERVER_INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        // Discovery always works. A bridge can check its proof without a tab action.
        "tools/list" => {
            let verified = matches!(
                session::identity(&params["_meta"], &Value::Null, key),
                Ok(Some(_))
            );
            let (catalog_count, catalog_hash) = catalog_summary();
            Ok(json!({
                "tools": tool_definitions(),
                "_meta": {
                    "tachyon/sessionVerified": verified,
                    "tachyon/version": crate::update::VERSION,
                    "tachyon/commit": crate::update::COMMIT,
                    "tachyon/cef": crate::update::CEF_VERSION,
                    "tachyon/catalogCount": catalog_count,
                    "tachyon/catalogHash": catalog_hash,
                }
            }))
        }
        "tools/call" => {
            let mut caller = None;
            let result = call_tool(&params, key, dispatch, &mut caller);
            let raw = matches!(
                params["name"].as_str(),
                Some("get_page_text" | "get_page_html" | "execute_js" | "screenshot")
            );
            result.map(|mut reply| {
                if let Some(notice) = caller.as_deref().and_then(restored::take) {
                    restored::annotate(&mut reply, notice, raw);
                }
                reply
            })
        }
        _ if is_notification => return None,
        _ => Err((-32601, format!("unknown method: {method}"))),
    };

    if is_notification {
        return None;
    }
    Some(match result {
        Ok(value) => json!({ "jsonrpc": "2.0", "id": id, "result": value }),
        Err((code, message)) => error_response(id, code, &message),
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Runs a `tools/call`. Tool failures are reported as `isError` results, not JSON-RPC errors,
/// so the model sees the message and can adjust. `caller` gets the verified session, if any.
fn call_tool(
    params: &Value,
    key: &[u8; 32],
    dispatch: &Dispatcher,
    caller: &mut Option<String>,
) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut args = params.get("arguments").cloned().unwrap_or(json!({}));
    let mut who = match session::identity(&params["_meta"], &args, key) {
        Ok(who) => who,
        // Bridges from before signed sessions add a "connected" status and a
        // reconnect notice to tool results, but forward protocol errors as is.
        Err(e) if e == session::OUTDATED => return Err((-32001, e.to_string())),
        Err(e) => {
            let mut error = tool_error(e);
            error["_meta"] = json!({"tachyon/sessionVerified":false});
            return Ok(error);
        }
    };
    *caller = who.as_ref().map(|who| who.session.clone());
    if agent::known(name) {
        let Some(who) = who else {
            return Ok(tool_error(session::RECONNECT));
        };
        // Old HTTP clients may echo their verified ID. Never pass it to the page.
        if let Some(fields) = args.as_object_mut() {
            fields.remove("session");
        }
        let mut result =
            agent::call_as(name, &args, who, dispatch).unwrap_or_else(|e| tool_error(&e));
        if name == "tabs" {
            result["_meta"] = json!({"tachyon/sessionVerified":true});
        }
        return Ok(result);
    }
    let tab = args.get("tab_id").and_then(Value::as_u64);
    let text_arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);

    let call = match name {
        "list_tabs" => Call::ListTabs,
        "new_tab" | "close_agent_tabs" => {
            let Some(owner) = who.take() else {
                return Ok(tool_error(session::REQUIRED));
            };
            legacy_tabs(owner, &args, name == "new_tab")
        }
        "close_page" | "close_tab" => match tab {
            None => return Ok(tool_error(&format!("{name} needs tab_id"))),
            Some(_) if who.is_none() => return Ok(tool_error(session::REQUIRED)),
            Some(tab) => Call::CloseTab {
                tab,
                force: args["force"] == true,
            },
        },
        "activate_tab" => match tab {
            Some(tab) => Call::ActivateTab { tab },
            None => return Ok(tool_error("activate_tab needs tab_id")),
        },
        "navigate" => match text_arg("url") {
            Some(url) => Call::Navigate { tab, url },
            None => return Ok(tool_error("navigate needs url")),
        },
        "go_back" | "go_forward"
            if args.get("steps").is_some() && args["steps"].as_u64() != Some(1) =>
        {
            let Some(steps) = args["steps"].as_u64().filter(|n| *n > 0) else {
                return Ok(tool_error("steps must be a positive integer"));
            };
            let Some(tab) = tab else {
                return Ok(tool_error("Supply a tab for a multi-step history move"));
            };
            let Some(who) = who else {
                return Ok(tool_error(session::REQUIRED));
            };
            return Ok(agent::jump(who, tab, name == "go_forward", steps, dispatch)
                .unwrap_or_else(|e| tool_error(&e)));
        }
        "go_back" => Call::Back { tab },
        "go_forward" => Call::Forward { tab },
        "reload" => Call::Reload {
            tab,
            bypass_cache: match args.get("bypass_cache") {
                None => false,
                Some(Value::Bool(v)) => *v,
                _ => return Ok(tool_error("bypass_cache must be a boolean")),
            },
        },
        "get_page_text" => Call::PageText { tab },
        "get_page_html" => Call::PageHtml { tab },
        "execute_js" => match text_arg("script") {
            Some(script) => Call::ExecuteJs { tab, script },
            None => return Ok(tool_error("execute_js needs script")),
        },
        "screenshot" => Call::Screenshot { tab },
        other => return Err((-32602, format!("unknown tool: {other}"))),
    };

    let is_screenshot = matches!(call, Call::Screenshot { .. });
    let call = match who {
        Some(who) => Call::As(who, Box::new(call)),
        None => call,
    };
    Ok(match dispatch(call) {
        Ok(value) if is_screenshot => {
            let data = value
                .get("png_base64")
                .and_then(Value::as_str)
                .unwrap_or_default();
            json!({ "content": [{ "type": "image", "data": data, "mimeType": "image/png" }] })
        }
        Ok(value) => {
            let text = value.as_str().map(str::to_string).unwrap_or_else(|| {
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
            });
            json!({ "content": [{ "type": "text", "text": text }] })
        }
        Err(message) => tool_error(&message),
    })
}

fn tool_error(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

/// Tool count and short SHA-256 fingerprint of the active MCP catalog.
pub fn catalog_summary() -> (usize, &'static str) {
    static SUMMARY: OnceLock<(usize, String)> = OnceLock::new();
    let (count, hash) = SUMMARY.get_or_init(|| {
        let defs = tool_definitions();
        let bytes = serde_json::to_vec(&defs).unwrap_or_default();
        let digest = format!("{:x}", Sha256::digest(&bytes));
        (defs.len(), digest[..16].to_owned())
    });
    (*count, hash.as_str())
}

/// Tool list. `tab_id` is optional everywhere it appears: the active tab is used when omitted.
pub fn tool_definitions() -> Vec<Value> {
    let tab_id = json!({ "type": "integer", "description": "Tab id from list_tabs; the active tab when omitted" });
    let close_schema = json!({
        "type":"object", "required":["tab_id"],
        "properties":{
            "tab_id":{"type":"integer","description":"Tab ID from list_tabs"},
            "force":{"type":"boolean","default":false,"description":"Also close a user tab or a tab the user interacted with or kept. Unsaved changes may be lost."}
        }
    });
    let no_args = |name: &str, description: &str, with_tab: bool| {
        let properties = if with_tab {
            json!({ "tab_id": tab_id })
        } else {
            json!({})
        };
        json!({
            "name": name,
            "description": description,
            "inputSchema": { "type": "object", "properties": properties },
        })
    };
    let mut tools = vec![
        no_args("list_tabs", "List tabs by ID and active state. Other agents' tabs show only their owner and basic status.", false),
        json!({
            "name": "new_tab",
            "description": "Open a new visible agent tab, optionally at a URL (background by default so it never steals focus). Your tabs gather in one tab group named by your label.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL to open; a blank tab when omitted" },
                    "activate": { "type": "boolean", "description": "Switch to the new tab (default false)" },
                    "label": { "type": "string", "description": "One or two words saying what you are working on, such as \"Site deploy\"; shown on your tab group so the user can tell whose tabs these are. Use the same label for all your tabs." },
                },
                "required": ["label"],
            },
        }),
        json!({
            "name": "close_page",
            "description": "Close one tab. User tabs and tabs the user interacted with require force=true. Other sessions' tabs stay open.",
            "inputSchema": close_schema,
        }),
        json!({
            "name": "close_tab",
            "description": "Alias for close_page, including force.",
            "inputSchema": close_schema,
        }),
        no_args("close_agent_tabs", "Close this session's idle tabs, keeping Canvases, review tabs and tabs the user interacted with.", false),
        json!({
            "name": "activate_tab",
            "description": "Bring the tab to the foreground.",
            "inputSchema": { "type": "object", "properties": { "tab_id": tab_id }, "required": ["tab_id"] },
        }),
        json!({
            "name": "navigate",
            "description": "Load a URL in a tab.",
            "inputSchema": {
                "type": "object",
                "properties": { "url": { "type": "string" }, "tab_id": tab_id },
                "required": ["url"],
            },
        }),
        no_args("go_back", "Go back in a tab's history.", true),
        no_args("go_forward", "Go forward in a tab's history.", true),
        no_args("reload", "Reload a tab.", true),
        no_args("get_page_text", "Get the visible text of a page (document.body.innerText).", true),
        no_args("get_page_html", "Get a page's full HTML.", true),
        json!({
            "name": "execute_js",
            "description": "Run JavaScript in a page and return its result as JSON. Use this to click \
                            elements or fill forms, e.g. document.querySelector('#id').click().",
            "inputSchema": {
                "type": "object",
                "properties": { "script": { "type": "string" }, "tab_id": tab_id },
                "required": ["script"],
            },
        }),
        no_args(
            "screenshot",
            "Capture a PNG screenshot of the tab on screen. Background tabs cannot be captured; activate_tab first.",
            true,
        ),
    ];
    for tool in &mut tools {
        match tool["name"].as_str() {
            Some("go_back" | "go_forward") => {
                tool["inputSchema"]["properties"]["steps"] =
                    json!({"type":"integer","minimum":1,"default":1})
            }
            Some("reload") => {
                tool["inputSchema"]["properties"]["bypass_cache"] = json!({"type":"boolean","default":false,"description":"Ignore cached resources for this reload only."})
            }
            _ => {}
        }
    }
    tools.extend(agent::tools());
    tools
}

/// A URL-safe random token for the endpoint path.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        // Still unique per run, just less random.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes.copy_from_slice(&nanos.to_le_bytes().repeat(2)[..16]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    fn handle_message(message: &Value, dispatch: &Dispatcher) -> Option<Value> {
        super::handle_message(message, &[7; 32], dispatch)
    }

    /// Records the calls it receives and answers with a canned value.
    fn recorder() -> (Dispatcher, Arc<Mutex<Vec<Call>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let dispatch: Dispatcher = Arc::new(move |call| {
            sink.lock().unwrap().push(call.clone());
            match call {
                Call::Screenshot { .. } => Ok(json!({ "png_base64": "aGk=" })),
                Call::PageText { .. } => Ok(json!("hello page")),
                _ => Ok(json!({ "ok": true })),
            }
        });
        (dispatch, seen)
    }

    fn call(name: &str, arguments: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } })
    }

    fn http_call(name: &str, arguments: Value) -> Value {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let mut msg = call(name, arguments);
        msg["params"]["_meta"] = json!({"tachyon/sessionKey":STANDARD.encode([1;32])});
        msg
    }

    #[test]
    fn only_a_proven_session_reaches_dispatch_including_legacy_calls() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use hmac::{Hmac, Mac};
        let (dispatch, seen) = recorder();
        let id = "0123456789abcdef01234567";
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&[7; 32]).unwrap();
        mac.update(id.as_bytes());
        let signed = json!({"tachyon/session":id, "tachyon/sessionProof":STANDARD.encode(mac.finalize().into_bytes())});
        for (name, args) in [
            ("tabs", json!({})),
            ("cleanup", json!({})),
            ("read", json!({"tab":1})),
            ("new_tab", json!({})),
            ("close_page", json!({"tab_id":1})),
            ("close_tab", json!({"tab_id":1})),
            ("close_agent_tabs", json!({})),
        ] {
            let mut msg = call(name, args);
            msg["params"]["arguments"]["session"] = json!(id);
            for meta in [
                Value::Null,
                json!({"tachyon/session":id}),
                json!({"tachyon/session":id,"tachyon/sessionKey":STANDARD.encode([1;32])}),
                json!({"tachyon/session":id,"tachyon/sessionProof":STANDARD.encode([0;32])}),
            ] {
                msg["params"]["_meta"] = meta;
                let reply = handle_message(&msg, &dispatch).unwrap();
                if msg["params"]["_meta"] == json!({"tachyon/session":id}) {
                    // An unsigned bridge gets a protocol error it cannot decorate.
                    assert!(reply.get("result").is_none());
                    assert_eq!(reply["error"]["code"], -32001);
                    assert_eq!(reply["error"]["message"], session::OUTDATED);
                } else {
                    assert_eq!(reply["result"]["isError"], true);
                    assert_eq!(reply["result"]["_meta"]["tachyon/sessionVerified"], false);
                    assert_eq!(reply["result"]["content"][0]["text"], session::RECONNECT);
                }
                assert!(!reply.to_string().contains(id));
            }
            msg["params"]["_meta"] = signed.clone();
            let rotated = super::handle_message(&msg, &[8; 32], &dispatch).unwrap();
            assert_eq!(rotated["result"]["isError"], true);
            msg["params"]["arguments"]["session"] = json!("another");
            assert_eq!(
                handle_message(&msg, &dispatch).unwrap()["result"]["isError"],
                true
            );
        }
        assert!(seen.lock().unwrap().is_empty());
        let list = json!({"id":1, "method":"tools/list", "params":{"_meta":signed}});
        for (key, verified) in [(7, true), (8, false)] {
            let discovery = super::handle_message(&list, &[key; 32], &dispatch).unwrap();
            assert_eq!(
                discovery["result"]["_meta"]["tachyon/sessionVerified"],
                verified
            );
            assert!(discovery["result"]["tools"].is_array());
        }
        let mut msg = call("tabs", json!({}));
        msg["params"]["_meta"] = signed;
        let listing = handle_message(&msg, &dispatch).unwrap();
        assert_eq!(listing["result"]["_meta"]["tachyon/sessionVerified"], true);
        let caller = |key| {
            let mut msg = call("tabs", json!({}));
            msg["params"]["_meta"] = json!({"tachyon/sessionKey":STANDARD.encode([key;32])});
            handle_message(&msg, &dispatch).unwrap();
        };
        caller(1u8);
        caller(2);
        caller(1);
        let seen = seen.lock().unwrap();
        let ids: Vec<_> = seen
            .iter()
            .map(|call| {
                let Call::Agent(cmd) = call else { panic!() };
                cmd.who.session.as_str()
            })
            .collect();
        assert_eq!(ids[0], id);
        assert!(ids[1].starts_with("http-"));
        assert_ne!(ids[1], ids[2]);
        assert_eq!(ids[1], ids[3]);
    }

    #[test]
    fn initialize_echoes_the_protocol_and_advertises_tools() {
        let (dispatch, _) = recorder();
        let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                          "params": { "protocolVersion": "2024-11-05" } });
        let reply = handle_message(&msg, &dispatch).unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(reply["result"]["serverInfo"]["name"], SERVER_NAME);
        assert!(reply["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn notifications_get_no_reply() {
        let (dispatch, _) = recorder();
        let msg = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_message(&msg, &dispatch).is_none());
    }

    #[test]
    fn every_advertised_tool_is_dispatchable() {
        let (dispatch, seen) = recorder();
        let tools: Vec<_> = tool_definitions()
            .into_iter()
            .filter(|tool| !agent::known(tool["name"].as_str().unwrap()))
            .collect();
        assert!(!tools.is_empty());
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            // Supply the arguments each tool requires.
            let args = match name {
                "close_page" | "close_tab" | "activate_tab" => json!({ "tab_id": 3 }),
                "navigate" => json!({ "url": "https://example.com" }),
                "execute_js" => json!({ "script": "1+1" }),
                _ => json!({}),
            };
            let reply = handle_message(&http_call(name, args), &dispatch).unwrap();
            assert!(
                reply.get("error").is_none(),
                "{name} returned a JSON-RPC error: {reply}"
            );
            assert_ne!(
                reply["result"]["isError"],
                json!(true),
                "{name} failed: {reply}"
            );
        }
        assert_eq!(seen.lock().unwrap().len(), tools.len());
    }

    #[test]
    fn close_aliases_close_only_as_the_verified_caller() {
        let (dispatch, seen) = recorder();
        for name in ["close_page", "close_tab"] {
            // No identity, or a session named only in the arguments, never reaches the browser.
            for args in [json!({"tab_id":7}), json!({"tab_id":7,"session":"other"})] {
                let reply = handle_message(&call(name, args), &dispatch).unwrap();
                assert_eq!(reply["result"]["isError"], true);
            }
            for args in [json!({"tab_id":7}), json!({"tab_id":7,"force":true})] {
                let reply = handle_message(&http_call(name, args), &dispatch).unwrap();
                assert_ne!(reply["result"]["isError"], true);
            }
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        for (i, c) in seen.iter().enumerate() {
            assert!(
                matches!(c, Call::As(who, call) if who.session.starts_with("http-")
                && **call == Call::CloseTab { tab: 7, force: i % 2 == 1 })
            );
        }
    }

    #[test]
    fn arguments_reach_the_dispatcher() {
        let (dispatch, seen) = recorder();
        handle_message(
            &call("navigate", json!({ "url": "https://a.com", "tab_id": 2 })),
            &dispatch,
        );
        handle_message(
            &http_call(
                "new_tab",
                json!({ "url": "https://b.com", "activate": false }),
            ),
            &dispatch,
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0],
            Call::Navigate {
                tab: Some(2),
                url: "https://a.com".into()
            }
        );
        let Call::NewTab(tab) = &seen[1] else {
            panic!()
        };
        assert_eq!(tab.url.as_deref(), Some("https://b.com"));
        assert!(!tab.activate && tab.group.is_none());
        assert!(tab.owner.session.starts_with("http-"));
    }

    #[test]
    fn missing_required_arguments_are_tool_errors_not_crashes() {
        let (dispatch, seen) = recorder();
        let reply = handle_message(&call("navigate", json!({})), &dispatch).unwrap();
        assert_eq!(reply["result"]["isError"], json!(true));
        assert!(reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("url"));
        assert!(
            seen.lock().unwrap().is_empty(),
            "nothing should reach the browser"
        );
    }

    #[test]
    fn a_failing_call_is_reported_to_the_model() {
        let dispatch: Dispatcher = Arc::new(|_| Err("no such tab".into()));
        let reply = handle_message(&call("reload", json!({ "tab_id": 99 })), &dispatch).unwrap();
        assert_eq!(reply["result"]["isError"], json!(true));
        assert_eq!(reply["result"]["content"][0]["text"], "no such tab");
    }

    #[test]
    fn text_and_image_results_are_shaped_for_mcp() {
        let (dispatch, _) = recorder();
        let text = handle_message(&call("get_page_text", json!({})), &dispatch).unwrap();
        assert_eq!(text["result"]["content"][0]["type"], "text");
        assert_eq!(text["result"]["content"][0]["text"], "hello page");

        let shot = handle_message(&call("screenshot", json!({})), &dispatch).unwrap();
        assert_eq!(shot["result"]["content"][0]["type"], "image");
        assert_eq!(shot["result"]["content"][0]["mimeType"], "image/png");
        assert_eq!(shot["result"]["content"][0]["data"], "aGk=");
    }

    #[test]
    fn unknown_methods_and_tools_are_rejected() {
        let (dispatch, _) = recorder();
        let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "nope" });
        assert_eq!(
            handle_message(&msg, &dispatch).unwrap()["error"]["code"],
            -32601
        );
        let reply = handle_message(&call("fly", json!({})), &dispatch).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[test]
    fn tokens_are_unique_and_url_safe() {
        let a = generate_token();
        let b = generate_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn busy_mcp_port_recovers_without_changing_the_listen_address() {
        let previous = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let preferred = previous.local_addr().unwrap();
        let replacement = bind_listener(preferred).unwrap();
        let actual = replacement.local_addr().unwrap();
        assert_eq!(actual.ip(), preferred.ip());
        assert_ne!(actual.port(), preferred.port());
        assert_ne!(actual.port(), 0);
        TcpStream::connect(actual).unwrap();
        drop(previous);
        assert_eq!(
            bind_listener(preferred).unwrap().local_addr().unwrap(),
            preferred
        );
    }

    #[test]
    fn the_endpoint_requires_the_token_and_answers_json_rpc() {
        let (dispatch, _) = recorder();
        let token = generate_token();
        let addr = serve(
            (Ipv4Addr::LOCALHOST, 0).into(),
            token.clone(),
            [7; 32],
            dispatch,
        )
        .unwrap();

        let post = |path: &str, body: &str| -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };

        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let good = post(&format!("/mcp/{token}"), body);
        assert!(good.starts_with("HTTP/1.1 200"), "{good}");
        assert!(good.contains("list_tabs"));
        assert!(good.contains("tachyon/catalogHash"));
        assert!(good.contains("tachyon/cef"));

        let health = post("/health", "");
        assert!(!health.contains("catalog_hash"));
        assert!(!health.contains("commit"));
        let bad = post("/mcp/wrong-token", body);
        assert!(bad.starts_with("HTTP/1.1 404"), "{bad}");
    }
}
