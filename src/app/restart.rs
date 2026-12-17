//! Temporary agent tabs belong to a live restart only. Pass them directly to
//! the successor, including through the staged-update relaunch, never via
//! session.json, the command line, or the environment.
//!
//! Agents can read what a restart would install and interrupt, and bring back the update
//! notice. Only Tim restarts Tachyon.
use super::*;
use crate::mcp::agent::Identity;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::{Command, Stdio};

const RESUME: &str = "--resume-agent-tabs";

/// After Tim closes the update notice, agents wait this long before showing it again.
const NOTICE_REST: Duration = Duration::from_secs(10 * 60);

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

/// The answer to an agent's request to offer Tim the update restart.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Prompt {
    NoUpdate,
    Restarting,
    Blocked,
    ClosedRecently,
    OtherNotice,
    AlreadyShown,
    Shown,
}

struct Offer<'a> {
    downloaded: &'a str,
    /// Tim already clicked Restart; Tachyon restarts when its update check ends.
    restarting: bool,
    blocked: bool,
    closed: Option<Duration>,
    notice: &'a str,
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
        } else if self.offering && !self.notice.is_empty() {
            Prompt::AlreadyShown
        } else if self.closed.is_some_and(|ago| ago < NOTICE_REST) {
            Prompt::ClosedRecently
        } else if !self.notice.is_empty() {
            Prompt::OtherNotice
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
            Prompt::OtherNotice => "other_notice",
            Prompt::AlreadyShown => "already_shown",
            Prompt::Shown => "shown",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Prompt::NoUpdate => "No update is downloaded in this run (see update.status), and agents cannot start a check. Ask Tim in chat to use Restart in the Tachyon menu or Settings; it looks for the newest build first.",
            Prompt::Restarting => "Tim already asked for a restart. Tachyon restarts when its update check ends.",
            Prompt::Blocked => "A restart now would interrupt what restart.blocked_by lists. Nothing was shown. Ask Tim in chat when it is safe.",
            Prompt::ClosedRecently => "Tim closed the update notice less than 10 minutes ago. Nothing was shown. Ask him in chat instead.",
            Prompt::OtherNotice => "Another notice is showing. Nothing was replaced. Ask Tim in chat instead.",
            Prompt::AlreadyShown | Prompt::Shown => "Tim sees the update notice with Restart now. Nothing restarts until he clicks it.",
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Handoff {
    next_id: TabId,
    tabs: Vec<PendingTab>,
}

#[derive(Serialize, Deserialize)]
struct PendingTab {
    id: TabId,
    opener: Option<TabId>,
    url: String,
    title: String,
    owner: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct_cdp_group: Option<String>,
    muted: bool,
    profile: u64,
}

impl Tab {
    fn can_handoff_url(&self) -> bool {
        self.agent
            && !self.private
            && !self.work.important
            && self.work.owner.is_some()
            && ["https://", "http://", "file://"]
                .iter()
                .any(|prefix| self.url.starts_with(prefix))
    }

    pub(super) fn restart_scope(&self, forget: bool) -> &'static str {
        if self.work.canvas {
            if !forget && self.work.board.as_ref().is_some_and(|b| b.kept) {
                return "saved canvas";
            }
            return "temporary canvas";
        }
        if self.can_handoff_url() {
            return "URL only on live restart";
        }
        if !self.private && !forget && (!self.agent || self.work.important) {
            return "session URL only";
        }
        "temporary"
    }
}

impl PendingTab {
    fn capture(tab: &Tab, group: Option<&AgentGroup>) -> Option<Self> {
        // Kept pages already come back as personal tabs. A blob or script
        // cannot be resumed by navigating a new document to its URL.
        if !tab.can_handoff_url() {
            return None;
        }
        let mut owner = tab.work.owner.clone()?;
        if let Some(group) = group {
            owner.label.clone_from(&group.label);
        }
        Some(Self {
            id: tab.id,
            opener: tab.opener,
            url: tab.url.clone(),
            title: tab.title.clone(),
            owner,
            direct_cdp_group: tab.work.direct_cdp.then(|| tab.group.clone()),
            muted: tab.muted,
            profile: tab.roblox_profile,
        })
    }
}

