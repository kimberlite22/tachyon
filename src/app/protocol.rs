//! External app / custom protocol link prompts, saved allowlist actions, and OS launch.
//!
//! Agent tabs never auto-launch OS applications and never show a prompt to the user.
//! Private tabs keep "Always allow" choices in memory only.

use super::notices::Topic;
use super::*;
use crate::external_protocol::{self, Allowlist, PendingPrompt};
use crate::notifications;

impl App {
    fn protocol_allowlist(&self, private: bool) -> &Allowlist {
        if private {
            &self.protocols_private
        } else {
            &self.protocols
        }
    }

    pub(super) fn on_external_protocol(&mut self, idx: usize, url: String, origin: Option<String>) {
        // A typed address shows until something loads. The page under this one stays, so show
        // that page's address again.
        if external_protocol::leaves_browser(&self.tabs[idx].url) {
            if let Some(url) = self.tabs[idx].view.as_ref().and_then(|v| v.url()) {
                self.tabs[idx].url = url;
                self.session_dirty = true;
                self.refresh_tabs();
                if idx == self.active {
                    self.sync_address();
                    self.refresh_toolbar();
                }
            }
        }
        let tab = &self.tabs[idx];
        if tab.view.is_none() {
            return;
        }
        if tab.agent {
            log!("tab {}: ignored external app link on agent tab", tab.id);
            return;
        }
        let validated = match external_protocol::validate_external_url(&url) {
            Ok(v) => v,
            Err(refused) => {
                log!("tab {}: refused external app link: {refused}", tab.id);
                self.show_notice(
                    Topic::ExternalProtocolRefused,
                    refused.notice(origin.as_deref()),
                    None,
                );
                return;
            }
        };
        if tab.protocol_prompt.as_ref().is_some_and(|p| {
            p.url == validated.url && p.scheme == validated.scheme && p.origin == origin
        }) {
            // Already asking about this very link.
            return;
        }
        if let Some(ref origin) = origin {
            if self
                .protocol_allowlist(tab.private)
                .allows(origin, &validated.scheme)
            {
                let tab_id = tab.id;
                if self.tabs[idx].protocol_prompt.as_ref().is_some_and(|p| {
                    p.origin.as_deref() == Some(origin.as_str()) && p.scheme == validated.scheme
                }) {
                    self.tabs[idx].protocol_prompt = None;
                    if idx == self.active {
                        self.refresh_protocol_prompt();
                        self.layout_views();
                    }
                }
                self.launch_external(tab_id, &validated.scheme, &validated.url);
                return;
            }
        }
        let app_label = platform::external_app_name(&validated.scheme)
            .unwrap_or_else(|| validated.scheme.clone());
        self.tabs[idx].protocol_prompt = Some(PendingPrompt::new(validated, origin, app_label));
        if idx == self.active {
            self.refresh_protocol_prompt();
            self.layout_views();
        }
    }

    pub(super) fn refresh_protocol_prompt(&self) {
        let prompt = self
            .tabs
            .get(self.active)
            .filter(|_| self.page() == Page::Web)
            .and_then(|t| t.protocol_prompt.as_ref());
        match prompt {
            Some(p) => {
                self.ui.set_protocol_prompt_id(p.id.to_string().into());
                self.ui.set_protocol_prompt_text(p.headline().into());
                self.ui.set_protocol_prompt_can_allow(p.origin.is_some());
            }
            None => {
                self.ui.set_protocol_prompt_id(SharedString::new());
                self.ui.set_protocol_prompt_text(SharedString::new());
                self.ui.set_protocol_prompt_can_allow(false);
            }
        }
    }

    /// The user answered the active tab's external protocol prompt:
    /// 1 Open once, 2 Always allow for this origin and scheme, 0 Cancel. `id` is the prompt the
    /// user pressed on, which another may have replaced since.
    pub(super) fn answer_protocol_prompt(&mut self, id: u64, answer: i32) {
        let idx = self.active;
        let Some(prompt) = self
            .tabs
            .get_mut(idx)
            .and_then(|t| PendingPrompt::take(&mut t.protocol_prompt, id))
        else {
            log!("ignored an answer to an external app prompt that is no longer shown");
            return;
        };
        let (tab_id, private) = (self.tabs[idx].id, self.tabs[idx].private);
        self.refresh_protocol_prompt();
        self.layout_views();
        match answer {
            1 => self.launch_external(tab_id, &prompt.scheme, &prompt.url),
            2 => {
                if let Some(ref origin) = prompt.origin {
                    self.allow_protocol_always(origin, &prompt.scheme, private);
                }
                self.launch_external(tab_id, &prompt.scheme, &prompt.url);
            }
            _ => {}
        }
    }

    fn allow_protocol_always(&mut self, origin: &str, scheme: &str, private: bool) {
        let store = if private {
            &mut self.protocols_private
        } else {
            &mut self.protocols
        };
        store.allow(origin, scheme);
        if let Err(e) = store.save_if_dirty() {
            log!("cannot save external-protocols.json: {e}");
            self.set_status("Could not save external app settings");
            self.show_notice(
                Topic::ExternalProtocol,
                format!("Could not save external app settings: {e}"),
                None,
            );
        }
        log!(
            "external protocol {} allowed{}",
            scheme,
            if private {
                " in memory for private tabs"
            } else {
                ""
            }
        );
        self.for_each_window(|app| {
            for tab in app.tabs.iter_mut().filter(|t| t.private == private) {
                if tab
                    .protocol_prompt
                    .as_ref()
                    .is_some_and(|p| p.origin.as_deref() == Some(origin) && p.scheme == scheme)
                {
                    tab.protocol_prompt = None;
                }
            }
            app.refresh_protocol_prompt();
            app.layout_views();
        });
        if !private {
            self.refresh_protocol_sites();
        }
    }

    fn launch_external(&mut self, tab_id: TabId, scheme: &str, url: &str) {
        match platform::open_external(url) {
            Ok(()) => log!("tab {tab_id}: opened external {scheme} link"),
            Err(e) => {
                log!("tab {tab_id}: could not open external {scheme} link: {e}");
                self.show_notice(
                    Topic::ExternalProtocol,
                    format!("Could not open {scheme} link. {e}."),
                    None,
                );
            }
        }
    }

    pub(super) fn remove_protocol_allow(&mut self, origin: &str, scheme: &str) {
        if !self.protocols.remove(origin, scheme) {
            return;
        }
        if let Err(e) = self.protocols.save_if_dirty() {
            log!("cannot save external-protocols.json: {e}");
            self.show_notice(
                Topic::ExternalProtocol,
                format!("Could not save external app settings: {e}"),
                None,
            );
        }
        log!("removed external protocol {scheme} allow rule");
        self.refresh_protocol_sites();
    }

    pub(super) fn clear_protocol_allows(&mut self) {
        if !self.protocols.clear_all() {
            return;
        }
        if let Err(e) = self.protocols.save_if_dirty() {
            log!("cannot save external-protocols.json: {e}");
            self.show_notice(
                Topic::ExternalProtocol,
                format!("Could not save external app settings: {e}"),
                None,
            );
        }
        log!("cleared all external protocol allow rules");
        self.refresh_protocol_sites();
    }

    pub(super) fn refresh_protocol_sites(&self) {
        let rows: Vec<ProtocolSiteData> = self
            .protocols
            .iter()
            .map(|(origin, scheme)| ProtocolSiteData {
                origin: origin.into(),
                site: notifications::site_label(origin).into(),
                scheme: scheme.into(),
            })
            .collect();
        self.models.protocol_sites.set_vec(rows);
    }
}
