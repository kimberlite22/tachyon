//! Agents' tabs are saved with the session, in their place and with their owner and group, so
//! they come back after any restart: Tachyon's own, closing and reopening it, or a crash. Each
//! comes back unloaded under a new ID, and its agent hears once which ID it had before.
//!
//! Agents can read what a restart would install and interrupt, and bring back the update
//! notice. Only the user restarts Tachyon.
use super::notices::Topic;
use super::*;
use crate::crash;
use crate::mcp::agent::Identity;
use crate::storage::SessionGroup;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::ops::Range;
use std::process::Command;

/// Tachyon's own Restart passes this to the next run: the agents' tabs come back even when
/// The user turned session restore off.
const RESUME: &str = "--resume-agent-tabs";

/// The most tab IDs one run hands out, and how many more it may have handed out after it last
/// saved the session, before a crash.
const RUN_IDS: u64 = 1 << 20;
const UNSAVED_IDS: u64 = 1 << 16;

/// After the user closes the update notice, agents wait this long before showing it again.
const NOTICE_REST: Duration = Duration::from_secs(10 * 60);

/// A run whose interface stops sooner than this closes instead of starting again, so a GPU that
/// never works cannot start Tachyon over and over.
const UI_RECOVERY_UPTIME: Duration = Duration::from_secs(60);

/// What a restart now would interrupt or lose, by kind. Empty when nothing is at stake.
fn restart_blockers(
    tabs: &[&Tab],
    downloads: usize,
    game_running: Option<bool>,
) -> Map<String, Value> {
    let ids = |keep: fn(&Tab) -> bool| -> Vec<TabId> {
        tabs.iter().filter(|t| keep(t)).map(|t| t.id).collect()
    };
    let mut blockers = Map::new();
    for (key, list) in [
        ("unsaved_input", ids(|t| t.unsaved)),
        ("review_holds", ids(|t| t.work.held_for_review())),
        ("playing_media", ids(|t| t.audible)),
        ("canvas", ids(|t| t.work.canvas)),
    ] {
        if !list.is_empty() {
            blockers.insert(key.into(), json!(list));
        }
    }
    if downloads > 0 {
        blockers.insert("downloads_running".into(), json!(downloads));
    }
    // A failed process scan counts as a game, as it does for Desk.
    let game = match game_running {
        Some(false) => None,
        Some(true) => Some("Roblox"),
        None => Some("unknown"),
    };
    if let Some(game) = game {
        blockers.insert("game_running".into(), json!(game));
    }
    blockers
}

/// The answer to an agent's request to offer the user the update restart.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Prompt {
    NoUpdate,
    Restarting,
    Blocked,
    ClosedRecently,
    AlreadyShown,
    Shown,
}

struct Offer<'a> {
    downloaded: &'a str,
    /// The user already clicked Restart; Tachyon restarts when its update check ends.
    restarting: bool,
    blocked: bool,
    closed: Option<Duration>,
    /// The update notice is up. Other notices stack beside it, so they do not count.
    offering: bool,
}

impl Offer<'_> {
    fn decide(&self) -> Prompt {
        if self.restarting {
            Prompt::Restarting
        } else if self.downloaded.is_empty() {
            Prompt::NoUpdate
        } else if self.blocked {
            Prompt::Blocked
        } else if self.offering {
            Prompt::AlreadyShown
        } else if self.closed.is_some_and(|ago| ago < NOTICE_REST) {
            Prompt::ClosedRecently
        } else {
            Prompt::Shown
        }
    }
}

impl Prompt {
    fn name(self) -> &'static str {
        match self {
            Prompt::NoUpdate => "no_update",
            Prompt::Restarting => "restarting",
            Prompt::Blocked => "blocked",
            Prompt::ClosedRecently => "closed_recently",
            Prompt::AlreadyShown => "already_shown",
            Prompt::Shown => "shown",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Prompt::NoUpdate => "No update is downloaded in this run (see update.status), and agents cannot start a check. Ask the user in chat to use Restart in the Tachyon menu or Settings; it looks for the newest build first.",
            Prompt::Restarting => "The user already asked for a restart. Tachyon restarts when its update check ends.",
            Prompt::Blocked => "A restart now would interrupt what restart.blocked_by lists. Nothing was shown. Ask the user in chat when it is safe.",
            Prompt::ClosedRecently => "The user closed the update notice less than 10 minutes ago. Nothing was shown. Ask them in chat instead.",
            Prompt::AlreadyShown | Prompt::Shown => "The user sees the update notice with Restart now. Nothing restarts until they click it.",
        }
    }
}