impl Handoff {
    pub(super) fn receive() -> Self {
        if !std::env::args_os().any(|arg| arg == RESUME) {
            return Self::default();
        }
        serde_json::from_reader(io::stdin().lock()).unwrap_or_else(|e| {
            log!("Could not receive agent tabs on restart: {e}");
            Self::default()
        })
    }

    // The calling process is exiting. The successor must outlive it.
    pub(super) fn launch(
        &self,
        exe: &Path,
        args: impl IntoIterator<Item = OsString>,
    ) -> io::Result<std::process::Child> {
        let mut command = Command::new(exe);
        command.args(args.into_iter().filter(|arg| *arg != RESUME));
        if self.tabs.is_empty() {
            return command.spawn();
        }
        let mut child = command.arg(RESUME).stdin(Stdio::piped()).spawn()?;
        let mut pipe = io::BufWriter::new(child.stdin.take().expect("piped stdin"));
        if let Err(e) = serde_json::to_writer(&mut pipe, self)
            .map_err(io::Error::other)
            .and_then(|_| pipe.flush())
        {
            log!("Could not hand off agent tabs on restart: {e}");
        }
        Ok(child)
    }

    pub(super) fn first_id(&self) -> TabId {
        // Old commands must never target a different tab, even a personal one.
        agent::id_base().max(self.next_id)
    }
}

impl App {
    /// The notice with Restart now, as the updater shows it once a download is ready.
    pub(super) fn offer_update_restart(&self, version: &str) {
        self.set_notice(format!("Downloaded Tachyon {version}. Restart to install.").into());
        self.set_update_ready(true);
    }

