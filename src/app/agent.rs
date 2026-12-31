//! Agent activity and ownership. A session's tabs stay with that session.
use super::*;
use crate::mcp::agent::{CleanupOptions, Command, Identity, Op, TabScope, STOPPED};
use serde_json::{json, Value};

pub(super) const CONFIRM_CLOSE: &str =
    "User tab kept open. Retry with force=true to close it and risk losing unsaved changes";

pub(super) fn id_base() -> u64 {
    // Don't retarget old tool calls after a restart. Keep IDs exact in JavaScript.
    let mut bytes = [0; 4];
    getrandom::getrandom(&mut bytes).expect("tab ID entropy");
    // Slint suggestion rows carry signed 32-bit IDs.
    u64::from(u32::from_ne_bytes(bytes) & 0x3fff_ffff) + 1
}

// An inspector read can use the document even when its task queues are
// frozen. Keep the strongest request until all overlapping calls finish.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum PageWork {
    #[default]
    Inspect,
    RunHidden,
    Draw,
}

#[derive(Default)]
struct BoostCancels(Vec<crate::memory::RendererBoostCancel>);

impl BoostCancels {
    fn push(&mut self, cancel: crate::memory::RendererBoostCancel) {
        self.0.push(cancel);
    }

    fn release_all(&mut self) {
        for cancel in std::mem::take(&mut self.0) {
            cancel.release();
        }
    }
}

impl Drop for BoostCancels {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[derive(Default)]
pub(super) struct Activity {
    pub owner: Option<Identity>,
    /// Direct DevTools clients do not bracket work with native Begin/End.
    pub direct_cdp: bool,
    pub canvas: bool,
    pub board: Option<Box<canvas::Board>>,
    pub important: bool,
    pub takeover_reason: Option<&'static str>,
    pub load_error: Option<String>,
    pub previous_tab: Option<TabId>,
    /// Last site host reported to (or requested by) the owning agent on this tab.
    last_reported_host: Option<String>,
    /// Cross-site redirect observed after the requested/last-reported host, cleared on next reply.
    pending_redirect: Option<Value>,
    /// Downloads started on this tab since the last reply, cleared once surfaced.
    pending_downloads: Vec<Value>,
    pending_downloads_omitted: usize,
    /// Sticky download directory for page-triggered downloads on this untouched agent tab.
    pub(super) tab_download_dir: Option<(PathBuf, bool)>,
    /// One-shot destination file path for the next page-triggered download on this tab.
    pub(super) next_download_target: Option<(PathBuf, bool)>,
    review: Option<Box<str>>,
    /// Where the owner parked this tab, until the tab is used again.
    parked: Option<Value>,
    last_user: Option<Instant>,
    idle_since: Option<Instant>,
    pub user_kept: bool,
    input: Option<Instant>,
    /// Agent input that its page has yet to report, by kind.
    injected: Vec<(Instant, &'static str)>,
    started: Option<Instant>,
    actor: Option<Identity>,
    action: String,
    pub generation: u64,
    running: usize,
    page_work: PageWork,
    boost_cancels: BoostCancels,
}

impl Tab {
    fn other_agent(&self, who: Option<&Identity>) -> bool {
        self.agent && !who.is_some_and(|who| self.work.mine(who))
    }

    // Both listings use an allowlist before looking up any page or task details.
    pub(super) fn limited_status(&self, who: Option<&Identity>) -> Option<Value> {
        self.other_agent(who).then(|| {
            json!({
                "owner":self.work.owner(true), "working":self.work.busy(),
                "loaded":self.view.is_some(), "loading":self.loading || self.creating,
                "suspended":self.suspended,
            })
        })
    }

    pub(super) fn check_session(&self, who: Option<&Identity>) -> Result<(), String> {
        if self.other_agent(who) {
            return Err("Use a tab opened by this session".into());
        }
        Ok(())
    }
}

/// How long a page may take to report an agent's input.
const INJECTED: Duration = Duration::from_millis(120);
const ANY_INPUT: &str = "any";

impl Activity {
    /// An agent's `tab` as the session keeps it for the next run.
    pub(super) fn saved(&self, tab: &Tab, owner: &Identity) -> storage::AgentTab {
        storage::AgentTab {
            id: tab.id,
            owner: owner.clone(),
            group: if tab.group == owner.session {
                String::new()
            } else {
                tab.group.clone()
            },
            direct_cdp: self.direct_cdp,
            opener: tab.opener,
            muted: tab.muted,
            important: self.important,
            review: self.review.as_deref().map(str::to_owned),
            parked: self.parked.clone().unwrap_or_default(),
            loose: tab.loose,
        }
    }

    /// An agent's tab back after a restart: idle, its owner's, kept for the user if they had used it,
    /// and remembering the ID it had.
    pub(super) fn restored(saved: storage::AgentTab) -> Self {
        Self {
            owner: Some(saved.owner),
            direct_cdp: saved.direct_cdp,
            important: saved.important,
            takeover_reason: saved.important.then_some("restored_important"),
            user_kept: saved.important,
            idle_since: Some(Instant::now()),
            previous_tab: Some(saved.id),
            review: saved.review.map(Into::into),
            parked: Some(saved.parked).filter(|place| !place.is_null()),
            ..Self::default()
        }
    }

    pub fn popup(&self) -> Self {
        Self {
            owner: self.owner.clone(),
            direct_cdp: self.direct_cdp,
            important: self.important,
            takeover_reason: self.takeover_reason,
            user_kept: self.user_kept,
            started: Some(Instant::now()),
            tab_download_dir: (!self.important || self.canvas)
                .then(|| self.tab_download_dir.clone())
                .flatten(),
            ..Default::default()
        }
    }

    pub fn owner(&self, agent: bool) -> &str {
        self.owner
            .as_ref()
            .map_or(if agent { "unassigned" } else { "user" }, |o| &o.name)
    }

    pub(super) fn mine(&self, who: &Identity) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|o| o.session == who.session)
    }

    pub(super) fn cleanup(&self, who: &Identity) -> bool {
        self.mine(who) && self.review.is_none() && !self.canvas && !self.important && !self.busy()
    }