// A version read from disk may have been staged by another run. Only
// retain the cached commit when it still identifies this exact version.
pub(super) fn refreshed_download_status(
    previous: &str,
    version: &str,
    commit: &mut Option<String>,
) -> String {
    if previous != version || matches!(version, "" | "unknown") {
        *commit = None;
    }
    match version {
        "" => "Up to date".to_string(),
        "unknown" => "Downloaded, restart to install".to_string(),
        _ => format!("Downloaded {version}, restart to install"),
    }
}

fn download_notice(version: &str) -> String {
    if version == "unknown" {
        "Downloaded Tachyon. Restart to install.".to_string()
    } else {
        format!("Downloaded Tachyon {version}. Restart to install.")
    }
}

/// Whether this run was started by Tachyon's own Restart.
pub(super) fn live_restart() -> bool {
    std::env::args_os().any(|arg| arg == RESUME)
}

/// Starts the next run with `args`. The calling process is exiting; the new one outlives it.
pub(super) fn relaunch(exe: &Path, args: impl IntoIterator<Item = OsString>) -> io::Result<()> {
    Command::new(exe).args(args).spawn().map(drop)
}

/// Tachyon's own Restart, once this run has saved its session and let go of its profile.
pub(super) fn restart(exe: &Path) -> io::Result<()> {
    relaunch(exe, [OsString::from(RESUME)])
}

/// Whether a run whose interface event loop failed starts again with its saved session. Slint
/// ends the loop on a wgpu surface validation error, which a display or driver reset can raise
/// and a new surface clears, so Tachyon would otherwise just disappear.
pub(super) fn restart_after_ui_error(uptime: Duration) -> bool {
    uptime >= UI_RECOVERY_UPTIME
}

/// The IDs the last run handed out, as its session recorded them, with room for those it
/// handed out after it last saved. None for a damaged or missing record.
pub(super) fn last_run(ids: Option<(TabId, TabId)>) -> Option<Range<TabId>> {
    let (first, next) = ids?;
    (first > 0 && first <= next && next - first <= RUN_IDS).then(|| first..next + UNSAVED_IDS)
}

/// A new run's first tab ID: random, and clear of every ID the last run handed out, so a
/// command an agent sent for an old tab never reaches a different one, even the user's.
pub(super) fn first_id(last_run: Option<&Range<TabId>>) -> TabId {
    let clear =
        |base: TabId| last_run.is_none_or(|ids| base + RUN_IDS <= ids.start || base >= ids.end);
    let mut base = agent::id_base();
    // Overlap is rare; the bound only keeps a damaged session from holding up the start.
    for _ in 0..64 {
        if clear(base) {
            break;
        }
        base = agent::id_base();
    }
    base
}

impl Tab {
    /// A page an agent can go on with by opening its URL again: not a blob or a script.
    fn resumable_url(&self) -> bool {
        self.url == "about:blank"
            || ["https://", "http://", "file://"]
                .iter()
                .any(|prefix| self.url.starts_with(prefix))
    }

    /// Whether the session keeps this tab for the next run. Private tabs and Canvas pages never
    /// stay (a kept Canvas comes back on its own). An agent's tab stays with its owner when an
    /// agent can go on with its page, and any page the user interacted with stays.
    pub(super) fn kept(&self) -> bool {
        !self.private
            && !self.work.canvas
            && (!self.agent
                || self.work.important
                || (self.work.owner.is_some() && self.resumable_url()))
    }

    /// The tab as the session keeps it.
    pub(super) fn saved(&self) -> Option<SessionTab> {
        if !self.kept() {
            return None;
        }
        let agent = self
            .work
            .owner
            .as_ref()
            .filter(|_| self.agent)
            .map(|owner| self.work.saved(self, owner));
        Some(SessionTab {
            url: self.url.clone(),
            title: self.title.clone(),
            pinned: self.pinned,
            roblox_profile: self.roblox_profile,
            agent,
        })
    }

    pub(super) fn restart_scope(&self, forget: bool, restore: bool) -> &'static str {
        if self.work.canvas {
            if !forget && self.work.board.as_ref().is_some_and(|b| b.kept) {
                return "saved canvas";
            }
            return "temporary canvas";
        }
        if forget || !self.kept() {
            return "temporary";
        }
        match (restore, self.agent) {
            (true, _) => "session URL only",
            (false, true) => "URL only on live restart",
            (false, false) => "temporary",
        }
    }
}

