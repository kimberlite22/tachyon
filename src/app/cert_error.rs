//! Invalid or self-signed HTTPS certificate warnings for user-visible tabs.
//! Agent tabs never reach this UI because their certificate callbacks are canceled immediately.

use super::*;
use crate::webview::CertErrorInfo;

/// An unanswered main-frame certificate error displayed over the previous page.
#[derive(Clone, Debug)]
pub(super) struct CertErrorState {
    pub info: CertErrorInfo,
    /// Title of the page underneath, restored on Go back or if that page navigates on its own.
    title: String,
    /// Address Chromium last reported for the page underneath while the warning covers it.
    pub under: Option<String>,
}

impl CertErrorState {
    pub fn title(&self) -> &str {
        &self.title
    }
}

impl App {
    pub(super) fn bypassed_certificate(&self, tab: &Tab) -> bool {
        let hosts = if tab.private {
            &tab.private_cert_hosts
        } else if let Some(hosts) = self.bypassed_cert_hosts.get(&tab.roblox_profile) {
            hosts
        } else {
            return false;
        };
        !hosts.is_empty()
            && tab.url.starts_with("https://")
            && url_input::host_of(&tab.url).is_some_and(|host| hosts.contains(&host))
    }

    pub(super) fn remember_cert_bypass(&mut self, mut host: String) {
        let tab = &mut self.current.tabs[self.current.active];
        host.make_ascii_lowercase();
        if tab.private {
            tab.private_cert_hosts.insert(host);
        } else {
            self.bypassed_cert_hosts
                .entry(tab.roblox_profile)
                .or_default()
                .insert(host);
            for slot in &self.parked {
                if slot
                    .tabs
                    .get(slot.active)
                    .is_some_and(|t| self.bypassed_certificate(t))
                {
                    slot.ui.set_site_kind("cert-error".into());
                }
            }
        }
    }

    pub(super) fn on_cert_error(&mut self, idx: usize, info: CertErrorInfo) {
        let is_active = idx == self.active;
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        if tab.agent {
            if let Some(view) = &tab.view {
                view.cancel_cert_error();
            }
            return;
        }
        if tab
            .view
            .as_ref()
            .is_none_or(|view| !view.has_cert_error(&info))
        {
            return;
        }
        log!(
            "tab {}: certificate warning ({}, {})",
            tab.id,
            info.reason,
            info.code_name
        );
        let prior_title = tab
            .cert_error
            .take()
            .map(|c| c.title)
            .or_else(|| tab.blocked.take().map(|b| b.title().to_string()))
            .unwrap_or_else(|| tab.title.clone());
        let state = CertErrorState {
            info: info.clone(),
            title: prior_title,
            under: None,
        };
        tab.work.load_error = Some(format!(
            "Certificate error for {}: {} ({})",
            info.host, info.reason, info.code_name
        ));
        tab.loading = false;
        tab.url = info.url;
        tab.title = info.host;
        tab.favicon = Image::default();
        tab.find = None;
        tab.cert_error = Some(state);
        self.refresh_tabs();
        if is_active {
            self.sync_address();
            self.refresh_toolbar();
            self.refresh_title();
            self.layout_views();
            if let Some(hwnd) = self.hwnd.filter(|_| !self.address_focused) {
                win::focus_main_window(hwnd);
            }
        }
    }

    /// Cancels the pending certificate callback and returns to the previous page or new tab.
    pub(super) fn cert_error_go_back(&mut self) {
        self.leave_cert_error();
    }

    /// Continues the pending HTTPS load after an explicit user click on Proceed anyway.
    /// Chromium keeps the exception only inside this RequestContext for the current session.
    pub(super) fn cert_error_proceed(&mut self) {
        let idx = self.active;
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        if tab.agent {
            if let Some(view) = &tab.view {
                view.cancel_cert_error();
            }
            tab.cert_error = None;
            return;
        }
        let Some(view) = &tab.view else {
            return;
        };
        let Some(state) = tab
            .cert_error
            .take_if(|s| s.info.can_proceed() && view.proceed_cert_error(&s.info))
        else {
            return;
        };
        log!(
            "tab {}: the user chose to proceed past certificate error ({})",
            tab.id,
            state.info.code_name
        );
        tab.work.load_error = None;
        tab.loading = true;
        self.remember_cert_bypass(state.info.host);
        self.refresh_tabs();
        self.sync_address();
        self.refresh_toolbar();
        self.refresh_title();
        self.layout_views();
        self.with_active_view(WebView::focus);
    }

    /// Leaves an active certificate warning by canceling its callback and restoring the page
    /// underneath, or opening the new tab page if there was no prior page.
    pub(super) fn leave_cert_error(&mut self) -> bool {
        let idx = self.active;
        let Some(state) = self.tabs.get_mut(idx).and_then(|t| t.cert_error.take()) else {
            return false;
        };
        let tab = &mut self.tabs[idx];
        if let Some(view) = &tab.view {
            view.cancel_cert_error();
        }
        tab.work.load_error = None;
        let under = state
            .under
            .or_else(|| tab.view.as_ref().and_then(WebView::url))
            .filter(|u| u != "about:blank" && u != &state.info.url);
        match under {
            Some(url) => {
                tab.url = url;
                tab.title = state.title;
                self.set_tab_favicon_from_cache(idx);
                self.session_dirty = true;
                self.activate(idx);
            }
            None => self.navigate_active(String::new()),
        }
        true
    }

    pub(super) fn refresh_cert_error(&self) {
        let info = self
            .tabs
            .get(self.active)
            .and_then(|t| t.cert_error.as_ref())
            .filter(|_| self.page() == Page::Web)
            .map(|s| &s.info);
        show_warning(&self.ui, info);
    }
}

pub(super) fn show_warning(ui: &AppWindow, info: Option<&CertErrorInfo>) {
    ui.set_cert_error_can_proceed(info.is_some_and(CertErrorInfo::can_proceed));
    ui.set_cert_error_host(info.map_or_else(SharedString::new, |i| i.host.as_str().into()));
    ui.set_cert_error_reason(info.map_or_else(SharedString::new, |i| i.reason.as_str().into()));
    ui.set_cert_error_detail(info.map_or_else(SharedString::new, |i| i.detail.as_str().into()));
}