    fn keep_reason(&self, options: CleanupOptions, unsaved: bool) -> Option<&'static str> {
        if self.busy() {
            return Some("working");
        }
        if self.user_kept {
            return Some("user_kept");
        }
        if self.important && unsaved {
            return Some("unsaved_input");
        }
        if self.important && !options.include_interacted {
            return Some("user_interacted");
        }
        if self.canvas && !options.include_canvas {
            return Some("canvas");
        }
        if self.review.is_some() && !options.include_review {
            return Some("review");
        }
        if options.idle_seconds > 0
            && self
                .idle_since
                .or(self.started)
                .max(self.last_user)
                .is_none_or(|t| t.elapsed().as_secs() < options.idle_seconds)
        {
            return Some("recent_activity");
        }
        None
    }

    pub(super) fn untouched_and_owned_by(&self, who: &Identity) -> bool {
        self.mine(who) && !self.important
    }

    fn set_review(&mut self, who: &Identity, keep: bool) -> Result<(), String> {
        if !self.mine(who) {
            return Err("Only the session that opened this tab can change its review hold".into());
        }
        self.review = keep.then(|| who.label.as_str().into());
        Ok(())
    }

    pub fn busy(&self) -> bool {
        self.running > 0
    }

    pub(super) fn held_for_review(&self) -> bool {
        self.review.is_some()
    }

    pub fn needs_frames(&self) -> bool {
        self.page_work == PageWork::Draw
    }

    /// The hover card's first line: who is doing what, then the group's current `label`.
    pub(super) fn summary(&self, agent: bool, label: &str) -> String {
        if !agent && !self.busy() {
            return String::new();
        }
        let owner = self.owner(agent);
        let activity = if self.busy() {
            let actor = self.actor.as_ref().map_or(owner, |a| &a.name);
            if actor != owner {
                format!("{actor} is working in {owner}'s tab")
            } else {
                let action = match self.action.as_str() {
                    "read" | "snapshot" => "reading",
                    "open" | "go" | "check" => "loading",
                    "watch" => "watching",
                    "canvas" => "updating canvas",
                    "listen" => "listening",
                    "capture" | "canvas-capture" => "taking a screenshot",
                    "fill" | "type_text" | "press" => "typing",
                    "click" => "clicking",
                    "wait" => "waiting",
                    "diagnostics" => "inspecting",
                    _ => "working",
                };
                format!("{owner} is {action}")
            }
        } else {
            format!("{owner} is idle")
        };
        if label.is_empty() {
            activity
        } else {
            format!("{activity}   {label}")
        }
    }

    pub(super) fn detail(&self, muted: bool) -> String {
        if self.owner.is_none() && !self.busy() {
            return String::new();
        }
        let age = self
            .started
            .map(|s| {
                let minutes = s.elapsed().as_secs() / 60;
                if minutes == 0 {
                    "Opened just now".to_owned()
                } else {
                    format!("Opened {minutes} min ago")
                }
            })
            .unwrap_or_default();
        let volume = if muted { "Muted" } else { "Sound on" };
        let note = if self.canvas {
            "Canvas stays open"
        } else if self.important {
            "Kept for you"
        } else if self.busy() {
            "Right-click to stop"
        } else {
            "Right-click to keep"
        };
        format!("{volume}   {age}   {note}")
    }

    pub(super) fn interrupt(&mut self) {
        self.generation += 1;
        self.running = 0;
        self.page_work = PageWork::Inspect;
        self.input = None;
        self.injected.clear();
        self.action.clear();
        self.boost_cancels.release_all();
    }

    pub fn injecting(&self) -> bool {
        self.input.is_some_and(|t| t.elapsed() < INJECTED)
    }

    /// Notes what the page will report as input because of this call, so that the user's own
    /// press right beside it still counts as theirs.
    fn note_input(&mut self, method: &str, params: &Value) {
        if !method.starts_with("Input.") {
            return;
        }
        let kind = match (method, params["type"].as_str().unwrap_or_default()) {
            ("Input.dispatchDragEvent", _) | ("Input.dispatchMouseEvent", "mouseMoved") => return,
            ("Input.dispatchMouseEvent", "mousePressed") => Some("pointerdown"),
            ("Input.dispatchMouseEvent", "mouseWheel") => Some("wheel"),
            ("Input.dispatchKeyEvent", "keyDown" | "rawKeyDown") => Some("keydown"),
            ("Input.dispatchMouseEvent" | "Input.dispatchKeyEvent" | "Input.insertText", _) => None,
            // Touch, gestures and the like report several kinds.
            _ => Some(ANY_INPUT),
        };
        let now = Instant::now();
        self.input = Some(now);
        self.injected.retain(|(at, _)| at.elapsed() < INJECTED);
        self.injected.extend(kind.map(|kind| (now, kind)));
    }

    /// Whether an agent caused this input. Each press or key of an agent accounts for one report.
    pub(super) fn takes_injected(&mut self, kind: &str) -> bool {
        self.injected.retain(|(at, _)| at.elapsed() < INJECTED);
        if let Some(i) = self.injected.iter().position(|(_, k)| *k == kind) {
            self.injected.remove(i);
            return true;
        }
        self.injected.iter().any(|(_, k)| *k == ANY_INPUT)
    }

    fn begin(&mut self, who: Identity, action: String) {
        self.page_work = self.page_work.max(match action.as_str() {
            "read" | "snapshot" | "page_status" | "chart" => PageWork::Inspect,
            "diagnostics" | "mute" => PageWork::RunHidden,
            _ => PageWork::Draw,
        });
        let action = action.strip_suffix("_ready").unwrap_or(&action).to_owned();
        if action != "park" {
            self.parked = None;
        }
        self.running += 1;
        self.actor = Some(who);
        self.action = action;
    }

    /// Only work that needed the page running renews its idle grace period.
    fn end(&mut self) -> bool {
        self.running = self.running.saturating_sub(1);
        if self.busy() {
            return false;
        }
        self.boost_cancels.release_all();
        self.idle_since = Some(Instant::now());
        std::mem::take(&mut self.page_work) != PageWork::Inspect
    }

    pub(super) fn note_url_change(&mut self, new_url: &str) {
        let Some(new_host) = url_input::host_slice(new_url) else {
            return;
        };
        let Some(prev_host) = self.last_reported_host.as_deref() else {
            self.last_reported_host = Some(new_host.to_ascii_lowercase());
            return;
        };
        if !same_site_host(prev_host, new_host) {
            let mut redirect = json!({
                "from_host": prev_host,
                "to_host": new_host,
            });
            report_url(&mut redirect, "to_url", new_url);
            if let Some(reason) = mcp::agent::diagnostics::navigation_reason(new_url) {
                redirect["reason"] = json!(reason);
            }
            self.pending_redirect = Some(redirect);
        }
    }

    pub(super) fn note_requested_url(&mut self, url: &str) {
        self.last_reported_host = url_input::host_of(url);
    }

    pub(super) fn note_download(
        &mut self,
        id: u64,
        path: &str,
        state: DownloadState,
        total: i64,
        error: Option<&str>,
    ) {
        if let Some(existing) = self.pending_downloads.iter_mut().find(|d| d["id"] == id) {
            if !path.is_empty() {
                existing["path"] = json!(path);
            }
            existing["state"] = json!(state);
            existing["total"] = json!(total);
            if let Some(err) = error {
                existing["error"] = json!(err);
            }
            return;
        }
        if self.pending_downloads.len() >= 8 {
            self.pending_downloads_omitted += 1;
            return;
        }
        let mut entry = json!({
            "id": id,
            "path": path,
            "state": state,
            "total": total,
        });
        if let Some(err) = error {
            entry["error"] = json!(err);
        }
        self.pending_downloads.push(entry);
    }

    fn take_tab_notices(&mut self, current_url: &str, status: &mut Value) {
        if let Some(redirect) = self.pending_redirect.take() {
            // The adjacent status must not put a stripped token back into the same reply.
            if let Some(Value::String(url)) = status.get_mut("url").map(Value::take) {
                report_url(status, "url", &url);
            }
            status["cross_site_redirect"] = redirect;
        }
        if !self.pending_downloads.is_empty() {
            let list = Value::Array(std::mem::take(&mut self.pending_downloads));
            let omitted = std::mem::take(&mut self.pending_downloads_omitted);
            if omitted > 0 {
                status["downloads_started_omitted"] = json!(omitted);
            }
            status["downloads_started"] = list;
        }
        if let Some(host) = url_input::host_slice(current_url) {
            if self.last_reported_host.as_deref() != Some(host) {
                self.last_reported_host = Some(host.to_ascii_lowercase());
            }
        }
    }

    fn status(&self, tab: &Tab, who: &Identity, task: &str) -> Value {
        let mine = self.mine(who);
        let owner_relation = if self.important {
            "user"
        } else if mine {
            "mine"
        } else if !tab.agent {
            "user"
        } else {
            "other"
        };
        json!({
            "tab":tab.id, "owner":self.owner(tab.agent), "mine":mine,
            "owner_relation":owner_relation, "private":tab.private,
            "session":mine.then_some(&who.session),
            "task":(!task.is_empty()).then_some(task),
            "important":self.important,
            "takeover_reason":self.takeover_reason,
            "user_interacted_ms_ago":self.last_user.map(|t| t.elapsed().as_millis()),
            "actor":self.actor.as_ref().map(|a| &a.name),
            "action":self.action, "working":self.busy(),
            "opened_seconds_ago":self.started.map(|t| t.elapsed().as_secs()),
            "opener":tab.opener, "url":tab.url, "title":tab.title, "muted":tab.muted,
            "speaker_muted":tab.view.as_ref().and_then(WebView::speaker_muted),
            "playing":tab.audible, "loaded":tab.view.is_some(), "loading":tab.loading || tab.creating,
            "http_status":tab.http_status,
            "dialog":tab.view.as_ref().and_then(WebView::dialog),
            // What the site showed or asked for instead of a notification for the user.
            "notifications":(!tab.notify_notes.is_empty()).then_some(&tab.notify_notes),
            "error":self.load_error, "generation":self.generation, "parked":self.parked,
            "blocked_page":tab.blocked.as_ref().map(BlockedSite::agent_json),
            "blocked":Some(tab.blocks.page()).filter(|p| !p.is_empty()).map(|p| p.to_json()),
        })
    }
}

impl Tab {
    pub(super) fn canvas_source_changed(&mut self, url: &str) {
        if self.work.canvas && url != mcp::agent::canvas::URL {
            // A link or script can leave a Canvas after review input without
            // going through user_navigation.
            if self.work.important {
                self.work.interrupt();
            }
            self.work.canvas = false;
        }
    }

    fn user_input(&mut self, navigating: bool, reason: &'static str) -> bool {
        self.work.last_user = Some(Instant::now());
        if !self.agent {
            return false;
        }
        if navigating || reason == "user_stopped" || (!self.work.important && !self.work.canvas) {
            if let Some(view) = &self.view {
                view.cancel_retry();
            }
            self.work.interrupt();
        }
        if self.work.takeover_reason.is_none()
            || matches!(reason, "user_stopped" | "user_kept" | "user_navigation")
        {
            self.work.takeover_reason = Some(reason);
        }
        !std::mem::replace(&mut self.work.important, true)
    }