impl App {
    /// The notice with Restart now, as the updater shows it once a download is ready.
    pub(super) fn offer_update_restart(&mut self, version: &str) {
        self.show_notice(Topic::Update, download_notice(version), None);
    }

    /// Says why a staged update did not install, and reads how the last run ended when it did
    /// not close. Windows' records are read off the UI thread, and only after such a run.
    pub(super) fn recall_last_run(
        &mut self,
        unclosed: Option<crash::Running>,
        update_failed: Option<String>,
    ) {
        if let Some(e) = update_failed {
            let details = format!(
                "Tachyon {} could not install the downloaded update: {e}\nLog: {}",
                update::VERSION,
                self.paths.log().display()
            );
            self.show_notice(
                Topic::UpdateFailed,
                "Tachyon could not install the downloaded update.",
                Some(details),
            );
        }
        let Some(mark) = unclosed else { return };
        std::thread::spawn(move || {
            let last = crash::last_run(mark);
            let _ = slint::invoke_from_event_loop(move || post(Event::LastRun(last)));
        });
    }

    pub(super) fn show_last_run(&mut self, last: Option<crash::LastRun>) {
        let Some(last) = last else {
            log!("the last run did not close, and Windows has no crash record of it");
            return;
        };
        log!("the last run did not close: {}", last.log_line());
        let notice = last.notice(&crash::now_local(), self.cfg.restore_session);
        let details = last.details(&self.paths.log());
        self.show_notice(Topic::LastRun, notice, Some(details));
        self.previous_run = Some(last);
    }

    pub(super) fn copy_notice_details(&mut self, id: i32) {
        let details = self.notices.get(id).and_then(|n| n.details.clone());
        let (Some(hwnd), Some(details)) = (self.hwnd, details) else {
            return;
        };
        // Kept out of clipboard history and cloud clipboard sync: the details name local paths.
        if platform::copy_secret_to_clipboard(hwnd, &details) {
            self.copied("Details copied");
        } else {
            self.clipboard_failed();
        }
    }

    /// The running build and what the updater already found: no new check, timer or request.
    /// An agent can only bring back the update notice; the user restarts from it themselves.
    pub(super) fn browser_status(
        &mut self,
        who: &Identity,
        request_restart: bool,
        game_running: Option<bool>,
    ) -> Value {
        let tabs: Vec<&Tab> = self.all_tabs().collect();
        let blockers = restart_blockers(&tabs, self.downloads_running.len(), game_running);
        let blocked = !blockers.is_empty();
        let downloaded = update::pending_version(&self.paths.root).unwrap_or_default();
        let (catalog_count, catalog_hash) = crate::mcp::catalog_summary();
        let (renderer_limit, renderer_clamped) = self.cfg.renderer_process_limit();
        let mut status = json!({
            "version": update::VERSION,
            "commit": update::COMMIT,
            "integration": "native",
            "engine": {
                "name": "cef",
                "version": update::CEF_VERSION,
            },
            "catalog": {
                "count": catalog_count,
                "hash": catalog_hash,
            },
            "renderer_process_limit": {
                "effective": renderer_limit,
                "requested_max_live_tabs": self.cfg.max_live_tabs,
                "clamped": renderer_clamped,
                "range": [2, 8],
            },
            "started_seconds_ago": self.started.elapsed().as_secs(),
            "update": {
                "source": update::RELEASES_API,
                "checks_at_start": self.cfg.auto_update,
                "checking": self.update_checking,
                "checked_seconds_ago": self.update_seen.map(|t| t.elapsed().as_secs()),
                "latest_release": self.latest_release,
                "latest_commit": self.latest_release_commit,
                "status": self.ui.get_update_status().to_string(),
                "downloaded": (!downloaded.is_empty()).then_some(&downloaded),
                "downloaded_commit": self
                    .downloaded_commit
                    .as_deref()
                    .filter(|_| !downloaded.is_empty() && downloaded == self.ui.get_update_downloaded().as_str()),
                "restart_pending": self.restart_when_checked,
            },
            "restart": {"blocked": blocked, "blocked_by": blockers},
        });
        if let Some(last) = &self.previous_run {
            status["last_run"] = last.status();
        }
        // What the user sees under the toolbar, so agents never act on something they were told.
        status["notices"] = self.notices.status();
        // Guardrails any agent switched off, with its reason, until Tachyon restarts.
        status["guardrails_off"] = crate::mcp::guardrails::status();
        if request_restart {
            let prompt = Offer {
                downloaded: &downloaded,
                restarting: self.restart_when_checked,
                blocked,
                closed: self.update_notice_closed.map(|t| t.elapsed()),
                offering: self.notices.has(Topic::Update),
            }
            .decide();
            if prompt == Prompt::Shown {
                log!("{} asked the user to restart into {downloaded}", who.name);
                self.offer_update_restart(&downloaded);
            }
            status["prompt"] = json!(prompt.name());
            status["message"] = json!(prompt.message());
            if matches!(prompt, Prompt::Shown | Prompt::AlreadyShown) && self.ui.get_fullscreen() {
                status["hidden_in_full_screen"] = json!(true);
            }
        }
        status
    }

