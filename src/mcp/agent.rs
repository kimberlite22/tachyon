//! Native workflows run on the request thread. Only individual browser operations
//! cross the UI queue, so waits and captures in one tab never stall another.
use super::{Call, Dispatcher};
use serde_json::{json, Value};
use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
pub(crate) mod canvas;
mod capture;
mod catalog;
mod chart;
pub(crate) mod diagnostics;
mod drag;
mod images;
mod media;
mod pdf;
mod preview;
mod renderers;
#[cfg(test)]
mod tests;
mod video;
mod visitor;
pub use catalog::{known, tools};

fn mask_script(args: &Value) -> &'static str {
    if args.get("mask").is_some() {
        include_str!("agent/mask.js")
    } else {
        "null"
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub session: String,
    pub name: String,
    pub label: String,
}

impl Identity {
    pub fn new(session: &str, name: &str, label: &str) -> Self {
        let clean = |s: &str| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect()
        };
        Self {
            session: clean(session),
            name: clean(name),
            label: clean(label),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub who: Identity,
    pub tab: Option<u64>,
    pub generation: Option<u64>,
    pub op: Op,
    pub include_notices: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabScope {
    All,
    Mine,
    Agents,
    User,
}
impl TabScope {
    fn parse(args: &Value) -> Result<Self, String> {
        let mine = args["mine"] == true;
        match args.get("scope").map(|v| v.as_str().unwrap_or("")) {
            Some("mine") => Ok(Self::Mine),
            Some(_) if mine => Err("mine=true conflicts with this scope".into()),
            Some("agents") => Ok(Self::Agents),
            Some("user") => Ok(Self::User),
            Some("all") => Ok(Self::All),
            None => Ok(if mine { Self::Mine } else { Self::All }),
            _ => Err("Unknown tab scope".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CleanupOptions {
    pub include_canvas: bool,
    pub include_review: bool,
    pub include_interacted: bool,
    pub idle_seconds: u64,
    pub preview: bool,
}

/// An agent's way past the ad blocker for the site of `url`: once in its tab, or `always`
/// everywhere from now on, as the user's Always allow.
#[derive(Debug, Clone, PartialEq)]
pub struct Unblock {
    pub url: String,
    pub always: bool,
}

impl Unblock {
    fn asked(args: &Value, url: &str) -> Option<Unblock> {
        let always = args["always_allow"] == true;
        (always || args["unblock"] == true).then(|| Unblock {
            url: url.to_owned(),
            always,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Tabs {
        scope: TabScope,
        details: bool,
    },
    Review(bool),
    Downloads,
    DownloadStart {
        request_id: u64,
        url: String,
        save_to: Option<std::path::PathBuf>,
        save_dir: Option<std::path::PathBuf>,
        overwrite: bool,
    },
    DownloadTarget {
        save_to: Option<Option<std::path::PathBuf>>,
        save_dir: Option<Option<std::path::PathBuf>>,
        overwrite: bool,
    },
    DownloadCancel(u64),
    DownloadFind {
        id: Option<u64>,
        request_id: Option<u64>,
    },
    DownloadReleasePending(u64),
    Cleanup(CleanupOptions),
    /// Sets the session's group label to `who.label`; empty clears it.
    Label,
    Open {
        url: String,
        activate: bool,
        muted: bool,
        private: bool,
        canvas: Option<Box<Value>>,
        /// The site of this URL opens in the new tab even when the ad blocker blocks it.
        unblock: Option<Unblock>,
    },
    /// The site of this URL opens in the tab even when the ad blocker blocks it.
    Unblock(Unblock),
    Begin(String),
    /// Keep the whole batch drawable, but attribute its wake to the first step.
    BeginBatch(String),
    End,
    Status,
    Audio {
        token: String,
        seconds: Option<u64>,
        document: Option<u64>,
    },
    AudioCancel(String),
    WatchShot {
        document: u64,
        params: Value,
    },
    Mute(bool),
    Events(Option<bool>, bool),
    /// Evaluate a page step, subject to the current job generation.
    /// The optional child session targets the PDF plugin instead of the main frame.
    PageEval(Value, Option<String>),
    /// Page.navigate to this URL, checked at dispatch like [`Op::PageEval`].
    VisitorNavigate(String),
    HistoryEntry {
        entry: i64,
        url: String,
    },
    /// An explicit Page.navigate target outside the main frame. CEF only
    /// delivers the main frame's load events to the site budget.
    ChildNavigate(Value),
    CanvasLibrary(Option<String>),
    CanvasRead(String),
    /// The composited viewport of this session's own Canvas, checked when taken.
    CanvasShot,
    PdfCdp(&'static str, Value),
    PdfStart(String, Instant),
    PdfEval(String, String),
    PdfDetach(String),
    /// Have Chromium hand over a native drag in this session's own tab instead of starting it.
    DragStart(String),
    /// The native drag handed over since [`Op::DragStart`], or null.
    DragData,
    /// Give drags back to the page, first letting go of a button still held at this point.
    DragEnd(String, Option<(f64, f64)>),
    VideoEval {
        token: String,
        prepare: bool,
        params: Value,
    },
    VideoEnd(String),
    Cdp(String, Value),
    /// The page's Chromium DevTools target ID, or null without a live page. Never wakes it.
    Target,
    /// Close the tab only if this session opened it and nobody else needs it.
    Close,
    /// The running build, what the updater last found and what a restart would interrupt.
    /// With `request_restart`, also shows the update notice again for the user to confirm.
    /// `game_running` comes from a process scan on the request thread.
    BrowserStatus {
        request_restart: bool,
        game_running: Option<bool>,
    },
    /// Record where playback paused,
    /// and optionally replace the page with about:blank.
    Park(Value, bool),
    /// Show the user this reason with Allow and a close button, and answer when they pick
    /// one or the notice expires. Grants nothing: it only asks.
    RequestApproval(String, u64),
    /// List, switch, reload or run Tachyon's plugins.
    Plugins(PluginAction),
    /// List, read, fill or save Tachyon autofill entries (passwords, payment methods, addresses).
    Autofill(Value),
}

/// What the `plugins` tool asks.
#[derive(Clone, Debug, PartialEq)]
pub enum PluginAction {
    List,
    Enable(String, bool),
    /// One plugin by ID, or all.
    Reload(Option<String>),
    Run {
        plugin: String,
        command: String,
    },
}

impl PluginAction {
    fn of(args: &Value) -> Result<Self, String> {
        let plugin = || {
            args["plugin"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| "plugin is missing: its ID from the list.".to_string())
        };
        Ok(match args["action"].as_str().unwrap_or("list") {
            "list" => PluginAction::List,
            "enable" => PluginAction::Enable(plugin()?, true),
            "disable" => PluginAction::Enable(plugin()?, false),
            "reload" => PluginAction::Reload(args["plugin"].as_str().map(str::to_string)),
            "run" => PluginAction::Run {
                plugin: plugin()?,
                command: string(args, "command")?.to_string(),
            },
            other => {
                return Err(format!(
                    "Unknown action {other}. Actions: list, enable, disable, reload, run."
                ))
            }
        })
    }
}

/// Characters of a reason for [`Op::RequestApproval`]: three lines on the notice.
pub const REASON_LIMIT: usize = 120;
/// How long the user has to answer a [`Op::RequestApproval`] before the agent hears they did not.
pub const APPROVAL_SECONDS: u64 = 45;
/// Maximum single timer in the stdio bridge, less the usual transport allowance.
pub const MAX_WAIT_MS: u64 = i32::MAX as u64 - 125_000;
/// Default and maximum wait timeouts (ms) for the `downloads` tool.
pub(super) const DOWNLOAD_TIMEOUT_DEFAULT_MS: u64 = 30_000;
pub(super) const DOWNLOAD_TIMEOUT_MAX_MS: u64 = 300_000;
/// UTF-16 budget for automatic follow-up snapshots returned by open, go, and actions.
const AUTO_SNAPSHOT_LIMIT: usize = 6000;
static NEXT_DOWNLOAD_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The reason as the user reads it: one line of plain text, checked before anything is shown.
pub fn approval_reason(args: &Value) -> Result<String, String> {
    let reason = string(args, "reason")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if reason.is_empty() || reason.chars().count() > REASON_LIMIT {
        return Err(format!(
            "Give a reason of 1 to {REASON_LIMIT} characters saying what you will do and where"
        ));
    }
    if reason.chars().any(char::is_control) {
        return Err("Use plain text for the reason".into());
    }
    Ok(reason)
}

type ResultValue = Result<Value, String>;

/// Interrupts an in-flight job only. New calls use the current generation.
pub const STOPPED: &str = "Stopped by the user. Observe the tab again before continuing.";

struct Job<'a> {
    dispatch: &'a Dispatcher,
    who: Identity,
    tab: Option<u64>,
    generation: Option<u64>,
    deadline: Instant,
}

// Chromium has one pointer per view and the player has one playback clock.
// Wait on the request thread through cleanup, including for perform steps.
// Other tabs, status reads and takeover still run independently.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Operation {
    Drag,
    Video,
}

struct Turn(u64, Operation);

static ACTIVE: std::sync::Mutex<std::collections::BTreeSet<(u64, Operation)>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
static AVAILABLE: std::sync::Condvar = std::sync::Condvar::new();

impl Turn {
    fn acquire(job: &Job<'_>, operation: Operation) -> Result<Self, String> {
        let tab = job.tab.ok_or("Missing tab")?;
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let (mut active, _) = AVAILABLE
            .wait_timeout_while(
                active,
                job.deadline.saturating_duration_since(Instant::now()),
                |busy| busy.contains(&(tab, operation)),
            )
            .unwrap_or_else(|e| e.into_inner());
        if !active.insert((tab, operation)) {
            return Err(
                "Operation timed out waiting for the previous operation on this tab".into(),
            );
        }
        Ok(Self(tab, operation))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(self.0, self.1));
        AVAILABLE.notify_all();
    }
}

// An error reading the result of an input is different from an error locating
// the target. Keep this outside the fallible step, including through Op::End.
#[derive(Default)]
struct Progress {
    completed: usize,
    delivery: Option<&'static str>,
    phase: &'static str,
}

impl Progress {
    fn start(&mut self, action: &str) {
        self.phase = "action";
        self.delivery = matches!(
            action,
            "click" | "hover" | "drag" | "fill" | "type_text" | "press" | "scroll" | "select"
        )
        .then_some("not_sent");
    }

    fn sent(&mut self) {
        self.delivery = Some("sent");
        self.phase = "confirmation";
    }

    fn report(&self, name: &str, args: &Value, info: &mut Value) {
        let mut action = name;
        if name == "perform" {
            info["completed_steps"] = json!(self.completed);
            if self.phase == "action" || self.phase == "confirmation" {
                info["failed_step"] = json!(self.completed + 1);
                action = args["actions"][self.completed]["action"]
                    .as_str()
                    .unwrap_or(name);
            }
        }
        if let Some(delivery) = self.delivery {
            info["input"] = json!({"action":action,"delivery":delivery,"failed_phase":self.phase});
        }
    }
}

/// Synchronous page helpers pass `await_promise` false. Chromium's `awaitPromise` hook can stall
/// on frozen background tabs when the frame's task queues are suspended.
fn eval_params(expression: &str, await_promise: bool) -> Value {
    json!({"expression":expression, "returnByValue":true, "awaitPromise":await_promise,
        "userGesture":true, "timeout":10000})
}

fn string<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args[key]
        .as_str()
        .ok_or_else(|| format!("Provide {key} as a string"))
}

/// The text a value is shown as: a string as it is, anything else as JSON.
fn text(v: Value) -> Value {
    text_block(match v {
        Value::String(s) => s,
        v => v.to_string(),
    })
}
/// Moves the text in, since json! would copy it.
pub(super) fn text_block(text: String) -> Value {
    let mut block = json!({"type":"text"});
    block["text"] = Value::String(text);
    block
}
/// The status block. serde_json sorts keys, so put what went wrong ahead of the tab's details.
fn status_block(info: &Value) -> Value {
    if info.get("tool_errors").is_none() {
        return text_block(info.to_string());
    }
    let mut rest = info.clone();
    let mut lead = Vec::new();
    for key in ["tool_errors", "error", "input"] {
        if let Some(value) = rest.as_object_mut().and_then(|fields| fields.remove(key)) {
            lead.push(format!("{}:{value}", json!(key)));
        }
    }
    let rest = rest.to_string();
    let rest = rest.trim_start_matches('{');
    let comma = if rest == "}" { "" } else { "," };
    text_block(format!("{{{}{comma}{rest}", lead.join(",")))
}
/// A reply with one content block.
pub(super) fn content(block: Value) -> Value {
    let mut reply = json!({});
    reply["content"] = Value::Array(vec![block]);
    reply
}
fn result(v: Value) -> Value {
    content(text(v))
}
fn blocks(v: Value) -> Vec<Value> {
    match v {
        Value::Array(blocks) => blocks,
        block => vec![block],
    }
}

/// Keep the leading JSON block and every content block in its original
/// position. Routine reads of an unchanged, owned page need only its ID.
fn compact_status(name: &str, before: &Value, after: &mut Value) {
    let own = after["mine"] == true;
    let important = after["important"] == true;
    let busy = after["working"] == true;
    let opening = name == "open";
    // A check returns the final URL and title in its result.
    let checking = name == "check";
    let navigating = opening || name == "go" || after["url"] != before["url"];
    let show_mute = opening
        || name == "mute"
        || after["muted"] != before["muted"]
        || (!after["speaker_muted"].is_null() && after["muted"] != after["speaker_muted"]);
    if let Some(fields) = after.as_object_mut() {
        fields.retain(|key, value| match key.as_str() {
            "tab" | "mine" | "owner_relation" => true,
            "private" => opening || *value == true,
            "generation" | "opened_seconds_ago" => false,
            "owner" | "session" | "task" => opening || !own || before[key] != *value,
            "title" | "url" => !checking && (navigating || before[key] != *value),
            "muted" | "speaker_muted" => show_mute,
            "important" | "notice" | "takeover_reason" => important && !value.is_null(),
            "user_interacted_ms_ago" => important || (!own && !value.is_null()),
            "working" => busy,
            "loading" | "playing" => {
                opening || *value == true || (!checking && before[key] != *value)
            }
            "loaded" => opening || *value == false || (!checking && before[key] != *value),
            "http_status" => {
                !value.is_null()
                    && (navigating
                        || before[key] != *value
                        || value.as_i64().is_some_and(|code| code >= 400))
            }
            "cross_site_redirect"
            | "downloads_started"
            | "downloads_started_omitted"
            | "verification_challenge" => !value.is_null(),
            "actor" | "action" => busy || before[key] != *value,
            // What the ad blocker stopped on the page: with a new page, and when it grows.
            "blocked" => !value.is_null() && (navigating || before[key] != *value),
            "session_idle_tabs" => {
                value.as_u64().is_some_and(|n| n > 0) && (opening || before[key] != *value)
            }
            "popups" | "tabs_used_by_user" => {
                value.as_array().is_some_and(|ids| !ids.is_empty()) || before[key] != *value
            }
            _ => !value.is_null(),
        });
    }
}

/// The requested key or keys as one chord. [`parse_chord`] says whether it can be pressed.
fn key_chord(args: &Value) -> Result<String, String> {
    Ok(match (args.get("key"), args.get("keys")) {
        (Some(Value::String(key)), None) => key.clone(),
        (None, Some(Value::Array(keys))) if !keys.is_empty() => keys
            .iter()
            .map(|k| {
                k.as_str()
                    .filter(|s| !s.contains('+'))
                    .ok_or("Expected individual key names")
            })
            .collect::<Result<Vec<_>, _>>()?
            .join("+"),
        _ => return Err("Supply key or keys".into()),
    })
}

/// A key or chord like Enter, ArrowDown or Ctrl+A, as Chromium's key events take it.
struct Chord<'a> {
    key: &'a str,
    modifiers: i32,
    code: i32,
    text: &'a str,
}

/// Also run when a request is validated, so a batch with an unknown key sends nothing.
fn parse_chord(chord: &str) -> Result<Chord<'_>, String> {
    let mut parts = chord.split('+');
    let key = parts.next_back().unwrap_or_default();
    if key.is_empty() {
        return Err("Missing key".into());
    }
    let mut modifiers = 0;
    for modifier in parts {
        modifiers |= match modifier.to_lowercase().as_str() {
            "ctrl" | "control" => 2,
            "alt" => 1,
            "shift" => 8,
            "meta" => 4,
            _ => return Err(format!("Unknown modifier: {modifier}")),
        };
    }
    let code = match key {
        "Enter" => 13,
        "Tab" => 9,
        "Escape" => 27,
        "Backspace" => 8,
        "Delete" => 46,
        "Space" => 32,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Home" => 36,
        "End" => 35,
        "PageUp" => 33,
        "PageDown" => 34,
        s if s.len() == 1 => i32::from(s.as_bytes()[0].to_ascii_uppercase()),
        _ => return Err("Unknown key. Use a single character, editing or navigation key.".into()),
    };
    let text = match key {
        "Enter" => "\r",
        "Space" => " ",
        s if s.len() == 1 => s,
        _ => "",
    };
    Ok(Chord {
        key: if key == "Space" { " " } else { key },
        modifiers,
        code,
        text,
    })
}

fn first_batch_action(args: &Value) -> Result<&str, String> {
    let steps = args["actions"].as_array().ok_or("Provide actions")?;
    if !(1..=40).contains(&steps.len()) {
        return Err("Use 1 to 40 actions".into());
    }
    for (i, step) in steps.iter().enumerate() {
        let action = string(step, "action")?;
        if !catalog::batchable(action) {
            return Err(format!("Unsupported action {action} at step {}", i + 1));
        }
        catalog::validate_step(action, step).map_err(|e| format!("Step {}: {e}", i + 1))?;
    }
    string(&steps[0], "action")
}

/// Options a step carries that only work on a standalone call or on the whole batch.
fn ignored_in_batch(step: &Value) -> Option<Value> {
    let mut ignored = serde_json::Map::new();
    if step.get("snapshot").is_some_and(|v| !v.is_null()) {
        ignored.insert(
            "snapshot".into(),
            json!("One snapshot follows the whole batch. Set snapshot beside actions, or add a snapshot step."),
        );
    }
    if step["structured"] == true {
        ignored.insert(
            "structured".into(),
            json!("Structured results need a standalone read."),
        );
    }
    (!ignored.is_empty()).then_some(Value::Object(ignored))
}

/// Extracts the internal background renderer metadata from an `Op::Begin` reply
/// (removing both fields so they are never exposed to MCP callers) and acquires a scoped
/// boost guard tied to the tab's cancellation handle.
fn take_renderer_boost(start: &mut Value) -> Option<crate::memory::RendererBoostGuard> {
    let fields = start.as_object_mut()?;
    let client = fields
        .remove("background_renderer_client")
        .and_then(|v| v.as_u64())
        .and_then(|c| u32::try_from(c).ok());
    let op = fields
        .remove("background_renderer_op")
        .and_then(|v| v.as_u64());
    crate::memory::boost_renderer(client?, op?)
}

/// Resolve a multi-step move once. Chromium checks the entry ID again when it navigates.
pub(super) fn jump(
    who: Identity,
    tab: u64,
    forward: bool,
    steps: u64,
    dispatch: &Dispatcher,
) -> ResultValue {
    let mut job = Job {
        dispatch,
        who,
        tab: Some(tab),
        generation: None,
        deadline: Instant::now() + Duration::from_secs(90),
    };
    let mut start = job.send(Op::Begin("history".into()))?;
    let _renderer_boost = take_renderer_boost(&mut start);
    job.generation = start["generation"].as_u64();
    let moved: ResultValue = (|| {
        let history = job.cdp("Page.getNavigationHistory", json!({}))?;
        let current = history["currentIndex"]
            .as_u64()
            .ok_or("Missing history position")?;
        let index = if forward {
            current.checked_add(steps)
        } else {
            current.checked_sub(steps)
        }
        .and_then(|i| usize::try_from(i).ok())
        .ok_or("No history entry at that distance")?;
        let dest = &history["entries"][index];
        let entry = dest["id"]
            .as_i64()
            .ok_or("No history entry at that distance")?;
        let url = string(dest, "url")?.to_owned();
        job.send(Op::HistoryEntry { entry, url })?;
        Ok(json!({"ok":true,"steps":steps}))
    })();
    let end = job.send(Op::End);
    drop(_renderer_boost);
    let response: Value = moved?;
    end?;
    Ok(result(response))
}

#[cfg(test)]
pub fn call(name: &str, args: &Value, meta: &Value, dispatch: &Dispatcher) -> ResultValue {
    let session = meta["tachyon/session"]
        .as_str()
        .or_else(|| args["session"].as_str())
        .unwrap_or_default();
    if session.trim().is_empty() {
        return Err("Use a stable unique session name for this agent thread".into());
    }
    let who = Identity::new(
        session,
        meta["tachyon/agent"].as_str().unwrap_or("Agent"),
        args["label"].as_str().unwrap_or(""),
    );
    call_as(name, args, who, dispatch)
}

// The HTTP boundary verifies credentials before creating the identity. Startup
// can also restore a saved Canvas without a live client.
pub(crate) fn call_as(
    name: &str,
    args: &Value,
    who: Identity,
    dispatch: &Dispatcher,
) -> ResultValue {
    catalog::validate(name, args)?;
    let extra_budget = if matches!(name, "watch" | "listen") {
        args["seconds"].as_u64().unwrap_or(5).min(300)
    } else if name == "downloads" {
        args["timeout"]
            .as_u64()
            .unwrap_or(DOWNLOAD_TIMEOUT_DEFAULT_MS)
            .min(DOWNLOAD_TIMEOUT_MAX_MS)
            .div_ceil(1000)
    } else {
        0
    };
    let mut job = Job {
        dispatch,
        who,
        tab: args["tab"].as_u64(),
        generation: None,
        deadline: Instant::now() + Duration::from_secs(90 + extra_budget),
    };
    match name {
        "guardrails" => return super::guardrails::call(&job.who, args).map(result),
        "tabs" => {
            let mut listing = job.tabs(args)?;
            job.targets(&mut listing);
            return Ok(result(listing));
        }
        "request_approval" => {
            return job
                .send(Op::RequestApproval(
                    approval_reason(args)?,
                    args["timeout_seconds"].as_u64().unwrap_or(APPROVAL_SECONDS),
                ))
                .map(result)
        }
        "review_tab" => return job.send(Op::Review(args["keep"] == true)).map(result),
        "plugins" => return job.send(Op::Plugins(PluginAction::of(args)?)).map(result),
        "autofill" => return job.send(Op::Autofill(args.clone())).map(result),
        "cleanup" => {
            return job
                .send(Op::Cleanup(CleanupOptions {
                    include_canvas: args["keep_canvas"] == false,
                    include_review: args["keep_review"] == false,
                    include_interacted: args["keep_user_modified"] == false,
                    idle_seconds: args["idle_seconds"].as_u64().unwrap_or(0),
                    preview: args["preview"] == true,
                }))
                .map(result)
        }
        "label" => return job.send(Op::Label).map(result),
        "browser_status" => {
            return job
                .send(Op::BrowserStatus {
                    request_restart: args["request_restart"] == true,
                    game_running: crate::platform::game_running(),
                })
                .map(result)
        }
        "downloads" => return job.downloads(args).map(result),
        "image" => return job.image(args),
        "canvas" => {
            let mut state = job.canvas(args)?;
            let images = job.canvas_images(args, &mut state)?;
            let mut answer = result(state);
            answer["content"].as_array_mut().unwrap().extend(images);
            return Ok(answer);
        }
        "check" if job.tab.is_some() => {}
        "open" | "check" => {
            let url = string(args, "url")?;
            let visitor = args["visitor"] == true;
            let opened = job.send(Op::Open {
                // A visitor tab starts empty, so its first request is recorded too.
                url: if visitor { "about:blank" } else { url }.into(),
                activate: args["activate"] == true,
                muted: args["muted"] != false,
                private: visitor || args["private"] == true,
                canvas: None,
                unblock: Unblock::asked(args, url),
            })?;
            job.tab = opened["tab"].as_u64();
        }
        _ => {}
    }
    let existing_check = name == "check" && args.get("tab").is_some();
    let close_after_check = name == "check" && !existing_check && args["keep"] != true;
    let wait_for_content = matches!(
        name,
        "wait" | "page_status" | "read" | "chart" | "chart_hover"
    ) && args.get("ready").is_some();
    let begin = if existing_check {
        Op::Begin("check_existing".into())
    } else if name == "perform" {
        match first_batch_action(args) {
            Ok(action) => Op::BeginBatch(action.to_owned()),
            Err(error) => {
                let info = json!({"tab":job.tab,"tool_errors":[error]});
                return Ok(json!({"isError":true,"content":[text(info)]}));
            }
        }
    } else if wait_for_content && matches!(name, "read" | "page_status" | "chart") {
        // Waiting for dynamic content requires a live page; frozen tabs cannot fetch or render.
        Op::Begin(format!("{name}_ready"))
    } else {
        Op::Begin(name.to_owned())
    };
    let mut start = match job.send(begin) {
        Err(e) if close_after_check => return Err(job.abandon(&e)),
        reply => reply?,
    };
    let _renderer_boost = take_renderer_boost(&mut start);
    job.generation = start["generation"].as_u64();
    let mut blocks = Vec::new();
    let mut progress = Progress::default();
    if name != "perform" {
        progress.start(name);
    }
    let output = if !matches!(name, "open" | "check" | "mute")
        && !wait_for_content
        && start["loaded"] == false
        && start["loading"] == true
    {
        job.ready(args)
            .and_then(|_| job.run(name, args, &mut blocks, &mut progress))
    } else {
        job.run(name, args, &mut blocks, &mut progress)
    };
    if output.is_ok() {
        progress.phase = "status";
    }
    let verification_challenge = if output.is_ok()
        && matches!(name, "open" | "go")
        && args["wait"] != false
        && job.send(Op::Status).is_ok_and(|s| !s["dialog"].is_object())
    {
        job.eval_sync(include_str!("agent/challenge.js"))
            .ok()
            .filter(|v| v["detected"] == true)
    } else {
        None
    };
    if output.is_ok() && name == "snapshot" && args["mask"] != true && start["own_canvas"] == true {
        let board = job.canvas(&json!({"tab":job.tab,"after":9007199254740991u64}));
        if let Ok(board) = board {
            blocks.push(text(
                json!({"canvas":board["health"],"selection":board["selection"]}),
            ));
        }
    }
    let masked = name == "page_status"
        || (matches!(name, "snapshot" | "read") && args["mask"] == true)
        || (name == "diagnostics" && args["summary"] == true);
    let status = job.dispatch_op(Op::End, !masked);
    drop(_renderer_boost);
    // A raw DevTools client can attach to a tab that stays open.
    let target = (name == "open" || (name == "check" && args["keep"] == true))
        .then(|| job.send(Op::Target).ok())
        .flatten()
        .filter(Value::is_string);
    let closed = close_after_check.then(|| job.send(Op::Close));
    let mut errors = Vec::new();
    let mut value = output.unwrap_or_else(|e| {
        errors.push(e);
        None
    });
    if let Some(Err(e)) = &closed {
        errors.push(e.clone());
    }
    let mut info = match status {
        Ok(mut v) => {
            if args["verbose"] != true {
                compact_status(name, &start, &mut v);
                // loaded only says that the tab has a live page. While it still loads
                // the two read as a contradiction.
                if v["loading"] == true && v["loaded"] == true {
                    v.as_object_mut().unwrap().remove("loaded");
                }
            }
            v
        }
        Err(e) => {
            errors.push(e);
            start
        }
    };
    if !errors.is_empty() {
        info["tool_errors"] = json!(errors);
        progress.report(name, args, &mut info);
    }
    // A visitor's address can carry a consent or sign-in return URL.
    if name == "check" && args["visitor"] == true {
        if let Some(url) = info["url"].as_str() {
            info["url"] = json!(visitor::without_query(url));
        }
    }
    if info["loading"] == true && info.get("title").is_some_and(|t| t.as_str() == Some("")) {
        info["title_pending"] = json!(true);
    }
    if masked {
        // A navigation during the request must not bring a personal URL, page title
        // or dialog back into a masked report.
        if let Some(fields) = info.as_object_mut() {
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "tab"
                        | "private"
                        | "important"
                        | "loading"
                        | "loaded"
                        | "tool_errors"
                        | "mine"
                        | "owner_relation"
                        | "takeover_reason"
                        | "user_interacted_ms_ago"
                )
            });
        }
    }
    if let Some(target) = target {
        info["cdp_target"] = target;
    }
    if let Some(challenge) = verification_challenge {
        info["verification_challenge"] = challenge;
    }
    if let Some(Ok(closed)) = closed {
        info["closed"] = closed["closed"].clone();
    }
    if info["important"] == true {
        info["notice"] = json!("The user interacted with this tab. Cleanup keeps it by default.");
    }
    if !errors.is_empty() {
        diagnostics::clean_fields(&mut info);
        if let Some(result) = &mut value {
            diagnostics::clean_fields(result);
        }
        for block in &mut blocks {
            if let Some(Value::String(line)) = block.get_mut("text") {
                if let Ok(mut fields) = serde_json::from_str::<Value>(line) {
                    diagnostics::clean_fields(&mut fields);
                    *line = fields.to_string();
                } else {
                    *line = diagnostics::clean(line);
                }
            }
        }
    }
    let mut reply = json!({"isError":!errors.is_empty()});
    if let Some(value) = value {
        let kind = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        // Keep the text blocks for older clients, including the takeover notice.
        blocks.push(text_block(
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned),
        ));
        let mut structured = json!({"metadata":info,"type":kind});
        structured["result"] = value;
        reply["structuredContent"] = structured;
    }
    blocks.insert(0, status_block(&info));
    // Some clients join text blocks without a separator. A line end keeps each JSON
    // value on its own line and changes nothing for a client that parses a block.
    let last = blocks.len() - 1;
    for block in &mut blocks[..last] {
        if let Some(Value::String(line)) = block.get_mut("text") {
            if !line.ends_with('\n') {
                line.push('\n');
            }
        }
    }
    reply["content"] = Value::Array(blocks);
    Ok(reply)
}