    pub(super) fn require_closable(&self, who: &Identity, force: bool) -> Result<(), String> {
        self.check_session(Some(who))?;
        if !force && (!self.agent || self.work.important) {
            return Err(CONFIRM_CLOSE.into());
        }
        Ok(())
    }
}

#[derive(Default)]
struct RendererTabs {
    main: HashMap<TabId, u32>,
    sharing: HashMap<u32, RendererSharing>,
}

#[derive(Default)]
struct RendererSharing {
    listed: std::collections::BTreeMap<TabId, String>,
    unlisted: bool,
}

impl RendererTabs {
    fn eligible(tab: &Tab, who: &Identity) -> bool {
        // A tab the user has taken over still remembers its original agent.
        tab.agent && tab.work.untouched_and_owned_by(who)
    }

    fn record(&mut self, tab: &Tab, who: &Identity, (main, clients): (Option<u32>, Vec<u32>)) {
        let report = Self::eligible(tab, who);
        if let Some(client) = main.filter(|_| report) {
            self.main.insert(tab.id, client);
        }
        // Each view supplies distinct clients, including subframes. For a
        // non-reportable tab retain only the fact that a process is shared.
        for client in clients {
            let sharing = self.sharing.entry(client).or_default();
            if let Some(owner) = tab.work.owner.as_ref().filter(|_| report) {
                sharing.listed.insert(tab.id, owner.session.clone());
            } else {
                sharing.unlisted = true;
            }
        }
    }

    fn details(&self, tab: &Tab, who: &Identity, row: &mut Value) {
        if !Self::eligible(tab, who) {
            return;
        }
        row["last_resume"] = json!(tab.last_resume);
        let client = self.main.get(&tab.id);
        if let Some(client) = client {
            let sharing = &self.sharing[client];
            if sharing.unlisted {
                // Never pass a process lookup key for a mixed renderer.
                row["shared_with_hidden"] = json!(true);
                return;
            }
            row["renderer_shared"] = json!(sharing.listed.len() > 1);
            row["renderer_shared_with_tabs"] = json!(sharing.listed.len() - 1);
        }
        row["renderer_client"] = json!(client);
    }
}

/// CEF can continue reporting progress after the source tab has gone away.
#[derive(serde::Serialize)]
pub(super) struct Download {
    #[serde(skip)]
    pub(super) owner: String,
    #[serde(skip)]
    request_id: Option<u64>,
    pub(super) id: u64,
    tab: TabId,
    pub(super) state: DownloadState,
    path: String,
    received: i64,
    total: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url_redacted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn sanitize_download_url(raw: &str) -> (Option<String>, Option<bool>) {
    if raw.is_empty() {
        return (None, None);
    }
    if let Some((prefix, _)) = raw
        .starts_with("data:")
        .then(|| raw.split_once(','))
        .flatten()
    {
        if raw.len() > 128 {
            return (Some(format!("{prefix},...")), Some(true));
        }
        return (Some(raw.to_owned()), None);
    }
    let clean = mcp::agent::diagnostics::redact_url(raw);
    let redacted = (clean.as_deref() != Some(raw)).then_some(true);
    (clean, redacted)
}

fn record_cancel(cancel: Option<&McpCancel>, view: &WebView, tab_id: TabId, cdp_id: Option<i32>) {
    if let (Some(cancel), Some(id)) = (cancel, cdp_id) {
        if !cancel.record(tab_id, id) {
            view.cancel_cdp(id);
        }
    }
}

impl App {
    pub(super) fn refresh_agent_activity(&self, idx: usize) {
        let tab = &self.tabs[idx];
        if idx != self.active && tab.agent {
            if let Some(view) = &tab.view {
                view.set_visibility(tab.background_visibility());
            }
        } else if idx == self.active && self.occluded && !self.minimized {
            if let Some(view) = &tab.view {
                view.set_visibility(self.active_occluded_visibility());
            }
        }
        self.update_power_throttling();
        self.refresh_tabs();
    }

    pub(super) fn user_touch(&mut self, idx: usize) {
        self.record_user_input(idx, false, "user_input");
    }

    pub(super) fn user_touch_reason(&mut self, idx: usize, reason: &'static str) {
        self.record_user_input(idx, false, reason);
    }

    pub(super) fn user_navigation(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.autofill.note_user_navigation();
            if tab.view.is_some() {
                tab.clear_exited_unresponsive();
            }
        }
        self.record_user_input(idx, true, "user_navigation");
    }

    fn record_user_input(&mut self, idx: usize, navigating: bool, reason: &'static str) {
        if self
            .tabs
            .get_mut(idx)
            .is_some_and(|tab| tab.user_input(navigating, reason))
        {
            let tab = &mut self.tabs[idx];
            if !tab.work.canvas {
                tab.work.tab_download_dir = None;
                tab.work.next_download_target = None;
                if let Some(view) = &tab.view {
                    view.set_agent_auto_download(false);
                }
            }
            // User interaction restores the site's own behavior, autoplay included.
            if let Some(view) = &self.tabs[idx].view {
                view.execute_script("window[Symbol.for('tachyon.ended.v1')]?.off()", |_| {});
            }
            self.session_dirty = true;
            self.refresh_tabs();
        }
    }

    /// Agent tabs keep their place between commands: a finished player never hands the
    /// site its ended event. The user's tabs, and agent tabs once they use them, are left alone.
    pub(super) fn hold_media_end(&self, idx: usize) {
        let tab = &self.tabs[idx];
        if let (true, false, Some(view)) = (tab.agent, tab.work.important, &tab.view) {
            view.execute_script(include_str!("../mcp/agent/ended.js"), |_| {});
        }
    }

    pub(super) fn record_download(&mut self, item: &webview::DownloadUpdate) -> bool {
        let previous = self
            .download_history
            .iter()
            .position(|d| d.id == item.id)
            .and_then(|i| self.download_history.remove(i));
        let is_new = previous.is_none();
        let (
            owner,
            request_id,
            mut saved_path,
            mut mime_type,
            mut url,
            mut url_redacted,
            mut error,
        ) = match previous {
            // A transfer already underway keeps its original owner across takeover.
            Some(d) => (
                d.owner,
                d.request_id.or(item.request_id),
                d.path,
                d.mime_type,
                d.url,
                d.url_redacted,
                d.error,
            ),
            None => {
                let owner = if let Some(explicit) = &item.explicit_owner {
                    explicit.clone()
                } else {
                    let Some(owner) = self
                        .all_tabs()
                        .find(|t| t.id == item.tab && (!t.work.important || t.work.canvas))
                        .and_then(|t| t.work.owner.as_ref())
                    else {
                        // Personal and unattributable downloads stay out of MCP.
                        return false;
                    };
                    owner.session.clone()
                };
                (
                    owner,
                    item.request_id,
                    String::new(),
                    String::new(),
                    None,
                    None,
                    None,
                )
            }
        };
        if !item.path.is_empty() && saved_path != item.path {
            item.path.clone_into(&mut saved_path);
        }
        if !item.mime_type.is_empty() {
            item.mime_type.clone_into(&mut mime_type);
        }
        if !item.url.is_empty() {
            let (clean, redacted) = sanitize_download_url(&item.url);
            url = clean;
            url_redacted = redacted;
        }
        if let Some(err) = &item.error {
            error = Some(err.clone());
        }
        if request_id.is_none() {
            if let Some(t) = self.all_tabs_mut().find(|t| t.id == item.tab && t.agent) {
                if is_new {
                    // One-shot save_to was consumed by WebView in on_before_download.
                    t.work.next_download_target = None;
                }
                if is_new || t.work.pending_downloads.iter().any(|d| d["id"] == item.id) {
                    t.work.note_download(
                        item.id,
                        &saved_path,
                        item.state,
                        item.total,
                        error.as_deref(),
                    );
                }
            }
        }
        self.download_history.push_front(Download {
            owner,
            request_id,
            id: item.id,
            tab: item.tab,
            state: item.state,
            path: saved_path,
            received: item.received,
            total: item.total,
            mime_type,
            url,
            url_redacted,
            error,
        });
        self.download_history.truncate(100);
        true
    }

    pub(super) fn agent_command(
        &mut self,
        cmd: Command,
        answer: McpAnswer,
        cancel: Option<&McpCancel>,
    ) {
        let result = self.agent_op(cmd, &answer, cancel);
        if let Some(result) = result.transpose() {
            let _ = answer.send(result);
        }
    }