    /// The chips of the agent tab groups that `windows` keep tabs in.
    pub(super) fn saved_groups(&self, windows: &[SessionWindow]) -> BTreeMap<String, SessionGroup> {
        windows
            .iter()
            .flat_map(|w| &w.tabs)
            .filter_map(|t| t.agent.as_ref())
            .filter_map(|agent| {
                let key = agent.group_key();
                let group = self.agent_groups.get(key)?;
                Some((
                    key.to_owned(),
                    SessionGroup {
                        label: group.label.clone(),
                        folded: group.folded,
                    },
                ))
            })
            .collect()
    }

    /// Puts a saved window's tabs back at the end of this window, in their order and unloaded
    /// until used. An agent's tab goes back to its owner and group under a new ID, which `ids`
    /// records by the old one.
    pub(super) fn restore_tabs(
        &mut self,
        saved: Vec<SessionTab>,
        groups: &mut BTreeMap<String, SessionGroup>,
        ids: &mut HashMap<TabId, TabId>,
    ) {
        for t in saved {
            let i = self.insert_unsettled(self.tabs.len(), t.url, t.title, None);
            let tab = &mut self.tabs[i];
            tab.pinned = t.pinned;
            tab.roblox_profile = t.roblox_profile;
            let Some(agent) = t.agent else {
                continue;
            };
            ids.insert(agent.id, tab.id);
            tab.agent = true;
            tab.group = agent.group_key().to_owned();
            tab.muted = agent.muted;
            tab.loose = agent.loose && !tab.pinned;
            // Pointed at the restored opener once every window is back.
            tab.opener = agent.opener;
            tab.work = agent::Activity::restored(agent);
            if let Some(group) = groups.remove(&tab.group) {
                self.agent_groups.insert(
                    tab.group.clone(),
                    AgentGroup {
                        label: group.label,
                        folded: group.folded,
                    },
                );
            }
        }
    }

    /// Once every window is back: points restored agent tabs at their restored openers, and
    /// has each agent told once, on its next tool result, which of its tabs came back as which.
    pub(super) fn finish_restore(&mut self, ids: &HashMap<TabId, TabId>) {
        if ids.is_empty() {
            return;
        }
        let mut sessions: HashMap<String, Vec<(TabId, TabId)>> = HashMap::new();
        for tab in self.all_tabs_mut() {
            let Some(old) = tab
                .work
                .previous_tab
                .filter(|old| ids.get(old) == Some(&tab.id))
            else {
                continue;
            };
            tab.opener = tab.opener.and_then(|id| ids.get(&id).copied());
            if let Some(owner) = &tab.work.owner {
                sessions
                    .entry(owner.session.clone())
                    .or_default()
                    .push((old, tab.id));
            }
        }
        log!(
            "{} agent tab(s) of {} agent session(s) came back",
            ids.len(),
            sessions.len()
        );
        mcp::restored::record(sessions);
    }