impl Op {
    /// Cleanup operations run even after the caller has timed out.
    pub(crate) fn runs_after_timeout(&self) -> bool {
        matches!(
            self,
            Op::End
                | Op::Close
                | Op::AudioCancel(_)
                | Op::PdfDetach(_)
                | Op::DragEnd(..)
                | Op::VideoEnd(_)
        ) || matches!(self, Op::Cdp(method, p) if method == "Input.dispatchKeyEvent" && p["type"] == "keyUp")
    }
}

impl Job<'_> {
    fn send(&self, op: Op) -> ResultValue {
        if !op.runs_after_timeout() && Instant::now() >= self.deadline {
            return Err("Operation timed out".into());
        }
        self.dispatch_op(op, false)
    }

    fn dispatch_op(&self, op: Op, include_notices: bool) -> ResultValue {
        (self.dispatch)(Call::Agent(Command {
            include_notices,
            who: self.who.clone(),
            tab: self.tab,
            generation: self.generation,
            op,
        }))
    }

    /// Closes the temporary tab of a check that could not start. The user may hold it open,
    /// so the error says what became of it.
    fn abandon(&self, error: &str) -> String {
        let tab = self.tab.unwrap_or_default();
        let outcome = match self.send(Op::Close) {
            Ok(reply) if reply["closed"] == true => "was closed.".to_owned(),
            Ok(_) => "was not closed.".to_owned(),
            Err(e) => format!("may still be open, closing it failed: {e}"),
        };
        format!("{}. Tab {tab} {outcome}", error.trim_end_matches('.'))
    }

    /// Only this session's loaded tabs get a DevTools target ID. Each costs one
    /// in-process message answered by the browser, without waking the page.
    fn targets(&mut self, listing: &mut Value) {
        let Some(rows) = listing["tabs"].as_array_mut() else {
            return;
        };
        for row in rows
            .iter_mut()
            .filter(|row| row["mine"] == true && row["loaded"] == true)
        {
            self.tab = row["tab"].as_u64();
            if let Ok(id @ Value::String(_)) = self.send(Op::Target) {
                row["cdp_target"] = id;
            }
        }
    }

    /// Wait like open, then read the final page and one element once.
    fn check(&self, args: &Value) -> ResultValue {
        if args["visitor"] == true {
            return self.visit(args);
        }
        if args.get("ready").is_some() {
            self.wait_for_view(args, None)?;
        } else if self.ready(args)?["dialog"].is_object() {
            return Err("A dialog is blocking the page".into());
        }
        self.checked_page(args)
    }

    /// The final document and the one requested element.
    fn checked_page(&self, args: &Value) -> ResultValue {
        let expression = format!(
            "({})({})",
            include_str!("agent/check.js"),
            json!({"selector": args["selector"]})
        );
        self.eval_sync(&expression)
    }

    /// A stopped job skips further edits and keeps any partial results.
    fn page_eval(&self, expression: &str) -> Result<Option<Value>, String> {
        match self.send(Op::PageEval(eval_params(expression, true), None)) {
            Err(e) if e == STOPPED => Ok(None),
            reply => Self::eval_result(reply?).map(Some),
        }
    }

    fn cdp(&self, method: &str, params: Value) -> ResultValue {
        if method == "Page.navigate" {
            if let Some(target) = params.get("frameId") {
                let id = target
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("Invalid frameId")?;
                let tree = self.send(Op::Cdp("Page.getFrameTree".into(), json!({})))?;
                let root = &tree["frameTree"];
                if id != root["frame"]["id"].as_str().ok_or("Missing main frame")? {
                    fn contains_frame(node: &Value, id: &str) -> bool {
                        node["frame"]["id"] == id
                            || node["childFrames"].as_array().is_some_and(|children| {
                                children.iter().any(|child| contains_frame(child, id))
                            })
                    }
                    if !contains_frame(root, id) {
                        return Err("Unknown frameId".into());
                    }
                    return self.send(Op::ChildNavigate(params));
                }
            }
        }
        self.send(Op::Cdp(method.into(), params))
    }

    /// Why the ad blocker turned the tab away from `url`, when it did: a navigation it cancels
    /// fails with only an abort code.
    fn blocked_error(&self, url: &str) -> Option<String> {
        let status = self.send(Op::Status).ok()?;
        let host = crate::url_input::host_of(url)?;
        (status["blocked_page"]["host"] == host.as_str())
            .then(|| status["error"].as_str().map(str::to_owned))
            .flatten()
    }

    fn eval(&self, expression: &str) -> ResultValue {
        Self::eval_result(self.cdp("Runtime.evaluate", eval_params(expression, true))?)
    }

    fn eval_sync(&self, expression: &str) -> ResultValue {
        Self::eval_result(self.cdp("Runtime.evaluate", eval_params(expression, false))?)
    }

    fn eval_result(mut response: Value) -> ResultValue {
        if let Some(exc) = response.get("exceptionDetails") {
            let raw = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("Script failed");
            let raw = diagnostics::clean(strip_anonymous_stack(raw));
            let more = raw.chars().count().saturating_sub(450);
            let shown: String = raw.chars().take(450).collect();
            return Err(if more == 0 {
                shown
            } else {
                format!("{shown} [{more} more characters]")
            });
        }
        Ok(response
            .get_mut("result")
            .and_then(|result| result.get_mut("value"))
            .map(Value::take)
            .unwrap_or_default())
    }

    fn page(&self, action: &str, args: &Value) -> ResultValue {
        let expr = self.script(action, args);
        let value = if matches!(action, "media" | "video_frames") || action.starts_with("images_") {
            self.eval(&expr)
        } else {
            self.eval_sync(&expr)
        }?;
        if action == "read" && value["pdf"] == true {
            return self.pdf(args, false);
        }
        Ok(value)
    }

    /// A page step that changes what the user would see. See [`Job::page_eval`].
    fn interruptible_page(&self, action: &str, args: &Value) -> Result<Option<Value>, String> {
        self.page_eval(&self.script(action, args))
    }

    fn script(&self, action: &str, args: &Value) -> String {
        // Keep change baselines independent on shared personal tabs. A page
        // sees only its tab-local cache key, randomized on each browser run.
        static CACHE_KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        let mut input = json!({"op":action,"args":args});
        if matches!(action, "snapshot" | "read") {
            let key = CACHE_KEYS.hash_one((&self.who.session, self.tab));
            input["cacheKey"] = json!(format!("{key:016x}"));
        }
        let search = if action == "read" && args.get("find").is_some() {
            include_str!("agent/find.js")
        } else {
            "null"
        };
        let view = if matches!(action, "media" | "video_frames") {
            include_str!("agent/video.js")
        } else if action == "read" && args.get("view").is_some() {
            include_str!("agent/view.js")
        } else {
            "null"
        };
        let report = if action == "read" && args.get("report").is_some() {
            include_str!("agent/report.js")
        } else {
            "null"
        };
        let extra = if action.starts_with("capture_") {
            include_str!("agent/layers.js")
        } else if action.starts_with("images_") {
            include_str!("agent/images.js")
        } else {
            "null"
        };
        format!(
            "({})({},{},{},{},{},{},{})",
            include_str!("agent/page.js"),
            input,
            mask_script(args),
            search,
            view,
            report,
            extra,
            if action == "wait" {
                include_str!("agent/address.js")
            } else {
                "null"
            }
        )
    }

    fn until(
        &self,
        args: &Value,
        desc: &str,
        mut poll: impl FnMut() -> Result<Option<Value>, String>,
    ) -> ResultValue {
        let end = Instant::now()
            + Duration::from_millis(args["timeout"].as_u64().unwrap_or(10000).min(60000));
        loop {
            if let Some(v) = poll()? {
                return Ok(v);
            }
            if Instant::now() >= end {
                return Err(format!("Timed out waiting for {desc}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Whether the main frame has left the `previous` document. Once `done`, it stays so.
    fn committed(&self, previous: Option<&str>, done: &mut bool) -> Result<bool, String> {
        if !*done {
            let tree = self.cdp("Page.getFrameTree", json!({}))?;
            *done = tree["frameTree"]["frame"]["loaderId"].as_str() != previous;
        }
        Ok(*done)
    }

    fn ready(&self, args: &Value) -> ResultValue {
        self.ready_after(args, None, false)
    }

    fn ready_after(
        &self,
        args: &Value,
        previous: Option<&str>,
        allow_interactive: bool,
    ) -> ResultValue {
        const INTERACTIVE_SETTLE: Duration = Duration::from_millis(1200);
        const INTERACTIVE_MAX_WAIT: Duration = Duration::from_millis(2500);
        let expr = format!(
            "({{state:document.readyState,...({})(location.href),title:document.title,\
            language:document.documentElement?.lang,\
            chars:document.readyState==='interactive'?(document.body?.innerText??'').replace(/[\\s\\u200b-\\u200d\\u2060\\ufeff\\u00ad]+/g,'').length:0}})",
            include_str!("agent/address.js")
        );
        let mut committed = previous.is_none();
        let mut first_interactive: Option<Instant> = None;
        let mut settled: Option<(String, u64, Instant)> = None;
        self.until(args, "page load", || {
            let s = self.send(Op::Status)?;
            if s["dialog"].is_object() {
                return Ok(Some(s));
            }
            if let Some(e) = s["error"].as_str() {
                return Err(e.into());
            }
            if s["loaded"] != true {
                return Ok(None);
            }
            let loading = s["loading"] == true;
            if loading && !allow_interactive {
                return Ok(None);
            }
            if !self.committed(previous, &mut committed)? {
                return Ok(None);
            }
            let mut page = match self.eval_sync(&expr) {
                Err(e)
                    if loading
                        && (e.contains("Execution context was destroyed")
                            || e.contains("Cannot find context")) =>
                {
                    first_interactive = None;
                    settled = None;
                    return Ok(None);
                }
                value => value?,
            };
            if page["url"] == "about:blank" && s["url"] != "about:blank" {
                first_interactive = None;
                settled = None;
                return Ok(None);
            }
            let chars = page["chars"].as_u64().unwrap_or(0);
            if let Some(fields) = page.as_object_mut() {
                fields.remove("chars");
            }
            let state = page["state"].as_str().unwrap_or("");
            let doc_loading = state == "loading";
            let doc_complete = state == "complete";
            let doc_interactive = state == "interactive";
            if !loading {
                return Ok((!doc_loading).then_some(page));
            }
            if doc_complete {
                return Ok(Some(page));
            }
            if doc_interactive && chars > 0 {
                let now = Instant::now();
                let url = page["url"].as_str().unwrap_or("").to_owned();
                if settled.as_ref().is_some_and(|(last, _, _)| last != &url) {
                    first_interactive = None;
                }
                let first = *first_interactive.get_or_insert(now);
                let done = match &settled {
                    Some((prev_url, prev_chars, since))
                        if *prev_url == url && *prev_chars == chars =>
                    {
                        since.elapsed() >= INTERACTIVE_SETTLE
                    }
                    _ => {
                        settled = Some((url, chars, now));
                        false
                    }
                };
                if done || first.elapsed() >= INTERACTIVE_MAX_WAIT {
                    return Ok(Some(page));
                }
            } else {
                first_interactive = None;
                settled = None;
            }
            Ok(None)
        })
    }

    /// Keep fixed `ready.js` timeout reasons visible even on masked reads, while keeping private
    /// page/navigation errors out of masked or marker-only responses.
    pub(super) fn settle_error(error: String, private: bool, kind: &str) -> String {
        if !private {
            error
        } else if error.starts_with("Timed out waiting for page content (") {
            // What the page showed instead follows the reason and stays private.
            let end = error.find(')').map_or(error.len(), |i| i + 1);
            error[..end].to_owned()
        } else {
            format!("Requested {kind} content did not settle")
        }
    }

    fn page_markers(&self, args: &Value) -> ResultValue {
        let started = Instant::now();
        if args.get("ready").is_some() {
            // Readiness includes private metadata. Keep it out of the marker result and errors.
            self.wait_for_view(args, None)
                .map_err(|e| Self::settle_error(e, true, "page"))?;
        }
        let expression = format!("({})({args})", include_str!("agent/page-status.js"));
        let read = || {
            self.eval_sync(&expression)
                .map_err(|_| "Could not read the requested page markers".to_string())
        };
        if args.get("checkbox_label").is_none() {
            return read();
        }
        let timeout = Duration::from_millis(args["timeout"].as_u64().unwrap_or(10000).min(60000));
        let remaining = timeout.saturating_sub(started.elapsed()).as_millis() as u64;
        self.until(
            &json!({"timeout": remaining}),
            "the labeled control",
            || {
                let markers = read()?;
                Ok((markers["checkbox_matches"].as_u64().unwrap_or(0) > 0).then_some(markers))
            },
        )
    }

    fn wait_for_view(&self, args: &Value, previous: Option<&str>) -> ResultValue {
        let ready = &args["ready"];
        let stable = Duration::from_millis(ready["stable_ms"].as_u64().unwrap_or(0));
        let expr = format!(
            "({})({ready},{})",
            include_str!("agent/ready.js"),
            include_str!("agent/address.js")
        );
        let mut last = Value::Null;
        let mut since = Instant::now();
        let mut committed = previous.is_none();
        let mut reason = "document loading".to_owned();
        let mut last_http_status: Option<i64> = None;
        self.until(args, "page content", || {
            let status = self.send(Op::Status)?;
            last_http_status = status["http_status"].as_i64();
            if status["dialog"].is_object() {
                return Err("A dialog is blocking the requested content".into());
            }
            if let Some(error) = status["error"].as_str() {
                return Err(error.into());
            }
            if status["loaded"] != true {
                last = Value::Null;
                return Ok(None);
            }
            if !self.committed(previous, &mut committed)? {
                return Ok(None);
            }
            let mut view = match self.eval_sync(&expr) {
                Err(e)
                    if e.contains("Execution context was destroyed")
                        || e.contains("Cannot find context") =>
                {
                    last = Value::Null;
                    return Ok(None);
                }
                value => value?,
            };
            if view["matched"] != true
                || (view["url"] == "about:blank" && status["url"] != "about:blank")
            {
                reason = view["reason"]
                    .as_str()
                    .unwrap_or("document loading")
                    .to_owned();
                last = Value::Null;
                return Ok(None);
            }
            if !stable.is_zero() {
                if last != view {
                    since = Instant::now();
                    last = view;
                    reason = "content still changing".into();
                    return Ok(None);
                }
                if since.elapsed() < stable {
                    return Ok(None);
                }
            }
            if let Some(fields) = view.as_object_mut() {
                fields.remove("marker");
            }
            view["loading"] = status["loading"].clone();
            Ok(Some(view))
        })
        .map_err(|error| {
            if error == "Timed out waiting for page content" {
                let http = last_http_status
                    .filter(|&code| code >= 400)
                    .map(|code| format!(", HTTP {code}"))
                    .unwrap_or_default();
                format!("{error} ({reason}{http}). {}", self.shown_instead())
            } else {
                error
            }
        })
    }

    /// What an unmet condition left on screen, so a wrong guess about the page is told
    /// apart from a page that never loaded. Read once, after the wait has failed.
    fn shown_instead(&self) -> String {
        match self.eval_sync(include_str!("agent/outline.js")) {
            Ok(page) if page.is_object() => format!("The tab stays open and shows {page}"),
            _ => "No document could be read".into(),
        }
    }

    fn download_in_progress_error(d: &Value) -> String {
        let id = d["id"].as_u64().unwrap_or(0);
        let received = d["received"].as_i64().unwrap_or(0);
        let total = d["total"].as_i64().unwrap_or(0);
        if total > 0 {
            format!("Download {id} still in progress ({received} of {total} bytes); use wait_for or cancel")
        } else {
            format!("Download {id} still in progress ({received} bytes); use wait_for or cancel")
        }
    }

    fn wait_download(&self, id: u64, end: Instant) -> ResultValue {
        loop {
            let found = self.send(Op::DownloadFind {
                id: Some(id),
                request_id: None,
            })?;
            if found.is_null() {
                return Err("Download not found".into());
            }
            if found["state"] != "InProgress" {
                return Ok(found);
            }
            if Instant::now() >= end {
                return Err(Self::download_in_progress_error(&found));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn downloads(&self, args: &Value) -> ResultValue {
        if let Some(id) = args["cancel"].as_u64() {
            let mut current = self.send(Op::DownloadCancel(id))?;
            if current["state"] == "InProgress" {
                let end = (Instant::now() + Duration::from_secs(5)).min(self.deadline);
                while Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                    let next = self.send(Op::DownloadFind {
                        id: Some(id),
                        request_id: None,
                    })?;
                    if next.is_null() {
                        break;
                    }
                    current = next;
                    if current["state"] != "InProgress" {
                        break;
                    }
                }
            }
            return Ok(current);
        }

        let timeout_ms = args["timeout"]
            .as_u64()
            .unwrap_or(DOWNLOAD_TIMEOUT_DEFAULT_MS)
            .clamp(1, DOWNLOAD_TIMEOUT_MAX_MS);
        let end = Instant::now() + Duration::from_millis(timeout_ms);

        if let Some(id) = args["wait_for"].as_u64() {
            return self.wait_download(id, end);
        }

        if let Some(url) = args["url"].as_str() {
            let save_to = match args["save_to"].as_str() {
                Some(raw) => Some(crate::webview::validate_save_path(raw, false)?),
                None => None,
            };
            let save_dir = match args["save_dir"].as_str() {
                Some(raw) => Some(crate::webview::validate_save_path(raw, true)?),
                None => None,
            };
            let overwrite = args["overwrite"] == true;
            let wait = args["wait"] != false;
            let request_id =
                NEXT_DOWNLOAD_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut started = self.send(Op::DownloadStart {
                request_id,
                url: url.to_owned(),
                save_to: save_to.clone(),
                save_dir: save_dir.clone(),
                overwrite,
            })?;
            if started["waiting_for_view"] == true {
                loop {
                    let status = self.send(Op::Status)?;
                    if let Some(err) = status["error"].as_str() {
                        return Err(err.to_owned());
                    }
                    if status["loaded"] == true {
                        break;
                    }
                    if Instant::now() >= end {
                        return Err("Download did not start".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                started = self.send(Op::DownloadStart {
                    request_id,
                    url: url.to_owned(),
                    save_to,
                    save_dir,
                    overwrite,
                })?;
                if started["waiting_for_view"] == true {
                    return Err("Download did not start".into());
                }
            }
            let first = loop {
                let found = self.send(Op::DownloadFind {
                    id: None,
                    request_id: Some(request_id),
                })?;
                if !found.is_null() {
                    break found;
                }
                if Instant::now() >= end {
                    let _ = self.send(Op::DownloadReleasePending(request_id));
                    return Err("Download did not start".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            if !wait || first["state"] != "InProgress" {
                return Ok(first);
            }
            let Some(id) = first["id"].as_u64() else {
                return Ok(first);
            };
            return self.wait_download(id, end);
        }

        if args.get("save_to").is_some() || args.get("save_dir").is_some() {
            let save_to = match args["save_to"].as_str() {
                Some("") => Some(None),
                Some(raw) => Some(Some(crate::webview::validate_save_path(raw, false)?)),
                None => None,
            };
            let save_dir = match args["save_dir"].as_str() {
                Some("") => Some(None),
                Some(raw) => Some(Some(crate::webview::validate_save_path(raw, true)?)),
                None => None,
            };
            return self.send(Op::DownloadTarget {
                save_to,
                save_dir,
                overwrite: args["overwrite"] == true,
            });
        }

        self.send(Op::Downloads)
    }

    fn run(
        &self,
        name: &str,
        args: &Value,
        out: &mut Vec<Value>,
        progress: &mut Progress,
    ) -> Result<Option<Value>, String> {
        if matches!(name, "chart" | "chart_hover") {
            return self.chart(name, args).map(Some);
        }
        if name == "video_frames" {
            return self.video_frames(args, out);
        }
        if name == "park" {
            return self.park(args).map(Some);
        }
        if matches!(name, "watch" | "listen") {
            return self.observe(name, args, out).map(|_| None);
        }
        if name == "check" {
            return self.check(args).map(Some);
        }
        if name == "open" && args["wait"] == false {
            return Ok(None);
        }
        if name == "evaluate" || (name == "read" && args["structured"] == true) {
            return self.step(name, args, progress).map(Some);
        }
        if name == "perform" {
            let steps = args["actions"].as_array().ok_or("Provide actions")?;
            for (i, step) in steps.iter().enumerate() {
                let action = string(step, "action")?;
                progress.start(action);
                let v = self
                    .step(action, step, progress)
                    .map_err(|e| format!("Step {} ({action}) failed: {e}", i + 1))?;
                progress.completed = i + 1;
                progress.delivery = None;
                if action == "capture" {
                    out.extend(blocks(v));
                } else {
                    let mut entry = json!({"step":i+1});
                    entry["result"] = v;
                    if let Some(ignored) = ignored_in_batch(step) {
                        entry["ignored"] = ignored;
                    }
                    out.push(text(entry));
                }
            }
        } else {
            let v = self.step(name, args, progress)?;
            if name == "capture" {
                out.extend(blocks(v));
            } else if !v.is_null() {
                out.push(text(v));
            }
        }
        if matches!(
            name,
            "open"
                | "click"
                | "fill"
                | "type_text"
                | "press"
                | "go"
                | "perform"
                | "scroll"
                | "hover"
                | "drag"
                | "select"
        ) && args["snapshot"] != false
        {
            progress.phase = "snapshot";
            // A condition that was just met, or a finished navigation, already is the
            // page to show. Other input gives the page a moment to react or navigate.
            let step = args["actions"].as_array().and_then(|steps| steps.last());
            let observed = matches!(name, "open" | "go")
                || args.get("ready").is_some()
                || step.is_some_and(|s| {
                    s.get("ready").is_some() || s["action"] == "go" || s["action"] == "wait"
                });
            if !observed {
                std::thread::sleep(Duration::from_millis(100));
            }
            let mut state = self.send(Op::Status)?;
            if !matches!(name, "open" | "go")
                && state["loading"] == true
                && args.get("ready").is_none()
            {
                self.ready(args)?;
                state = self.send(Op::Status)?;
            }
            if state["dialog"].is_object() {
                return Ok(None);
            }
            let mut snapshot = json!({"changes":name!="open","limit":AUTO_SNAPSHOT_LIMIT});
            if let Some(selector) = args["ready"].get("selector") {
                snapshot["selector"] = selector.clone();
            }
            out.push(text(self.page("snapshot", &snapshot)?));
        }
        Ok(None)
    }

    fn step(&self, name: &str, args: &Value, progress: &mut Progress) -> ResultValue {
        match name {
            "open" | "wait" if args.get("ready").is_some() => self.wait_for_view(args, None),
            "open" => {
                self.ready_after(args, None, true)?;
                Ok(Value::Null)
            }
            "go" => {
                let url = string(args, "url")?;
                if let Some(unblock) = Unblock::asked(args, url) {
                    self.send(Op::Unblock(unblock))?;
                }
                let tree = self.cdp("Page.getFrameTree", json!({}))?;
                let previous = tree["frameTree"]["frame"]["loaderId"].as_str();
                let response = self.cdp("Page.navigate", json!({"url":url}))?;
                if let Some(e) = response["errorText"].as_str() {
                    return Err(self.blocked_error(url).unwrap_or_else(|| e.into()));
                }
                let old = previous.filter(|_| response["loaderId"].is_string());
                if args.get("ready").is_some() {
                    self.wait_for_view(args, old)
                } else {
                    self.ready_after(args, old, true)
                }
            }
            "read" if args.get("ready").is_some() => {
                self.wait_for_view(args, None)
                    .map_err(|e| Self::settle_error(e, args["mask"] == true, "report"))?;
                self.page(name, args)
            }
            "read" | "snapshot" | "media" => self.page(name, args),
            "select" | "scroll" => {
                progress.delivery = Some("unknown");
                let result = self.page(name, args)?;
                progress.sent();
                Ok(result)
            }
            "page_status" => self.page_markers(args),
            "wait" => {
                let mut missing = String::new();
                self.until(args, "page condition", || {
                    let v = self.page("wait", args)?;
                    if v["matched"] == true {
                        return Ok(Some(v));
                    }
                    missing = v["missing"].as_array().map_or(String::new(), |keys| {
                        keys.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
                    });
                    Ok(None)
                })
                .map_err(|e| {
                    if e.starts_with("Timed out") && !missing.is_empty() {
                        format!("{e} (not met: {missing}). {}", self.shown_instead())
                    } else {
                        e
                    }
                })
            }
            "evaluate" => self.eval(string(args, "script")?),
            "mute" => {
                let muted=args["muted"].as_bool().ok_or("Provide muted")?;
                self.send(Op::Mute(muted))?;
                Ok(json!({"muted":muted}))
            }
            "capture" if args.get("page").is_some() => self.pdf(args, true),
            "capture" => self.checked_capture(args),
            "images" => self.images(args),
            "click" | "hover" => {
                let point = self.locate_point(args)?;
                let (x, y) = (&point["x"], &point["y"]);
                if name == "hover" {
                    progress.delivery = Some("unknown");
                }
                self.cdp(
                    "Input.dispatchMouseEvent",
                    json!({"type":"mouseMoved","x":x,"y":y}),
                )?;
                if name == "click" {
                    progress.delivery = Some("unknown");
                    for kind in ["mousePressed", "mouseReleased"] {
                        self.cdp(
                            "Input.dispatchMouseEvent",
                            json!({"type":kind,"x":x,"y":y,"button":"left","clickCount":1}),
                        )?;
                    }
                }
                progress.sent();
                if args.get("ready").is_some() {
                    let mut answer = point;
                    answer["ready"] = self.wait_for_view(args, None)?;
                    return Ok(answer);
                }
                Ok(point)
            }
            "drag" => self.drag(args, progress),
            "fill" | "type_text" => {
                let mut answer = json!({});
                let mut field = None;
                if name == "fill" || args.get("element").is_some() || args.get("selector").is_some()
                {
                    field = self.focus(name, args, &mut answer)?;
                }
                let text = string(args, "text")?;
                progress.delivery = Some("unknown");
                let typed = if name == "fill" && text.is_empty() {
                    self.press(&parse_chord("Backspace")?,Duration::ZERO)?;
                    json!({"pressed":"Backspace"})
                } else {
                    self.cdp("Input.insertText", json!({"text": text}))?
                };
                progress.sent();
                if args.get("ready").is_some() {
                    answer["ready"] = self.wait_for_view(args, None)?;
                }
                if args["verify"] == true {
                    // A field can disappear during the wait. Only return the comparison
                    // result, never page-provided exception text or either field value.
                    match self.verify_edit(field.as_deref(), text) {
                        Ok(status) => answer["verification"] = json!(status),
                        Err(reason) => {
                            answer["verification"] = json!("unknown");
                            answer["verification_reason"] = json!(reason);
                        }
                    }
                }
                Ok(if answer == json!({}) { typed } else { answer })
            }
            "press" => {
                let key = key_chord(args)?;
                let chord = parse_chord(&key)?;
                let hold = Duration::from_millis(args["hold_ms"].as_u64().unwrap_or(0));
                let gap = Duration::from_millis(args["interval_ms"].as_u64().unwrap_or(0));
                let repeat = args["repeat"].as_u64().unwrap_or(1);
                for i in 0..repeat {
                    if i>0 {std::thread::sleep(gap);}
                    if self.deadline.saturating_duration_since(Instant::now()) <= hold {
                        return Err(format!("Not enough time for another press. {i} of {repeat} completed."));
                    }
                    progress.delivery = Some("unknown");
                    self.press(&chord,hold).map_err(|e|format!("Press {} of {repeat}: {e}",i+1))?;
                    progress.sent();
                }
                Ok(json!({"pressed":key,"count":repeat}))
            }
            "diagnostics" => {
                let enabled = args["enabled"].as_bool();
                if let Some(on) = enabled {
                    if on {
                        self.send(Op::Events(Some(true), true))?;
                    }
                    for domain in ["Runtime", "Network", "Log", "Page"] {
                        if !on && domain != "Network" {
                            continue;
                        }
                        self.cdp(
                            &format!("{domain}.{}", if on { "enable" } else { "disable" }),
                            json!({}),
                        )?;
                    }
                }
                let events = self.send(Op::Events(enabled.filter(|x| !*x), args["clear"] == true))?;
                Ok(diagnostics::report(events, args))
            }
            "dialog" => self.cdp("Page.handleJavaScriptDialog",json!({"accept":args["accept"],"promptText":args["text"].as_str().unwrap_or_default()})),
            "devtools" => {
                let method = string(args, "method")?;
                if (method.starts_with("Target.") || method.starts_with("Browser."))
                    && !super::guardrails::is_off(&self.who.session, super::guardrails::DEVTOOLS_SCOPE)
                {
                    return Err("Target.* and Browser.* reach other tabs and the whole browser, so the devtools_scope guardrail refuses them. Methods scoped to this tab work, and the guardrails tool switches devtools_scope off for this session.".into());
                }
                self.cdp(method, args.get("params").cloned().unwrap_or(json!({})))
            }
            _ => Err(format!("Unsupported action: {name}")),
        }
    }

    /// Retry briefly when a target is covered by a fading modal backdrop or overlay transition.
    fn locate_point(&self, target: &Value) -> ResultValue {
        let until = (Instant::now() + Duration::from_millis(600)).min(self.deadline);
        loop {
            match self.page("point", target) {
                Err(error) if error.contains("Element covered by ") && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }

    /// Recheck a unique match before focusing it.
    fn focus(
        &self,
        name: &str,
        args: &Value,
        answer: &mut Value,
    ) -> Result<Option<String>, String> {
        let target = json!({"element":args["element"],"selector":args["selector"],
            "verify":args["verify"]});
        let first = self.page(name, &target)?;
        let Some(next) = first["retry"].as_str() else {
            return Ok(first["field"].as_str().map(str::to_owned));
        };
        let retry = json!({"element":next,"retry":false,"retry_from":first["target"]["element"],
            "verify":args["verify"]});
        match self.interruptible_page(name, &retry)? {
            Some(focused) => {
                answer["retargeted"] = json!({"from":first["target"],"to":next,
                    "reason":"The requested field was hidden"});
                Ok(focused["field"].as_str().map(str::to_owned))
            }
            None => {
                let report = json!({"target":first["target"],"matches":first["matches"],
                    "match_count":first["match_count"],"omitted_matches":first["omitted_matches"]});
                Err(format!(
                    "Cannot focus element. The visible match {next} was not tried because the job stopped: {report}"
                ))
            }
        }
    }

    fn verify_edit(&self, field: Option<&str>, text: &str) -> Result<&'static str, &'static str> {
        let field = field.ok_or("Field is protected or unavailable for comparison")?;
        let check = json!({"element":field,"expected":text});
        match self.interruptible_page("verify_edit", &check) {
            Ok(Some(value)) if value == "matched" => Ok("matched"),
            Ok(Some(value)) if value == "changed" => Ok("changed"),
            Ok(Some(_)) => Err("The original field is no longer available for comparison"),
            Ok(None) => Err("The user stopped the edit"),
            Err(_) => Err("The field comparison failed after input was sent"),
        }
    }

    fn press(&self, chord: &Chord, hold: Duration) -> Result<(), String> {
        let Chord {
            key,
            modifiers,
            code,
            text,
        } = chord;
        for kind in ["keyDown", "keyUp"] {
            if kind == "keyUp" && !hold.is_zero() {
                std::thread::sleep(
                    hold.min(self.deadline.saturating_duration_since(Instant::now())),
                );
            }
            self.cdp(
                "Input.dispatchKeyEvent",
                json!({"type":kind,"key":key,"modifiers":modifiers,"windowsVirtualKeyCode":code,
                "text":if kind=="keyDown" && modifiers&7==0 {text}else{""}}),
            )?;
        }
        Ok(())
    }

    fn capture(&self, args: &Value) -> ResultValue {
        if let Some(ms) = args["stable_ms"].as_u64().filter(|n| *n > 0) {
            return self.stable_capture(args, Duration::from_millis(ms));
        }
        let has_clip = args.get("selector").is_some()
            || args.get("element").is_some()
            || args.get("region").is_some();
        // Plain viewport captures must not enable captureBeyondViewport, which can trigger a
        // temporary resize/reflow on hidden tabs.
        let mut params =
            json!({"format":"png","fromSurface":true,"captureBeyondViewport":has_clip});
        if has_clip {
            params["clip"] = self.page("clip", args)?;
        }
        let v = self.cdp("Page.captureScreenshot", params)?;
        let data = v["data"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("No frame was available")?;
        Ok(json!({"type":"image","mimeType":"image/png","data":data}))
    }
}

/// Drops trailing V8 `<anonymous>` stack frames produced by Tachyon's injected page scripts.
fn strip_anonymous_stack(desc: &str) -> &str {
    let Some((first, rest)) = desc.split_once('\n') else {
        return desc;
    };
    if rest
        .lines()
        .all(|line| line.trim_start().starts_with("at ") && line.contains("<anonymous>:"))
    {
        first.trim_end()
    } else {
        desc
    }
}

pub fn diagnostic(method: &str, params: &[u8]) -> Option<Value> {
    if !matches!(
        method,
        "Network.requestWillBeSent"
            | "Network.responseReceived"
            | "Network.loadingFailed"
            | "Runtime.consoleAPICalled"
            | "Runtime.exceptionThrown"
            | "Log.entryAdded"
            | "Page.javascriptDialogOpening"
    ) {
        return None;
    }
    let v: Value = serde_json::from_slice(params).ok()?;
    // What the event loses here is gone, so count it beside what is kept.
    let cut = std::cell::Cell::new(0);
    let short = |raw: &str| {
        let raw = diagnostics::clean(raw);
        cut.set(cut.get() + raw.chars().count().saturating_sub(512));
        raw.chars().take(512).collect::<String>()
    };
    let field = |v: &Value| short(v.as_str().unwrap_or_default());
    let mut place = None;
    let mut arguments = 0;
    let detail = match method {
        "Network.requestWillBeSent" => {
            let mut detail = json!({"method":v["request"]["method"],"url":diagnostics::url(&v["request"]["url"])});
            if diagnostics::url_truncated(&v["request"]["url"]) {
                detail["url_truncated"] = json!(true);
            }
            // Page loads keep how and why they happened, for a visitor's redirect chain.
            if v["type"] == "Document" {
                detail["document"] = json!(true);
                detail["frame"] = json!(field(&v["frameId"]));
                if let Some(status) = v["redirectResponse"]["status"].as_u64() {
                    detail["redirect"] = json!(status);
                }
                if let Some(reason) = v["request"]["url"]
                    .as_str()
                    .and_then(diagnostics::navigation_reason)
                {
                    detail["reason"] = json!(reason);
                }
            }
            detail
        }
        "Network.responseReceived" => {
            diagnostics::response(&v["response"], v["type"] == "Document")
        }
        "Network.loadingFailed" => json!(field(&v["errorText"])),
        "Runtime.consoleAPICalled" => {
            let args = v["args"].as_array()?;
            arguments = args.len().saturating_sub(6);
            place = diagnostics::place(&v["stackTrace"]["callFrames"][0]);
            json!({"level":v["type"],"values":args.iter().take(6).map(|a| a.get("value").map_or_else(|| field(&a["description"]), |v| short(&v.to_string()))).collect::<Vec<_>>()})
        }
        "Runtime.exceptionThrown" => {
            let exception = &v["exceptionDetails"];
            place = diagnostics::place(&exception["stackTrace"]["callFrames"][0])
                .or_else(|| diagnostics::place(exception));
            json!(field(&v["exceptionDetails"]["exception"]["description"]))
        }
        "Log.entryAdded" => json!(field(&v["entry"]["text"])),
        _ => json!(field(&v["message"])),
    };
    let mut event = json!({"event":method,"id":v["requestId"],"detail":detail});
    if let Some(place) = place {
        event["at"] = json!(place);
    }
    if cut.get() > 0 {
        event["characters_omitted"] = json!(cut.get());
    }
    if arguments > 0 {
        event["arguments_omitted"] = json!(arguments);
    }
    diagnostics::clean_fields(&mut event);
    Some(event)
}