    fn agent_op(
        &mut self,
        cmd: Command,
        answer: &McpAnswer,
        cancel: Option<&McpCancel>,
    ) -> Result<Option<Value>, String> {
        let Command {
            who,
            tab,
            generation,
            op,
            include_notices,
        } = cmd;
        match op {
            Op::RequestApproval(reason, seconds) => {
                self.request_approval(&who, reason, seconds, answer.clone())?;
                return Ok(None);
            }
            Op::Autofill(args) => {
                return self.mcp_autofill(&who, &args, answer);
            }
            Op::Tabs { scope, details } => {
                let mut tabs = Vec::new();
                let listed = |t: &Tab| match scope {
                    TabScope::All => true,
                    TabScope::Mine => t.work.mine(&who),
                    TabScope::Agents => t.agent,
                    TabScope::User => !t.agent,
                };
                let mut renderers = RendererTabs::default();
                if details {
                    for t in self.all_tabs() {
                        if let Some(view) = &t.view {
                            renderers.record(t, &who, view.renderer_clients());
                        }
                    }
                }
                for slot in self.windows() {
                    let (id, list, selected, ui) = (slot.win, &slot.tabs, slot.active, &slot.ui);
                    let visibility = details.then(|| {
                        let window = ui.window();
                        let minimized = window.is_minimized();
                        (minimized, window.is_visible() && !minimized)
                    });
                    for (i, t) in list.iter().enumerate() {
                        if !listed(t) {
                            continue;
                        }
                        if let Some(mut row) = t.limited_status(Some(&who)) {
                            row["tab"] = json!(t.id);
                            row["mine"] = json!(false);
                            row["limited"] = json!("other_session");
                            tabs.push(row);
                            continue;
                        }
                        let mut v = t.work.status(t, &who, &self.task_of(t));
                        v["active"] = json!(i == selected);
                        v["suspended"] = json!(t.suspended);
                        if i == selected && t.work.mine(&who) && page_of(&t.url) == Page::Settings {
                            let section = ui.get_settings_section();
                            v["settings_section"] = json!(SETTINGS_SECTIONS
                                .iter()
                                .find(|s| s.0 == section)
                                .map(|s| s.1));
                        }
                        if let Some(old) = t.work.previous_tab {
                            v["previous_tab"] = json!(old);
                        }
                        v["window"] = json!(id);
                        v["focused"] = json!(id == self.focused && i == selected);
                        if t.work.canvas {
                            v["canvas"] = json!(true);
                        }
                        if let Some((minimized, shown)) = visibility {
                            renderers.details(t, &who, &mut v);
                            v["minimized"] = json!(minimized);
                            v["visible"] = json!(shown && i == selected);
                            v["position"] = json!(i + 1);
                            v["unsaved_input"] = json!(t.unsaved);
                            if t.work.mine(&who) {
                                v["kept_reason"] =
                                    json!(t.work.keep_reason(CleanupOptions::default(), t.unsaved));
                            }
                            v["review_label"] = json!(t.work.review);
                            v["restart"] = json!(
                                t.restart_scope(self.forget_session, self.cfg.restore_session)
                            );
                            if t.agent && !t.pinned {
                                v["group_expanded"] = json!(self.group_expanded(&t.group));
                            }
                            if let Some(slot) = desk::slot(&t.url) {
                                let active = i == selected && ui.get_desk_slot() == slot;
                                v["desk"] = json!({
                                    "slot":slot,
                                    "name":desk::saved_name(slot).to_string(),
                                    "viewer":if active {ui.get_desk_mode().to_string()} else {"inactive".to_owned()},
                                    "viewer_error":active && !ui.get_desk_error().is_empty(),
                                    "capture":"Use desk_capture for this native viewer"
                                });
                            }
                        }
                        tabs.push(v);
                    }
                }
                let mut listing = json!({"session":who.session, "tabs":tabs});
                if details {
                    // Private to the request thread. Include subframe participants once
                    // per process, even if they have a different main renderer.
                    let participants: HashMap<_, _> = renderers
                        .sharing
                        .into_iter()
                        .filter(|(_, s)| !s.unlisted)
                        .map(|(client, s)| (client, s.listed))
                        .collect();
                    listing["renderer_participants"] = json!(participants);
                }
                return Ok(Some(listing));
            }
            Op::Review(keep) => {
                let t = self
                    .all_tabs_mut()
                    .find(|t| Some(t.id) == tab && t.agent)
                    .ok_or("Choose an existing agent tab")?;
                t.work.set_review(&who, keep)?;
                let reply = json!({"tab":t.id,"kept_for_review":keep,"review_label":t.work.review,"unsaved_input":t.unsaved});
                self.session_dirty = true;
                return Ok(Some(reply));
            }
            Op::Downloads => {
                return Ok(Some(json!(self
                    .download_history
                    .iter()
                    .filter(|d| d.owner == who.session && tab.is_none_or(|t| d.tab == t))
                    .collect::<Vec<_>>())))
            }
            Op::DownloadCancel(id) => {
                return self.cancel_agent_download(&who, id).map(Some);
            }
            Op::DownloadFind { id, request_id } => {
                let found = self.download_history.iter().find(|d| {
                    d.owner == who.session
                        && id.is_none_or(|want| d.id == want)
                        && request_id.is_none_or(|want| d.request_id == Some(want))
                        && tab.is_none_or(|t| d.tab == t)
                });
                return Ok(Some(found.map_or(Value::Null, |d| json!(d))));
            }
            Op::DownloadReleasePending(request_id) => {
                for t in self.all_tabs() {
                    if let Some(view) = &t.view {
                        view.cancel_pending_url_download(request_id);
                    }
                }
                return Ok(Some(Value::Null));
            }
            Op::Cleanup(options) => {
                let mut kept = Vec::new();
                let mut reasons = Vec::new();
                let mut reviews = Vec::new();
                let ids: Vec<_> = self
                    .all_tabs()
                    .filter_map(|t| {
                        if !t.agent || !t.work.mine(&who) {
                            return None;
                        }
                        if let Some(reason) = t.work.keep_reason(options, t.unsaved) {
                            reasons.push(json!({"tab":t.id,"reason":reason}));
                            if let Some(label) = &t.work.review {
                                reviews.push(
                                    json!({"tab":t.id,"label":label,"unsaved_input":t.unsaved}),
                                );
                            }
                            kept.push(t.id);
                            None
                        } else {
                            Some(t.id)
                        }
                    })
                    .collect();
                if options.preview {
                    return Ok(Some(
                        json!({"preview":true,"would_close":ids,"closed":[],"kept":reasons,"kept_important_or_busy":kept,"kept_for_review":reviews}),
                    ));
                }
                for &id in &ids {
                    let i = self.mcp_tab_index(Some(id))?;
                    self.close_agent_tab(i);
                }
                return Ok(Some(
                    json!({"closed":ids,"kept":reasons,"kept_important_or_busy":kept,"kept_for_review":reviews}),
                ));
            }
            Op::CanvasLibrary(key) => {
                self.read_canvas(who.session, key, answer.clone())?;
                return Ok(None);
            }
            Op::Close => {
                let id = tab.ok_or("Provide tab")?;
                let Some(t) = self.all_tabs().find(|t| t.id == id) else {
                    return Ok(Some(json!({"closed":false})));
                };
                // User interaction, a review hold or another session's work keeps it.
                if !(t.agent && t.work.cleanup(&who)) {
                    return Ok(Some(json!({"closed":false})));
                }
                let i = self.mcp_tab_index(Some(id))?;
                self.close_agent_tab(i);
                return Ok(Some(json!({"closed":true})));
            }
            Op::Plugins(action) => return self.plugins_op(action, tab).map(Some),
            Op::Label => {
                let label = self.label_group(&who.session, &who.label);
                return Ok(Some(json!({"label":label,"chip":!label.is_empty()})));
            }
            Op::BrowserStatus {
                request_restart,
                game_running,
            } => {
                return Ok(Some(self.browser_status(
                    &who,
                    request_restart,
                    game_running,
                )))
            }
            Op::Open {
                url,
                activate,
                muted,
                private,
                canvas,
                unblock,
                ..
            } => {
                let url = url_input::to_url_with_bangs(&url, &self.cfg.search_url, &self.cfg.bangs)
                    .ok_or("Invalid URL")?;
                let board = canvas
                    .as_ref()
                    .map(|options| canvas::Board::new(options["restore"].as_str()))
                    .transpose()?;
                if let Some(key) = canvas.as_ref().and_then(|v| v["restore"].as_str()) {
                    if let Some(open) = self.all_tabs().find(|t| {
                        t.work.canvas
                            && t.work.mine(&who)
                            && t.work.board.as_ref().is_some_and(|b| b.id == key)
                    }) {
                        return Ok(Some(json!({"tab":open.id,"existing":true})));
                    }
                }
                let separate = if let Some(options) = &canvas {
                    self.canvas_place(options)?
                } else {
                    false
                };
                let idx = self.insert_agent_tab(url, who.clone(), None);
                let t = &mut self.tabs[idx];
                t.private = private;
                t.muted = muted;
                t.work.canvas = canvas.is_some();
                t.work.board = board.map(Box::new);
                t.work.previous_tab = canvas.as_ref().and_then(|v| v["previous_tab"].as_u64());
                t.work.started = Some(Instant::now());
                t.work.note_requested_url(&t.url);
                let id = t.id;
                if let Some(unblock) = unblock {
                    self.agent_unblock(idx, &unblock, &who);
                }
                if activate || separate {
                    self.activate(idx);
                } else {
                    self.ensure_view(idx);
                    self.refresh_all();
                }
                return Ok(Some(json!({"tab":id})));
            }
            _ => {}
        }
        let idx = self.mcp_tab_index_for(
            Some(tab.ok_or("Provide tab from tabs or open")?),
            Some(&who),
        )?;
        self.tabs[idx].check_session(Some(&who))?;
        let geometry = if self.tabs[idx].work.canvas
            && self.tabs[idx].work.mine(&who)
            && matches!(
                &op,
                Op::CanvasRead(_) | Op::Begin(_) | Op::BeginBatch(_) | Op::End
            ) {
            let mut geometry = self.canvas_window();
            geometry["active"] = json!(self.active == idx);
            Some(geometry)
        } else {
            None
        };
        let t = &mut self.tabs[idx];
        let stopped = generation.is_some_and(|g| g != t.work.generation);
        if let Op::PdfDetach(session) = op {
            // Detach is cleanup only. Never hand a pending result back after takeover.
            let result = if stopped {
                Err(STOPPED.to_owned())
            } else {
                Ok(())
            };
            let tab_id = t.id;
            let tx = answer.clone();
            let view = t.view.as_ref().ok_or("PDF frame closed")?;
            view.close_pdf_decoder(Some(&session));
            let id = view.agent_cdp(
                "Target.detachFromTarget",
                json!({"sessionId":session}),
                move |v| {
                    let _ = tx.send(result.and(v));
                },
            );
            record_cancel(cancel, view, tab_id, id);
            return Ok(None);
        }
        if let Op::DragEnd(held) = op {
            // Cleanup only, so a takeover or timeout never leaves the button down.
            let tx = answer.clone();
            let view = t.view.as_ref().ok_or("The page closed during the drag")?;
            view.execute_script("window[Symbol.for('tachyon.drag.v1')]?.off()", |_| {});
            view.end_drag(held, move |v| {
                let _ = tx.send(v);
            });
            return Ok(None);
        }
        if stopped {
            return Err(STOPPED.into());
        }
        let op = match op {
            Op::HistoryEntry { entry, .. } => Op::Cdp(
                "Page.navigateToHistoryEntry".into(),
                json!({"entryId":entry}),
            ),
            Op::ChildNavigate(params) => Op::Cdp("Page.navigate".into(), params),
            Op::VisitorNavigate(url) => Op::Cdp("Page.navigate".into(), json!({"url":url})),
            Op::PageEval(params, session) => {
                if let Some(session) = session {
                    let tx = answer.clone();
                    self.mcp_live_view(idx)?
                        .evaluate_frame(&session, params, move |v| {
                            let _ = tx.send(v);
                        });
                    return Ok(None);
                }
                Op::Cdp("Runtime.evaluate".into(), params)
            }
            Op::PdfStart(session, deadline) => {
                let tx = answer.clone();
                self.mcp_live_view(idx)?
                    .start_pdf_decoder(session, deadline, move |v| {
                        let _ = tx.send(v);
                    })?;
                return Ok(None);
            }
            Op::PdfEval(session, script) => {
                let tx = answer.clone();
                self.mcp_live_view(idx)?
                    .eval_pdf(&session, script, move |v| {
                        let _ = tx.send(v);
                    })?;
                return Ok(None);
            }
            Op::PdfCdp(method, params) => {
                // The plugin needs to load its child frame even for a text read.
                t.work.page_work = t.work.page_work.max(PageWork::RunHidden);
                t.resume(ResumeCause::Agent);
                Op::Cdp(method.into(), params)
            }
            op => op,
        };
        let batch = matches!(op, Op::BeginBatch(_));
        let began = matches!(op, Op::Begin(_) | Op::BeginBatch(_));
        let mut ended = false;
        match op {
            Op::Unblock(unblock) => {
                self.agent_unblock(idx, &unblock, &who);
                return Ok(Some(Value::Null));
            }
            Op::DownloadStart {
                request_id,
                url,
                save_to,
                save_dir,
                overwrite,
            } => {
                if self.cfg.adblock {
                    if let Some(host) = url_input::host_of(&url) {
                        if !self.tabs[idx].blocks.allows(&host)
                            && self.blocklist.rule(&host).is_some()
                        {
                            return Err(format!("Blocked by Tachyon's ad blocker ({host})"));
                        }
                    }
                }
                if let Some(ref path) = save_to {
                    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("Cannot create directory: {e}"))?;
                    }
                    if !overwrite
                        && path
                            .try_exists()
                            .map_err(|e| format!("Cannot check destination: {e}"))?
                    {
                        return Err("File exists; pass overwrite=true".into());
                    }
                }
                if let Some(ref dir) = save_dir {
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("Cannot create directory: {e}"))?;
                }
                if self.tabs[idx].view.is_none() {
                    if page_of(&self.tabs[idx].url) != Page::Web {
                        return Err("This tab does not contain a web page".into());
                    }
                    self.ensure_view(idx);
                    return Ok(Some(json!({"waiting_for_view": true})));
                }
                let target = if let Some(path) = save_to {
                    webview::DownloadTarget::File(path)
                } else if let Some(dir) = save_dir {
                    webview::DownloadTarget::Dir(dir)
                } else {
                    webview::DownloadTarget::Default
                };
                self.tabs[idx]
                    .view
                    .as_ref()
                    .ok_or("Tab is not ready")?
                    .start_agent_download(
                        request_id,
                        &url,
                        who.session.clone(),
                        target,
                        overwrite,
                    )?;
                return Ok(Some(json!({"started": true})));
            }
            Op::DownloadTarget {
                save_to,
                save_dir,
                overwrite,
            } => {
                let arg = if save_to.is_some() {
                    "save_to"
                } else {
                    "save_dir"
                };
                if !t.agent || (t.work.important && !t.work.canvas) {
                    return Err(format!("{arg} on a user tab requires url"));
                }
                if let Some(update) = save_to {
                    match update {
                        None => t.work.next_download_target = None,
                        Some(path) => {
                            if let Some(parent) =
                                path.parent().filter(|p| !p.as_os_str().is_empty())
                            {
                                std::fs::create_dir_all(parent)
                                    .map_err(|e| format!("Cannot create directory: {e}"))?;
                            }
                            if !overwrite
                                && path
                                    .try_exists()
                                    .map_err(|e| format!("Cannot check destination: {e}"))?
                            {
                                return Err("File exists; pass overwrite=true".into());
                            }
                            t.work.next_download_target = Some((path, overwrite));
                        }
                    }
                }
                if let Some(update) = save_dir {
                    match update {
                        None => t.work.tab_download_dir = None,
                        Some(dir) => {
                            std::fs::create_dir_all(&dir)
                                .map_err(|e| format!("Cannot create directory: {e}"))?;
                            t.work.tab_download_dir = Some((dir, overwrite));
                        }
                    }
                }
                if let Some(view) = &t.view {
                    view.set_download_targets(
                        t.work.next_download_target.clone(),
                        t.work.tab_download_dir.clone(),
                    );
                }
                let mut reply = json!({
                    "tab": t.id,
                    "save_to": t.work.next_download_target.as_ref().map(|(p, _)| p.to_string_lossy().into_owned()),
                    "save_dir": t.work.tab_download_dir.as_ref().map(|(p, _)| p.to_string_lossy().into_owned()),
                });
                let active_overwrite = t
                    .work
                    .next_download_target
                    .as_ref()
                    .is_some_and(|(_, ow)| *ow)
                    || t.work.tab_download_dir.as_ref().is_some_and(|(_, ow)| *ow);
                if active_overwrite {
                    reply["overwrite"] = json!(true);
                }
                return Ok(Some(reply));
            }
            Op::Begin(action) | Op::BeginBatch(action) => {
                if action.starts_with("canvas") && !(t.work.canvas && t.work.mine(&who)) {
                    return Err("Use a Canvas tab opened by this session".into());
                }
                // Begin resumes the page before navigation or speaker changes run.
                let cause = match action.as_str() {
                    "go" => ResumeCause::Navigation,
                    "mute" => ResumeCause::Media,
                    _ => ResumeCause::Agent,
                };
                t.work
                    .begin(who.clone(), if batch { "perform".into() } else { action });
                if !t.agent || t.work.page_work != PageWork::Inspect {
                    t.resume(cause);
                }
                if let Some(view) = &t.view {
                    // Agent views already subscribe at creation.
                    if !t.agent {
                        view.observe_dialogs();
                    }
                } else if page_of(&t.url) == Page::Web {
                    self.ensure_view(idx);
                }
                self.refresh_agent_activity(idx);
            }
            Op::End => {
                ended = true;
                if t.work.end() && t.agent {
                    self.tabs[idx].last_active_ms = self.now_ms();
                }
                self.refresh_agent_activity(idx);
            }
            Op::Mute(muted) => {
                self.set_tab_muted(idx, muted)?;
            }
            // The user may have used the tab since its players paused.
            Op::Park(place, blank) => {
                t.work.parked = Some(place);
                if blank {
                    if let Some(view) = &t.view {
                        view.navigate("about:blank");
                    }
                }
                self.session_dirty = true;
            }
            // Wait loops and media sampling only need the live page state.
            // Avoid walking every window or serializing the full tab each tick.
            Op::Status => {
                return Ok(Some(json!({
                    "loaded":t.view.is_some(), "loading":t.loading || t.creating,
                    "http_status":t.http_status, "title":t.title,
                    "speaker_muted":t.view.as_ref().and_then(WebView::speaker_muted),
                    "dialog":t.view.as_ref().and_then(WebView::dialog),
                    "error":t.work.load_error,"url":t.url.split(['?', '#']).next(),
                    "blocked_page":t.blocked.as_ref().map(BlockedSite::agent_json),
                })))
            }
            Op::Audio(max_seconds) => {
                return self.mcp_live_view(idx)?.audio_clip(max_seconds).map(Some)
            }
            Op::DragStart => {
                if !(t.agent && t.work.mine(&who)) {
                    return Err("drag works only in tabs this session opened. Open the page with open, then drag there.".into());
                }
                let tab_id = t.id;
                let tx = answer.clone();
                let view = self.mcp_live_view(idx)?;
                let id = view.start_drag(move |v| {
                    let _ = tx.send(v);
                });
                record_cancel(cancel, view, tab_id, id);
                return Ok(None);
            }
            Op::DragData => {
                return Ok(Some(
                    t.view
                        .as_ref()
                        .and_then(WebView::drag_data)
                        .unwrap_or_default(),
                ))
            }
            Op::Events(enabled, clear) => {
                return Ok(Some(self.mcp_live_view(idx)?.events(enabled, clear)))
            }
            Op::CanvasRead(expression) => {
                if !(t.work.canvas && t.work.mine(&who)) {
                    return Err("Use a Canvas tab opened by this session".into());
                }
                t.resume(ResumeCause::Agent);
                let tab_id = t.id;
                let view = t.view.as_ref().ok_or("Canvas unavailable")?;
                let tx = answer.clone();
                let id = view.agent_cdp(
                    "Runtime.evaluate",
                    json!({
                        "expression":expression, "returnByValue":true,
                        "awaitPromise":true, "timeout":65000
                    }),
                    move |mut v| {
                        if let Ok(reply) = &mut v {
                            if let Some(obj) = reply["result"]["value"].as_object_mut() {
                                obj.insert("window".into(), json!(geometry));
                            }
                        }
                        let _ = tx.send(v);
                    },
                );
                record_cancel(cancel, view, tab_id, id);
                return Ok(None);
            }
            // Answered by the browser process, so a frozen page stays asleep.
            Op::Target => {
                let tab_id = t.id;
                let Some(view) = &t.view else {
                    return Ok(Some(Value::Null));
                };
                let tx = answer.clone();
                let id = view.agent_cdp("Target.getTargetInfo", json!({}), move |reply| {
                    let _ = tx.send(reply.map(|r| json!(devtools::page_target(&r))));
                });
                record_cancel(cancel, view, tab_id, id);
                return Ok(None);
            }
            // Check the owner when the frame is taken, not before an earlier
            // wait: the user may have navigated this tab to another page meanwhile.
            Op::CanvasShot => {
                if !(t.work.canvas && t.work.mine(&who)) {
                    return Err("Use a Canvas tab opened by this session".into());
                }
                let tab_id = t.id;
                let tx = answer.clone();
                let view = self.mcp_live_view(idx)?;
                let id = view.agent_cdp(
                    "Page.captureScreenshot",
                    json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}),
                    move |v| {
                        let _ = tx.send(v);
                    },
                );
                record_cancel(cancel, view, tab_id, id);
                return Ok(None);
            }
            Op::Cdp(method, params) => {
                if method == "Page.navigate" && params.get("frameId").is_none() {
                    if let Some(url) = params["url"].as_str() {
                        t.work.note_requested_url(url);
                    }
                }
                t.work.note_input(&method, &params);
                // Check the actual host immediately before inputs, navigation
                // and scripts, even on a long-lived or re-created page.
                let tab_id = t.id;
                let (muted, agent) = (t.muted, t.agent);
                let view = self.mcp_live_view(idx)?;
                if muted && view.speaker_muted() != Some(true) {
                    view.set_muted(true, agent)?;
                }
                let tx = answer.clone();
                let id = view.agent_cdp(&method, params, move |v| {
                    let _ = tx.send(v);
                });
                record_cancel(cancel, view, tab_id, id);
                return Ok(None);
            }
            _ => unreachable!(),
        }
        let task = self.task_of(&self.tabs[idx]);
        let current = &mut self.current;
        let t = &mut current.tabs[idx];
        let tab_id = t.id;
        let mut status = t.work.status(t, &who, &task);
        if ended && include_notices && t.agent && t.work.untouched_and_owned_by(&who) {
            t.work.take_tab_notices(&t.url, &mut status);
        }
        let background_client = (began
            && (idx != current.active || current.minimized || current.occluded))
            .then(|| t.view.as_ref().and_then(|v| v.renderer_clients().0))
            .flatten();
        if let Some(client) = background_client {
            if let Some((op_id, cancel)) = crate::memory::reserve_renderer_boost() {
                status["background_renderer_client"] = json!(client);
                status["background_renderer_op"] = json!(op_id);
                t.work.boost_cancels.push(cancel);
            }
        }
        if let Some(geometry) = geometry {
            status["own_canvas"] = json!(true);
            status["window"] = geometry;
        }
        let (mut important, mut popups, mut idle_tabs) = (Vec::new(), Vec::new(), 0);
        for p in self.all_tabs() {
            if p.work.mine(&who) && p.work.important {
                important.push(p.id);
            }
            if p.id != tab_id && p.agent && p.work.cleanup(&who) {
                idle_tabs += 1;
            }
            if p.opener == Some(tab_id) {
                popups.push(p.id);
            }
        }
        if !important.is_empty() {
            status["tabs_used_by_user"] = json!(important);
        }
        if idle_tabs > 0 {
            status["session_idle_tabs"] = json!(idle_tabs);
        }
        status["popups"] = json!(popups);
        Ok(Some(status))
    }
}

