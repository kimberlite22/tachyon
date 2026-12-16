//! Temporary agent tabs belong to a live restart only. Pass them directly to
//! the successor, including through the staged-update relaunch, never via
//! session.json, the command line, or the environment.
use super::*;
use crate::mcp::agent::Identity;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::{Command, Stdio};

const RESUME: &str = "--resume-agent-tabs";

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
            tab.group.clone_from(&saved.owner.session);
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