    /// Why an agent's command names a tab that is not open: restored under a new ID,
    /// from before a restart, or already closed in this run.
    pub(super) fn missing_tab(&self, id: TabId, who: Option<&mcp::agent::Identity>) -> String {
        if let Some(tab) = self.all_tabs().find(|t| t.work.previous_tab == Some(id)) {
            return format!(
                "Tachyon restarted. Tab {id} is now tab {}. Take a fresh snapshot before continuing.",
                tab.id
            );
        }
        if self.last_run.as_ref().is_some_and(|ids| ids.contains(&id)) {
            let ago = storage::relative_time(0, self.started.elapsed().as_secs());
            return format!(
                "Tab {id} not found. It is from before Tachyon restarted {ago}. Tabs that came back have new IDs; tabs lists each one's previous_tab."
            );
        }
        let closed_for_caller = who.is_some_and(|caller| {
            self.closed_tabs
                .iter()
                .any(|(closed_id, session)| *closed_id == id && session.as_str() == caller.session)
        });
        if closed_for_caller {
            return format!("Tab {id} not found: it was already closed in this run.");
        }
        format!("Tab {id} not found")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_blockers_name_the_tabs_and_treat_an_unknown_game_scan_as_running() {
        let tab = |id, set: fn(&mut Tab)| {
            let mut t = Tab::new(id, "https://example.org".into(), String::new());
            set(&mut t);
            t
        };
        let quiet = tab(1, |_| {});
        assert!(restart_blockers(&[&quiet], 0, Some(false)).is_empty());
        let typing = tab(2, |t| t.unsaved = true);
        let playing = tab(3, |t| {
            t.audible = true;
            t.muted = true;
        });
        let canvas = tab(4, |t| t.work.canvas = true);
        let found = restart_blockers(&[&quiet, &typing, &playing, &canvas], 2, Some(true));
        assert_eq!(
            Value::Object(found),
            json!({"unsaved_input":[2],"playing_media":[3],"canvas":[4],
                "downloads_running":2,"game_running":"Roblox"})
        );
        let unknown = restart_blockers(&[&quiet], 0, None);
        assert_eq!(unknown["game_running"], "unknown");
    }

    #[test]
    fn refreshed_download_keeps_only_the_matching_commit_and_hides_unknown_versions() {
        let mut commit = Some("old".to_string());
        assert_eq!(
            refreshed_download_status("v1", "v1", &mut commit),
            "Downloaded v1, restart to install"
        );
        assert_eq!(commit.as_deref(), Some("old"));
        assert_eq!(
            refreshed_download_status("v1", "v2", &mut commit),
            "Downloaded v2, restart to install"
        );
        assert_eq!(commit, None);
        commit = Some("old".to_string());
        assert_eq!(
            refreshed_download_status("v1", "unknown", &mut commit),
            "Downloaded, restart to install"
        );
        assert_eq!(commit, None);
        assert_eq!(
            download_notice("unknown"),
            "Downloaded Tachyon. Restart to install."
        );
        assert_eq!(
            download_notice("v2"),
            "Downloaded Tachyon v2. Restart to install."
        );
        commit = Some("old".to_string());
        assert_eq!(
            refreshed_download_status("v1", "", &mut commit),
            "Up to date"
        );
        assert_eq!(commit, None);
    }

    #[test]
    fn only_a_downloaded_update_with_nothing_at_stake_brings_back_the_notice() {
        let ready = Offer {
            downloaded: "v0.1.0.90",
            restarting: false,
            blocked: false,
            closed: None,
            offering: false,
        };
        assert_eq!(ready.decide(), Prompt::Shown);
        let cases = [
            (
                Offer {
                    downloaded: "",
                    ..ready
                },
                Prompt::NoUpdate,
            ),
            (
                Offer {
                    restarting: true,
                    ..ready
                },
                Prompt::Restarting,
            ),
            (
                Offer {
                    blocked: true,
                    ..ready
                },
                Prompt::Blocked,
            ),
            (
                Offer {
                    closed: Some(Duration::from_secs(60)),
                    ..ready
                },
                Prompt::ClosedRecently,
            ),
            (
                Offer {
                    closed: Some(NOTICE_REST),
                    ..ready
                },
                Prompt::Shown,
            ),
            (
                Offer {
                    offering: true,
                    ..ready
                },
                Prompt::AlreadyShown,
            ),
            // Something at stake wins even over a notice already on screen.
            (
                Offer {
                    blocked: true,
                    offering: true,
                    ..ready
                },
                Prompt::Blocked,
            ),
        ];
        for (offer, expected) in cases {
            assert_eq!(offer.decide(), expected);
            assert!(!expected.message().is_empty());
        }
    }

    #[test]
    fn agent_tabs_stay_with_their_owner_and_private_tabs_never_stay() {
        let mut tab = Tab::new(12, "https://example.org".into(), "Example".into());
        let personal = tab.saved().unwrap();
        assert!(personal.agent.is_none());
        assert_eq!(tab.restart_scope(false, true), "session URL only");
        assert_eq!(tab.restart_scope(false, false), "temporary");
        assert_eq!(tab.restart_scope(true, true), "temporary");

        // An agent tab nobody owns is nobody's to go on with.
        tab.agent = true;
        assert!(tab.saved().is_none());
        assert_eq!(tab.restart_scope(false, true), "temporary");

        let owner = Identity::new("one", "Agent", "Old");
        tab.work.owner = Some(owner.clone());
        tab.group = owner.session.clone();
        tab.opener = Some(11);
        tab.muted = true;
        tab.roblox_profile = 7;
        let saved = tab.saved().unwrap();
        assert_eq!(
            (saved.url.as_str(), saved.roblox_profile),
            (tab.url.as_str(), 7)
        );
        let agent = saved.agent.unwrap();
        assert_eq!((agent.id, agent.opener, agent.muted), (12, Some(11), true));
        assert_eq!(agent.owner, owner);
        assert_eq!(agent.group_key(), "one");
        assert!(agent.group.is_empty() && !agent.important && !agent.direct_cdp);
        assert_eq!(tab.restart_scope(false, true), "session URL only");
        assert_eq!(tab.restart_scope(false, false), "URL only on live restart");

        // A legacy or direct DevTools group keeps its own key.
        tab.work.direct_cdp = true;
        tab.group = "legacy:one:group".into();
        let direct = tab.saved().unwrap().agent.unwrap();
        assert!(direct.direct_cdp);
        assert_eq!(direct.group_key(), "legacy:one:group");

        // A blob or script cannot be resumed by opening a new document at its URL...
        for url in [
            "blob:https://example.org/1",
            "javascript:void(0)",
            "tachyon://settings",
        ] {
            tab.url = url.into();
            assert!(tab.saved().is_none(), "{url}");
        }
        // ...unless the user interacted with the tab: then it stays, still the agent's, like their own tabs do.
        tab.work.important = true;
        assert!(tab.saved().unwrap().agent.unwrap().important);
        tab.url = "about:blank".into();
        tab.work.important = false;
        assert!(tab.saved().is_some(), "a parked tab comes back");

        tab.private = true;
        assert!(tab.saved().is_none());
        assert_eq!(tab.restart_scope(false, true), "temporary");
        tab.private = false;
        tab.work.canvas = true;
        assert!(tab.saved().is_none(), "a kept Canvas comes back on its own");
        assert_eq!(tab.restart_scope(false, true), "temporary canvas");
    }

    #[test]
    fn a_saved_agent_tab_comes_back_idle_and_remembers_its_old_id() {
        let mut tab = Tab::new(30, "https://example.org/v".into(), String::new());
        tab.agent = true;
        let owner = Identity::new("one", "Agent", "");
        tab.work.owner = Some(owner.clone());
        tab.group = owner.session.clone();
        tab.work.important = true;
        let saved = tab.saved().unwrap().agent.unwrap();
        let back = agent::Activity::restored(saved);
        assert_eq!(back.owner.as_ref(), Some(&owner));
        assert_eq!(back.previous_tab, Some(30));
        assert!(back.important && !back.busy() && !back.held_for_review());
    }

    #[test]
    fn a_new_run_numbers_its_tabs_clear_of_the_last_run() {
        assert_eq!(last_run(None), None);
        assert_eq!(last_run(Some((0, 5))), None);
        assert_eq!(last_run(Some((9, 5))), None);
        assert_eq!(last_run(Some((10, 10 + RUN_IDS + 1))), None, "damaged");
        let ids = last_run(Some((1_000, 1_050))).unwrap();
        assert_eq!(ids, 1_000..1_050 + UNSAVED_IDS);
        for _ in 0..200 {
            let first = first_id(Some(&ids));
            assert!(first + RUN_IDS <= ids.start || first >= ids.end);
            assert!((1..=1 << 30).contains(&first));
        }
        // Every ID but the very last taken: a start still goes ahead.
        let all = 1..(1 << 30) - 1;
        assert!(first_id(Some(&all)) > 0);
    }

    #[test]
    fn interface_failure_restarts_only_after_the_first_minute() {
        assert!(!restart_after_ui_error(Duration::from_secs(5)));
        assert!(!restart_after_ui_error(
            UI_RECOVERY_UPTIME - Duration::from_millis(1)
        ));
        assert!(restart_after_ui_error(UI_RECOVERY_UPTIME));
        assert!(restart_after_ui_error(Duration::from_secs(4 * 3600)));
    }
}