/// Puts `url` in `report[field]` as an agent may see it: secrets stripped, or left out when it
/// cannot be checked, with `url_redacted` saying so either way.
fn report_url(report: &mut Value, field: &str, url: &str) {
    let clean = mcp::agent::diagnostics::redact_url(url);
    if clean.as_deref() != Some(url) {
        report["url_redacted"] = json!(true);
    }
    match clean {
        Some(clean) => report[field] = Value::String(clean),
        None => {
            if let Some(fields) = report.as_object_mut() {
                fields.remove(field);
            }
        }
    }
}

/// Whether two hostnames belong to the same site (ignoring a leading `www.`).
fn same_site_host(a: &str, b: &str) -> bool {
    fn strip(host: &str) -> &str {
        match host.split_once('.') {
            Some((prefix, rest)) if prefix.eq_ignore_ascii_case("www") => rest,
            _ => host,
        }
    }
    strip(a).eq_ignore_ascii_case(strip(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_navigation_interrupts_even_on_an_already_touched_canvas() {
        for canvas in [false, true] {
            let mut tab = Tab::new(1, String::new(), String::new());
            tab.agent = true;
            tab.work.canvas = canvas;
            let generation = tab.work.generation;
            if canvas {
                tab.work
                    .begin(Identity::new("one", "Agent", ""), "canvas".into());
                assert!(tab.user_input(false, "user_input"));
                assert!(tab.work.busy());
                assert_eq!(tab.work.generation, generation);
                tab.canvas_source_changed(mcp::agent::canvas::URL);
                assert!(tab.work.busy() && tab.work.canvas);
                tab.canvas_source_changed("https://personal.example/");
                assert!(!tab.work.canvas);
            } else {
                tab.user_input(true, "user_navigation");
                assert_eq!(tab.work.takeover_reason, Some("user_navigation"));
            }
            assert!(tab.work.important && !tab.work.busy());
            assert_ne!(tab.work.generation, generation);
        }
    }

    #[test]
    fn only_untouched_tabs_of_the_caller_supply_diagnostics_or_sharing_counts() {
        let who = Identity::new("one", "Agent", "");
        let mut own = Tab::new(1, String::new(), String::new());
        own.agent = true;
        own.work.owner = Some(who.clone());
        let mut other = Tab::new(2, String::new(), String::new());
        other.last_resume = Some(tabs::Resume {
            unix_ms: 123,
            cause: ResumeCause::UserInput,
        });
        let rows = |other: &Tab| {
            let mut renderers = RendererTabs::default();
            renderers.record(&own, &who, (Some(7), vec![7]));
            // The other tab shares only a subframe with the agent's page.
            renderers.record(other, &who, (Some(8), vec![7, 8]));
            let mut row = json!({});
            renderers.details(&own, &who, &mut row);
            let mut peer = json!({});
            renderers.details(other, &who, &mut peer);
            (row, peer)
        };
        let hidden = |other: &Tab| {
            let (row, peer) = rows(other);
            assert_eq!(row, json!({"shared_with_hidden":true, "last_resume":null}));
            assert_eq!(peer, json!({}));
        };
        hidden(&other);
        other.private = true;
        hidden(&other);
        other.agent = true;
        hidden(&other);
        other.work.owner = Some(Identity::new("two", "Agent", ""));
        hidden(&other);
        other.work.owner = Some(who.clone());
        let (row, peer) = rows(&other);
        assert_eq!(row["renderer_client"], 7);
        assert_eq!(row["renderer_shared"], true);
        assert_eq!(row["renderer_shared_with_tabs"], 1);
        assert_eq!(peer["renderer_client"], 8);
        assert_eq!(peer["renderer_shared"], false);
        assert_eq!(peer["last_resume"]["unix_ms"], 123);
        other.work.important = true;
        hidden(&other);
    }

    #[test]
    fn personal_tabs_remain_accessible_but_agent_tabs_require_a_matching_owner() {
        let mut tab = Tab::new(1, String::new(), String::new());
        let who = Identity::new("one", "Codex", "Research");
        let other = Identity::new("two", "Codex", "Research");
        assert!(tab.check_session(None).is_ok());
        assert!(tab.check_session(Some(&who)).is_ok());
        tab.agent = true;
        assert!(tab.check_session(None).is_err());
        assert!(tab.check_session(Some(&who)).is_err());
        tab.work.owner = Some(who.clone());
        assert!(tab.check_session(Some(&who)).is_ok());
        assert!(tab.check_session(None).is_err());
        assert!(tab.check_session(Some(&other)).is_err());
    }

    #[test]
    fn interaction_is_visible_without_revoking_access() {
        let who = Identity::new("one", "Agent", "Research");
        let mut tab = Tab::new(1, String::new(), String::new());
        tab.agent = true;
        tab.work.owner = Some(who.clone());
        assert!(tab.user_input(false, "user_input"));
        tab.check_session(Some(&who)).unwrap();
        let status = tab.work.status(&tab, &who, "");
        assert_eq!(status["mine"], true);
        assert_eq!(status["owner_relation"], "user");
        assert_eq!(status["takeover_reason"], "user_input");
        assert!(status["user_interacted_ms_ago"].is_number());
    }

    #[test]
    fn a_parked_place_is_kept_until_the_tab_is_used_again() {
        let who = Identity::new("one", "Agent", "Research");
        let place = json!({"url":"http://127.0.0.1/v.html","time":12.5});
        let mut work = Activity {
            parked: Some(place.clone()),
            ..Default::default()
        };
        let tab = Tab::new(1, String::new(), String::new());
        assert_eq!(work.status(&tab, &who, "")["parked"], place);
        work.begin(who.clone(), "park".into());
        work.end();
        assert_eq!(work.parked.as_ref(), Some(&place));
        work.begin(who, "read".into());
        assert!(work.parked.is_none());
    }

    #[test]
    fn inspections_do_not_extend_idle_time_or_cancel_overlapping_work() {
        let who = Identity::new("one", "Codex", "Research");
        let mut work = Activity::default();
        for action in ["read", "snapshot", "page_status", "chart"] {
            work.begin(who.clone(), action.into());
            assert!(work.page_work == PageWork::Inspect);
            assert!(!work.end());
        }
        for action in ["read_ready", "page_status_ready", "chart_ready"] {
            work.begin(who.clone(), action.into());
            assert!(work.page_work == PageWork::Draw);
            assert_eq!(work.action, action.strip_suffix("_ready").unwrap());
            assert!(work.end());
        }
        for action in [
            "mute",
            "diagnostics",
            "wait",
            "evaluate",
            "watch",
            "capture",
            "chart_hover",
            "perform",
        ] {
            work.begin(who.clone(), "read".into());
            work.begin(who.clone(), action.into());
            assert!(!work.end());
            work.begin(who.clone(), "snapshot".into());
            assert!(work.page_work != PageWork::Inspect);
            assert!(!work.end());
            assert!(work.end());
            assert!(work.page_work == PageWork::Inspect);
        }
    }

    #[test]
    fn force_can_close_user_and_interacted_tabs_but_does_not_change_session() {
        let mut tab = Tab::new(1, String::new(), String::new());
        let who = Identity::new("one", "Agent", "Research");
        assert_eq!(
            tab.require_closable(&who, false).unwrap_err(),
            CONFIRM_CLOSE
        );
        tab.require_closable(&who, true).unwrap();
        tab.agent = true;
        tab.work.owner = Some(who.clone());
        tab.require_closable(&who, false).unwrap();
        assert!(tab.user_input(false, "user_kept"));
        assert_eq!(
            tab.require_closable(&who, false).unwrap_err(),
            CONFIRM_CLOSE
        );
        tab.require_closable(&who, true).unwrap();
        tab.work.owner = Some(Identity::new("two", "Agent", "Research"));
        assert!(tab.require_closable(&who, true).is_err());
    }

    #[test]
    fn settings_links_only_select_existing_sections() {
        for (section, name) in SETTINGS_SECTIONS {
            let url = format!("tachyon://settings/{name}");
            assert!(page_of(&url) == Page::Settings);
            assert!(settings_section(&url) == Some(section));
        }
        let tab = Tab::new(1, "tachyon://settings/agents".into(), String::new());
        assert!(tab.pending_section == Some(SettingsSection::Agents));
        assert!(page_of("tachyon://settings") == Page::Settings);
        for suffix in ["agents?enabled=true", "agents/allow", "unknown", "../data"] {
            let url = format!("tachyon://settings/{suffix}");
            assert!(settings_section(&url).is_none());
            assert!(page_of(&url) == Page::Web);
        }
    }

    #[test]
    fn only_muted_idle_native_pages_can_sleep() {
        let mut tab = Tab::new(1, String::new(), String::new());
        let who = Identity::new("one", "Codex", "Research");
        assert_eq!(tab.agent_state(), AgentState::None);
        tab.work.begin(who.clone(), "read".into());
        assert_eq!(tab.agent_state(), AgentState::Running);
        tab.work.end();
        tab.agent = true;
        tab.muted = true;
        tab.work.owner = Some(who.clone());
        tab.work.direct_cdp = true;
        assert_eq!(tab.agent_state(), AgentState::Running);
        tab.work.direct_cdp = false;
        tab.work.important = true;
        assert_eq!(tab.agent_state(), AgentState::Idle);
        tab.loading = true;
        assert_eq!(tab.agent_state(), AgentState::Running);
        tab.loading = false;
        tab.work.canvas = true;
        assert_eq!(tab.agent_state(), AgentState::Running);
        tab.work.canvas = false;
        tab.muted = false;
        assert_eq!(tab.agent_state(), AgentState::Running);
        tab.muted = true;
        for action in ["read", "snapshot", "diagnostics", "mute"] {
            tab.work.begin(who.clone(), action.into());
            assert_eq!(tab.agent_state(), AgentState::Running);
            assert!(tab.background_visibility() == PageVisibility::Background);
            tab.work.end();
        }
        tab.work.begin(who.clone(), "read".into());
        tab.work.begin(who, "capture".into());
        tab.work.end();
        assert!(tab.background_visibility() == PageVisibility::Covered);
        assert_eq!(tab.agent_state(), AgentState::Running);
        tab.work.interrupt();
        assert_eq!(tab.agent_state(), AgentState::Idle);
        assert!(tab.background_visibility() == PageVisibility::Background);
    }

    #[test]
    fn a_press_beside_the_agents_own_is_the_users() {
        let mut work = Activity::default();
        let mouse = |kind: &str| json!({"type":kind});
        work.note_input("Input.dispatchMouseEvent", &mouse("mousePressed"));
        assert!(work.takes_injected("pointerdown"));
        assert!(!work.takes_injected("pointerdown"), "one press, one report");
        // Moves of a drag, a release and inserted text report nothing.
        for (method, kind) in [
            ("Input.dispatchMouseEvent", "mouseMoved"),
            ("Input.dispatchDragEvent", "dragOver"),
            ("Input.dispatchMouseEvent", "mouseReleased"),
            ("Input.dispatchKeyEvent", "keyUp"),
            ("Input.insertText", ""),
            ("Runtime.evaluate", ""),
        ] {
            work.note_input(method, &mouse(kind));
            assert!(!work.takes_injected("pointerdown") && !work.takes_injected("keydown"));
        }
        work.note_input("Input.dispatchKeyEvent", &mouse("keyDown"));
        assert!(!work.takes_injected("pointerdown"));
        assert!(work.takes_injected("keydown"));
        // A touch reports more than one kind.
        work.note_input("Input.dispatchTouchEvent", &mouse("touchStart"));
        assert!(work.takes_injected("pointerdown") && work.takes_injected("touchstart"));
        work.interrupt();
        assert!(!work.takes_injected("touchstart"));
    }

    #[test]
    fn background_agent_draws_until_the_last_command_ends_or_is_stopped() {
        let mut tab = Tab::new(1, String::new(), String::new());
        assert!(tab.background_visibility() == PageVisibility::Background);
        tab.agent = true;
        let who = Identity::new("one", "Codex", "Research");
        tab.work.owner = Some(who);
        // Direct CDP pages have no native command lifetime.
        tab.work.direct_cdp = true;
        assert!(tab.background_visibility() == PageVisibility::Covered);
        assert!(tab.work.popup().direct_cdp);
        tab.work.direct_cdp = false;
        assert!(tab.background_visibility() == PageVisibility::Background);
    }

    #[test]
    fn cleanup_policy_keeps_active_and_explicitly_retained_tabs() {
        let defaults = CleanupOptions::default();
        let all = CleanupOptions {
            include_canvas: true,
            include_review: true,
            include_interacted: true,
            ..defaults
        };
        let mut work = Activity {
            canvas: true,
            ..Default::default()
        };
        assert_eq!(work.keep_reason(defaults, false), Some("canvas"));
        assert_eq!(work.keep_reason(all, false), None);
        work.canvas = false;
        // A form filled only by this agent does not confer human ownership.
        assert_eq!(work.keep_reason(defaults, true), None);
        work.review = Some("later".into());
        assert_eq!(work.keep_reason(defaults, false), Some("review"));
        work.important = true;
        assert_eq!(work.keep_reason(defaults, false), Some("user_interacted"));
        assert_eq!(work.keep_reason(all, false), None);
        assert_eq!(work.keep_reason(all, true), Some("unsaved_input"));
        work.begin(Identity::new("one", "agent", ""), "read".into());
        assert_eq!(work.keep_reason(all, false), Some("working"));
        work.end();
        assert_eq!(
            work.keep_reason(
                CleanupOptions {
                    idle_seconds: 60,
                    ..all
                },
                false
            ),
            Some("recent_activity")
        );
        work.user_kept = true;
        assert_eq!(work.keep_reason(all, false), Some("user_kept"));
    }

    #[test]
    fn only_idle_untouched_tabs_of_this_session_are_cleaned_up() {
        let a = Identity::new("one", "Codex", "Research");
        let b = Identity::new("two", "Codex", "Research");
        let mut w = Activity {
            owner: Some(a.clone()),
            ..Default::default()
        };
        assert!(w.popup().cleanup(&a));
        assert!(!w.cleanup(&b));
        w.set_review(&a, true).unwrap();
        assert_eq!(w.review.as_deref(), Some("Research"));
        assert!(w.held_for_review());
        assert!(!w.cleanup(&a));
        assert!(w.set_review(&b, false).is_err());
        assert!(!w.cleanup(&a));
        w.set_review(&a, false).unwrap();
        assert!(!w.held_for_review());
        assert!(w.cleanup(&a));
        assert!(!w.important);
        w.canvas = true;
        assert!(!w.cleanup(&a));
        w.canvas = false;
        w.begin(b, "read".into());
        assert!(!w.cleanup(&a));
        assert!(w.mine(&a));
        w.important = true;
        assert!(!w.popup().cleanup(&a));
    }

    #[test]
    fn cross_site_redirects_and_downloads_surface_once_on_the_next_reply() {
        let mut work = Activity::default();
        work.note_requested_url("https://animeadventures.org/shutdown/");
        // Same-site www redirect is ignored.
        work.note_url_change("https://www.animeadventures.org/shutdown/");
        assert!(work.pending_redirect.is_none());
        // Cross-site redirect and an unrequested download are recorded.
        work.note_url_change("https://www.opera.com/download/");
        work.note_download(
            42,
            "C:\\Users\\demo\\Downloads\\OperaSetup.exe",
            DownloadState::InProgress,
            3_563_288,
            None,
        );
        let mut status = json!({});
        // Starting another action must not discard an unreported redirect.
        work.note_requested_url("https://www.opera.com/download/");
        work.take_tab_notices("https://www.opera.com/download/", &mut status);
        assert_eq!(
            status["cross_site_redirect"]["from_host"],
            "animeadventures.org"
        );
        assert_eq!(status["cross_site_redirect"]["to_host"], "www.opera.com");
        assert_eq!(
            status["cross_site_redirect"]["to_url"],
            "https://www.opera.com/download/"
        );
        assert!(status["cross_site_redirect"].get("url_redacted").is_none());
        assert_eq!(
            status["downloads_started"][0]["path"],
            "C:\\Users\\demo\\Downloads\\OperaSetup.exe"
        );
        assert!(status["downloads_started"][0].get("filename").is_none());
        // Surfaced once; the following reply has neither field.
        let mut next = json!({});
        work.take_tab_notices("https://www.opera.com/download/", &mut next);
        assert!(next.get("cross_site_redirect").is_none());
        assert!(next.get("downloads_started").is_none());
    }

    #[test]
    fn cross_site_redirect_redacts_tokens_and_credentials_while_keeping_reason() {
        let mut work = Activity::default();
        work.note_requested_url("https://app.example.com/settings");
        work.note_url_change(
            "https://user:pwsecret@auth.other.test/reset?token=querysecret#access_token=fragsecret",
        );
        let mut status = json!({"url":"https://user:pwsecret@auth.other.test/reset?token=querysecret#fragsecret"});
        work.take_tab_notices("https://auth.other.test/reset", &mut status);
        assert_eq!(status["url"], "https://auth.other.test/reset");
        assert_eq!(status["url_redacted"], true);
        let redirect = &status["cross_site_redirect"];
        assert_eq!(redirect["from_host"], "app.example.com");
        assert_eq!(redirect["to_host"], "auth.other.test");
        assert_eq!(redirect["to_url"], "https://auth.other.test/reset");
        assert_eq!(redirect["url_redacted"], true);
        assert_eq!(redirect["reason"], "sign-in");
        let serialized = status.to_string();
        assert!(!serialized.contains("querysecret"));
        assert!(!serialized.contains("fragsecret"));
        assert!(!serialized.contains("pwsecret"));
    }

    #[test]
    fn a_url_that_cannot_be_checked_is_left_out_of_a_redirect_reply() {
        let url = "ftp://user:pwsecret@files.other.test/x";
        let mut work = Activity::default();
        work.note_requested_url("https://app.example.com/");
        work.note_url_change(url);
        let mut status = json!({ "url": url });
        work.take_tab_notices(url, &mut status);
        let redirect = &status["cross_site_redirect"];
        assert_eq!(redirect["url_redacted"], true);
        assert!(redirect.get("to_url").is_none());
        assert!(status.get("url").is_none());
        assert_eq!(status["url_redacted"], true);
        assert!(!status.to_string().contains("pwsecret"));
    }
}