    /// The running build and what the updater already found: no new check, timer or request.
    /// An agent can only bring back the update notice; Tim restarts from it himself.
    pub(super) fn browser_status(
        &mut self,
        who: &Identity,
        request_restart: bool,
        game_running: Option<bool>,
    ) -> Value {
        let tabs: Vec<&Tab> = self.all_tabs().collect();
        let blockers = restart_blockers(&tabs, self.downloads_running.len(), game_running);
        let blocked = !blockers.is_empty();
        let downloaded = self.ui.get_update_downloaded().to_string();
        let mut status = json!({
            "version": update::VERSION,
            "commit": update::COMMIT,
            "started_seconds_ago": self.started.elapsed().as_secs(),
            "update": {
                "checks_at_start": self.cfg.auto_update,
                "checking": self.update_checking,
                "checked_seconds_ago": self.update_seen.map(|t| t.elapsed().as_secs()),
                "latest_release": self.latest_release,
                "status": self.ui.get_update_status().to_string(),
                "downloaded": (!downloaded.is_empty()).then_some(&downloaded),
                "restart_pending": self.restart_when_checked,
            },
            "restart": {"blocked": blocked, "blocked_by": blockers},
        });
        if request_restart {
            let notice = self.ui.get_notice();
            let prompt = Offer {
                downloaded: &downloaded,
                restarting: self.restart_when_checked,
                blocked,
                closed: self.update_notice_closed.map(|t| t.elapsed()),
                notice: &notice,
                offering: self.ui.get_update_ready(),
            }
            .decide();
            if prompt == Prompt::Shown {
                log!("{} asked Tim to restart into {downloaded}", who.name);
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

    pub(super) fn agent_handoff(&self) -> Handoff {
        Handoff {
            next_id: self.next_id,
            tabs: self
                .all_tabs()
                .filter_map(|tab| PendingTab::capture(tab, self.agent_groups.get(&tab.group)))
                .collect(),
        }
    }

    pub(super) fn resume_agent_tabs(&mut self, handoff: Handoff) {
        if handoff.tabs.is_empty() {
            return;
        }
        // All restored groups start in the background of the first window.
        // Keep the pages cold until the agent or the user requests them.
        let first = self.tabs.len();
        let mut ids = HashMap::new();
        for saved in handoff.tabs {
            let i = self.insert_unsettled(self.tabs.len(), saved.url, saved.title, None);
            let tab = &mut self.tabs[i];
            ids.insert(saved.id, tab.id);
            tab.agent = true;
            tab.work.previous_tab = Some(saved.id);
            tab.work.direct_cdp = saved.direct_cdp_group.is_some();
            tab.group = saved
                .direct_cdp_group
                .unwrap_or_else(|| saved.owner.session.clone());
            self.agent_groups
                .entry(tab.group.clone())
                .or_default()
                .label
                .clone_from(&saved.owner.label);
            tab.work.owner = Some(saved.owner);
            tab.muted = saved.muted;
            tab.roblox_profile = saved.profile;
            tab.opener = saved.opener;
        }
        for tab in &mut self.tabs[first..] {
            tab.opener = tab.opener.and_then(|id| ids.get(&id).copied());
        }
        self.settle_tabs();
        self.refresh_tabs();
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
    fn only_a_downloaded_update_with_nothing_at_stake_brings_back_the_notice() {
        let ready = Offer {
            downloaded: "v0.1.0.90",
            restarting: false,
            blocked: false,
            closed: None,
            notice: "",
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
                    notice: "Could not open Roblox profile.",
                    ..ready
                },
                Prompt::OtherNotice,
            ),
            (
                Offer {
                    notice: "Downloaded Tachyon v0.1.0.90. Restart to install.",
                    offering: true,
                    ..ready
                },
                Prompt::AlreadyShown,
            ),
            // Something at stake wins even over a notice already on screen.
            (
                Offer {
                    blocked: true,
                    notice: "Downloaded Tachyon v0.1.0.90. Restart to install.",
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
    fn only_temporary_owned_pages_cross_the_restart_pipe() {
        let mut tab = Tab::new(12, "https://example.org".into(), "Example".into());
        assert!(PendingTab::capture(&tab, None).is_none());
        tab.agent = true;
        assert!(PendingTab::capture(&tab, None).is_none());
        tab.work.owner = Some(Identity::new("one", "Agent", "Old"));
        assert_eq!(tab.restart_scope(false), "URL only on live restart");
        tab.private = true;
        assert_eq!(tab.restart_scope(false), "temporary");
        assert!(PendingTab::capture(&tab, None).is_none());
        tab.private = false;
        tab.work.important = true;
        assert_eq!(tab.restart_scope(false), "session URL only");
        assert_eq!(tab.restart_scope(true), "temporary");
        assert!(PendingTab::capture(&tab, None).is_none());
        tab.work.important = false;
        tab.opener = Some(11);
        tab.muted = true;
        tab.roblox_profile = 7;
        let group = AgentGroup {
            label: "Research".into(),
            folded: false,
        };
        let handoff = Handoff {
            next_id: 14,
            tabs: vec![PendingTab::capture(&tab, Some(&group)).unwrap()],
        };
        let data = serde_json::to_vec(&handoff).unwrap();
        let received: Handoff = serde_json::from_slice(&data).unwrap();
        assert!(received.first_id() >= handoff.next_id);
        let saved = &received.tabs[0];
        assert_eq!(saved.id, tab.id);
        assert_eq!(saved.url, tab.url);
        assert_eq!(saved.opener, tab.opener);
        assert_eq!(saved.owner, Identity::new("one", "Agent", "Research"));
        assert!(saved.muted);
        assert_eq!(saved.profile, 7);
        assert!(saved.direct_cdp_group.is_none());
        tab.work.direct_cdp = true;
        tab.group = "legacy:one:group".into();
        let direct = PendingTab::capture(&tab, None).unwrap();
        assert_eq!(direct.direct_cdp_group.as_deref(), Some(tab.group.as_str()));
        for url in [
            "blob:https://example.org/1",
            "javascript:void(0)",
            "tachyon://settings",
        ] {
            tab.url = url.into();
            assert!(PendingTab::capture(&tab, None).is_none());
        }
    }
}
