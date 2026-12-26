//! Site notifications, the browser's side: the prompt over the tab that asks, the user's answers per
//! site, the Windows notifications, and what agents see instead. The page's side is in
//! `notifications`.
//!
//! Agent tabs never pop anything at the user: a site there gets the answer the user already gave, without
//! a prompt, and what it shows goes to the agent's tool results.

use super::notices::Topic;
use super::*;
use crate::notifications::{self, toast, Call, Decision, Decisions, Shown};
use serde_json::{json, Value};

/// What an agent's tab notified or asked for, kept for its tool results; the oldest go first.
const AGENT_NOTES: usize = 20;

/// Takes a tab's Windows notifications back when the tab goes, wherever it closes: a click could
/// no longer reach its page.
pub(super) struct TabToasts(pub TabId);

impl Drop for TabToasts {
    fn drop(&mut self) {
        toast::forget_tab(self.0);
    }
}

impl Tab {
    /// Adds `note` to what the agent hears about this tab's notifications.
    fn note_for_agent(&mut self, note: Value) {
        if self.notify_notes.len() >= AGENT_NOTES {
            self.notify_notes.pop_front();
        }
        self.notify_notes.push_back(note);
    }
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl App {
    pub(super) fn decisions(&self, private: bool) -> &Decisions {
        if private {
            &self.notify_private
        } else {
            &self.notify
        }
    }

    /// Hands the user's answers to the page processes that start from now on.
    pub(super) fn publish_notify_answers(&mut self) {
        let (ordinary, private) = (self.notify.answers(), self.notify_private.answers());
        let length = ordinary.len() + private.len();
        webview::set_notify_answers(ordinary, private);
        let shown = self
            .notices
            .iter()
            .find(|n| n.topic == Topic::NotifyAnswers)
            .map(|n| n.id);
        if length > notifications::LAUNCH_ANSWERS_LIMIT {
            self.show_notice(
                Topic::NotifyAnswers,
                "You answered for too many sites for Tachyon to tell new pages up front. A page \
                 sees its site as not yet answered until it asks, and then gets your answer \
                 without a question. Removing sites under Notifications in Settings ends this.",
                None,
            );
        } else if let Some(id) = shown {
            // It no longer holds.
            self.notices.close(id);
            self.refresh_notices();
        }
    }

    /// Whether tab `t` keeps running in the background for its notifications.
    pub(super) fn keeps_notifying(&self, t: &Tab) -> bool {
        self.cfg.notify_in_background
            && !t.agent
            && self.decisions(t.private).any_allowed()
            && notifications::origin_of(&t.url)
                .is_some_and(|origin| self.decisions(t.private).allows(&origin))
    }

    /// A message from the page script in tab `idx`.
    pub(super) fn on_notify_call(&mut self, idx: usize, payload: &str) {
        let Some((origin, call)) = notifications::parse_call(payload) else {
            debug!("tab {}: unreadable notification call", self.tabs[idx].id);
            return;
        };
        // The page may have gone to another site since it sent this; only its own counts.
        if notifications::origin_of(&self.tabs[idx].url).as_deref() != Some(origin.as_str()) {
            return;
        }
        match call {
            Call::Ask => self.notify_ask(idx, origin),
            Call::Show(shown) => self.notify_show(idx, &origin, shown),
            Call::Close(id) => toast::hide(self.tabs[idx].id, id),
            Call::Push => self.notify_push(idx, &origin),
        }
    }

    fn notify_ask(&mut self, idx: usize, origin: String) {
        let tab = &self.tabs[idx];
        let decided = self.decisions(tab.private).get(&origin);
        if decided.is_none() && !tab.agent {
            if !tab.private {
                debug!("tab {}: {origin} asks to show notifications", tab.id);
            }
            self.tabs[idx].notify_ask = Some(origin);
            if idx == self.active {
                self.refresh_site_prompt();
            }
            return;
        }
        let tab = &mut self.tabs[idx];
        if decided.is_none() {
            tab.note_for_agent(json!({
                "site": notifications::site_label(&origin), "asked": "notifications",
                "unix_ms": now_unix_ms(),
                "note": "Only the user can allow a site's notifications, from a tab of their own.",
            }));
        }
        if let Some(view) = &tab.view {
            view.tell_page(&notifications::state_script(decided));
        }
    }

    fn notify_show(&mut self, idx: usize, origin: &str, shown: Shown) {
        let tab = &self.tabs[idx];
        let reply = |tab: &Tab, kind: &str| {
            if let Some(view) = &tab.view {
                view.tell_page(&notifications::event_script(kind, shown.id));
            }
        };
        if !self.decisions(tab.private).allows(origin) {
            reply(tab, "error");
            return;
        }
        if tab.agent {
            let tab = &mut self.tabs[idx];
            tab.note_for_agent(notifications::agent_record(origin, &shown, now_unix_ms()));
            reply(tab, "show");
            return;
        }
        // A private tab's icon is never written to disk.
        let icon = (!tab.private)
            .then(|| self.favicons.borrow().file_of(&tab.url))
            .flatten();
        let note = toast::Note {
            tab: tab.id,
            page_id: shown.id,
            origin,
            title: &shown.title,
            body: &shown.body,
            tag: &shown.tag,
            silent: shown.silent,
            sticky: shown.sticky,
            icon,
        };
        match toast::show(&note, &self.paths.root) {
            Ok(()) => reply(tab, "show"),
            Err(e) => {
                log!("tab {}: notification from {origin} not shown: {e}", tab.id);
                reply(tab, "error");
                // Once a run per reason: the next notification would only repeat it.
                if self.toast_error.as_deref() != Some(e.as_str()) {
                    self.toast_error = Some(e.clone());
                    let site = notifications::site_label(origin).to_string();
                    self.show_notice(
                        Topic::Notifications,
                        format!("Could not show a notification from {site}. {e}."),
                        None,
                    );
                }
            }
        }
    }

    fn notify_push(&mut self, idx: usize, origin: &str) {
        let site = notifications::site_label(origin).to_string();
        let note = format!(
            "{site} tried to turn on push messages. Tachyon turns them off because they go \
             through Google's servers. The site can still notify while it is open in a tab."
        );
        if self.tabs[idx].agent {
            self.tabs[idx].note_for_agent(json!({
                "site": site, "asked": "push", "unix_ms": now_unix_ms(), "note": note,
            }));
        } else if self.push_told.insert(origin.to_string()) {
            log!("{site} asked for push messages, which Tachyon turns off");
            self.show_notice(Topic::Push, note, None);
        }
    }

    /// Shows the active tab's question, if it has one, in this window.
    pub(super) fn refresh_site_prompt(&self) {
        if self.show_permission() {
            return;
        }
        let site = self
            .tabs
            .get(self.active)
            .filter(|_| self.page() == Page::Web)
            .and_then(|t| t.notify_ask.as_deref())
            .map_or("", notifications::site_label);
        self.ui.set_site_prompt_id(0);
        self.ui.set_site_once(false);
        self.ui.set_site_prompt(if site.is_empty() {
            SharedString::new()
        } else {
            format!("Allow notifications from {site}?").into()
        });
    }

    /// The user answered the active tab's question: 1 Allow, 2 Block, 0 neither (the close button).
    pub(super) fn answer_notification(&mut self, answer: i32) {
        let idx = self.active;
        let Some(origin) = self.tabs.get_mut(idx).and_then(|t| t.notify_ask.take()) else {
            return;
        };
        let private = self.tabs[idx].private;
        let decision = match answer {
            1 => Decision::Allow,
            2 => Decision::Block,
            _ => {
                // Nothing is remembered; the page hears "default" and may ask again later.
                if let Some(view) = &self.tabs[idx].view {
                    view.tell_page(&notifications::state_script(None));
                }
                self.refresh_site_prompt();
                return;
            }
        };
        self.decide_site(&origin, private, Some(decision));
    }

    /// Records the user's answer about `origin` (`None` forgets it) and passes it to every page of
    /// that site, in ordinary tabs or in private ones.
    pub(super) fn decide_site(&mut self, origin: &str, private: bool, decision: Option<Decision>) {
        let store = if private {
            &mut self.notify_private
        } else {
            &mut self.notify
        };
        store.set(origin, decision);
        if let Err(e) = store.save_if_dirty() {
            log!("cannot save notifications.json: {e}");
            self.set_status("Could not save notification settings");
        }
        if !private {
            log!(
                "notifications from {origin}: {}",
                match decision {
                    Some(Decision::Allow) => "allowed",
                    Some(Decision::Block) => "blocked",
                    None => "ask again",
                }
            );
        }
        self.publish_notify_answers();
        let script = notifications::state_script(decision);
        self.for_each_window(|app| {
            for tab in app.tabs.iter_mut().filter(|t| t.private == private) {
                let here = notifications::origin_of(&tab.url).as_deref() == Some(origin);
                if let Some(view) = &tab.view {
                    view.send_notify_answers();
                    if here {
                        view.tell_page(&script);
                    }
                }
                if tab.notify_ask.as_deref() == Some(origin) {
                    tab.notify_ask = None;
                }
            }
            app.refresh_site_prompt();
        });
        self.refresh_notify_sites();
        self.apply_policy(false);
    }

    /// The sites in Settings, in every window.
    pub(super) fn refresh_notify_sites(&self) {
        let rows: Vec<SiteData> = self
            .notify
            .iter()
            .map(|(origin, decision)| SiteData {
                origin: origin.into(),
                site: notifications::site_label(origin).into(),
                allowed: decision == Decision::Allow,
            })
            .collect();
        self.models.notify_sites.set_vec(rows);
    }

    /// The user clicked or closed one of the tab's Windows notifications. The event already brought
    /// this window's state in (`handle`).
    pub(super) fn on_toast(&mut self, feedback: toast::Feedback) {
        let (tab, page_id, kind) = match feedback {
            toast::Feedback::Clicked(tab, id) => (tab, id, "click"),
            toast::Feedback::Closed(tab, id) => (tab, id, "close"),
        };
        let Some(idx) = self.index_of(tab) else {
            return;
        };
        if let Some(view) = &self.tabs[idx].view {
            view.tell_page(&notifications::event_script(kind, page_id));
        }
        if kind == "click" {
            self.activate_for(idx, ResumeCause::UserInput);
            if let Some(hwnd) = self.hwnd {
                win::bring_to_front(hwnd);
            }
        }
    }
}
