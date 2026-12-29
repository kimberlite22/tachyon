//! Sites the ad blocker turns away. A page the tab would open shows Tachyon's blocked page in its
//! place, saying which list blocked it, with Open once and Always allow. What a page itself loads
//! from blocked hosts stays blocked without a word, and the page info button lists it.

use super::*;
use crate::adblock::{self, Rule};
use crate::notifications::{origin_of, Decision};
use serde_json::{json, Value};

/// Hosts the page info menu names before it says how many more there are.
const MENU_HOSTS: usize = 12;

/// A site the ad blocker kept a tab from opening, shown in its place until the tab moves on.
#[derive(Clone, Debug)]
pub(super) struct BlockedSite {
    pub url: String,
    pub host: String,
    pub rule: Rule,
    /// The title of the page the tab stays on underneath, for Back.
    pub(super) title: String,
    /// The address Chromium last reported for the page underneath: a cancelled navigation can
    /// report the old page's address again, which must not replace the blocked one on screen.
    pub under: Option<String>,
}

impl BlockedSite {
    /// The title of the page the tab stays on underneath.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// What an agent reads in the tab's error.
    pub fn agent_error(&self) -> String {
        format!(
            "Tachyon's ad blocker blocked {}: {} open, go and check open it with unblock=true \
             once, in that tab only, or with always_allow=true everywhere from now on, which \
             adds @@{} to blocklist.txt. The site's switch in the page info menu blocks it again.",
            self.host,
            self.rule.reason(),
            adblock::site_domain(&self.host)
        )
    }

    pub fn agent_json(&self) -> Value {
        json!({"host":self.host, "blocked_by":self.rule.domain, "list":self.rule.list()})
    }
}

impl Tab {
    /// The site name for the log: none of a private tab's.
    fn host_for_log<'a>(&self, host: &'a str) -> &'a str {
        if self.private {
            "a site in a private tab"
        } else {
            host
        }
    }
}

impl App {
    pub(super) fn on_blocked(&mut self, idx: usize, url: String, host: String, rule: Rule) {
        let is_active = idx == self.active;
        let tab = &mut self.tabs[idx];
        log!(
            "tab {}: did not open {}: on the {} list",
            tab.id,
            tab.host_for_log(&host),
            rule.list()
        );
        let site = BlockedSite {
            url: url.clone(),
            host,
            rule,
            title: tab
                .blocked
                .take()
                .map_or_else(|| tab.title.clone(), |b| b.title),
            under: None,
        };
        tab.work.load_error = Some(site.agent_error());
        tab.loading = false;
        tab.url = url;
        tab.title = site.host.clone();
        tab.favicon = Image::default();
        tab.find = None;
        tab.blocked = Some(site);
        self.session_dirty = true;
        self.refresh_tabs();
        if is_active {
            self.sync_address();
            self.refresh_toolbar();
            self.refresh_title();
            self.layout_views();
            // Keys belong to the blocked page now, not to the page hidden behind it.
            if let Some(hwnd) = self.hwnd.filter(|_| !self.address_focused) {
                win::focus_main_window(hwnd);
            }
        }
    }

    /// The blocked site of the active tab: its host and address.
    fn blocked_site(&self) -> Option<(usize, String, String)> {
        let idx = self.active;
        let site = self.tabs.get(idx)?.blocked.as_ref()?;
        Some((idx, site.host.clone(), site.url.clone()))
    }

    /// Open once: the site loads in this tab, and stays open there while the tab stays on it.
    pub(super) fn open_blocked_once(&mut self) {
        let Some((idx, host, url)) = self.blocked_site() else {
            return;
        };
        let tab = &self.tabs[idx];
        tab.blocks.allow_once(&host);
        log!(
            "tab {}: the user opened {} once past the ad blocker",
            tab.id,
            tab.host_for_log(&host)
        );
        self.user_navigation(idx);
        self.navigate_active(url);
    }

    /// Always allow: the site is let through everywhere from now on, kept as an `@@` line.
    pub(super) fn always_allow_blocked(&mut self) {
        let Some((idx, host, url)) = self.blocked_site() else {
            return;
        };
        self.allow_always(self.tabs[idx].id, adblock::site_domain(&host), "user");
        self.user_navigation(idx);
        self.navigate_active(url);
    }

    /// Lets `domain` through everywhere from now on, as `who` asked.
    fn allow_always(&mut self, tab: TabId, domain: &str, who: &str) {
        match self.blocklist.allow_always(domain) {
            Ok(_) => log!("tab {tab}: {who} always allows {domain} past the ad blocker"),
            Err(e) => {
                log!("tab {tab}: {e}");
                let text = if self.blocklist.is_allowed(domain) {
                    format!("{domain} is allowed until Tachyon closes. {e}")
                } else {
                    e
                };
                self.show_notice(notices::Topic::Blocklist, text, None);
            }
        }
    }

    /// Back from the blocked page: the page the tab stayed on comes back, or the new tab page.
    pub(super) fn leave_blocked(&mut self) -> bool {
        let idx = self.active;
        let Some(site) = self.tabs.get_mut(idx).and_then(|t| t.blocked.take()) else {
            return false;
        };
        let tab = &mut self.tabs[idx];
        tab.work.load_error = None;
        let under = tab
            .view
            .as_ref()
            .and_then(WebView::url)
            .filter(|u| u != "about:blank");
        match under {
            Some(url) => {
                tab.url = url;
                tab.title = site.title;
                self.set_tab_favicon_from_cache(idx);
                self.session_dirty = true;
                self.activate(idx);
            }
            None => self.navigate_active(String::new()),
        }
        true
    }

    /// The blocked page's text, for the active tab.
    pub(super) fn refresh_blocked(&self) {
        let site = self
            .tabs
            .get(self.active)
            .and_then(|t| t.blocked.as_ref())
            .filter(|_| self.page() == Page::Web);
        self.ui
            .set_blocked_host(site.map_or_else(SharedString::new, |s| s.host.as_str().into()));
        self.ui
            .set_blocked_reason(site.map_or_else(SharedString::new, |s| s.rule.reason().into()));
    }

    /// Site permission switches, then the hosts blocked on this page and the blocklist.
    pub(super) fn page_info_menu(&mut self, at: [f32; 4]) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let Some(button) = self.screen_rect(at) else {
            return;
        };
        let origin = origin_of(&tab.url);
        let kind = MenuKind::PageInfo(tab.id, origin.clone());
        if self.menu.press_closed_it(self.win, &kind, button) {
            return;
        }
        let page = tab.blocks.page();
        let mut entries = Vec::new();
        if let Some(origin) = origin {
            let permissions = self.permission_rows(&origin, tab.private);
            let notifications = self.decisions(tab.private).get(&origin);
            entries.extend(permission_entries(&permissions, notifications));
            // A private tab leaves no record of its visits: it follows a choice, but offers none.
            if !tab.private {
                entries.extend(look_entries(
                    self.cfg.reduced_motion_sites.contains(&origin),
                ));
            }
        }
        entries.extend(page_info_entries(&page, |host| {
            self.blocklist.is_allowed(host)
        }));
        let lines = Line::flat(entries);
        let anchor = Anchor::Below {
            button,
            right_aligned: false,
        };
        self.open_menu(kind, anchor, lines);
    }

    /// A line of the page info menu: a host's switch flips where it is, so the menu stays.
    pub(super) fn page_info_picked(&mut self, tab: TabId, origin: Option<&str>, id: i32) -> bool {
        if id <= RESET {
            let Some(active) = self.tabs.get(self.active).filter(|t| t.id == tab) else {
                return false;
            };
            let Some(origin) = origin.filter(|o| origin_of(&active.url).as_deref() == Some(*o))
            else {
                return false;
            };
            let private = active.private;
            if id == REDUCE_MOTION {
                let on = !self.cfg.reduced_motion_sites.remove(origin);
                if on {
                    self.cfg.reduced_motion_sites.insert(origin.to_owned());
                }
                self.save_config();
                self.apply_looks();
                self.menu.set_checked(id, on);
                return true;
            }
            let rows = self.permission_rows(origin, private);
            if id == RESET || id == NOTIFY {
                if let Some(old) = self.decisions(private).get(origin) {
                    let allowed = old == Decision::Block;
                    self.decide_site(
                        origin,
                        private,
                        (id == NOTIFY).then_some(if allowed {
                            Decision::Allow
                        } else {
                            Decision::Block
                        }),
                    );
                    self.menu.set_checked(id, allowed);
                }
            }
            if id == RESET {
                self.reset_permissions(rows, private);
                return false;
            }
            for row in rows {
                if id == FIRST_PERMISSION - row.kind {
                    let allow = !row.allowed;
                    self.edit_permission(row, private, if allow { 1 } else { 2 });
                    self.menu.set_checked(id, allow);
                    return true;
                }
            }
            return id == NOTIFY;
        }
        if id == PAGE_INFO_EDIT {
            self.menu.close();
            self.ui.set_menu_open(false);
            self.open_in_notepad(&self.paths.blocklist());
            return true;
        }
        // The page goes on loading under the menu, so its tally may have changed order.
        let Some(host) = self.menu.switch_label(id) else {
            return false;
        };
        if self.blocklist.is_allowed(&host) {
            match self.blocklist.disallow(&host) {
                Ok(()) => log!("tab {tab}: the user blocks {host} again"),
                Err(e) => {
                    log!("tab {tab}: {e}");
                    self.show_notice(notices::Topic::Blocklist, e, None);
                }
            }
        } else {
            self.allow_always(tab, &host, "user");
        }
        self.menu.set_checked(id, !self.blocklist.is_allowed(&host));
        true
    }

    /// An agent's unblock: the site of `url` opens once in this tab, or always everywhere.
    pub(super) fn agent_unblock(
        &mut self,
        idx: usize,
        unblock: &mcp::agent::Unblock,
        who: &mcp::agent::Identity,
    ) {
        let Some(host) = url_input::host_of(&unblock.url) else {
            return;
        };
        let blocked = self.blocklist.is_blocked_host(&host);
        if unblock.always && blocked {
            let tab = self.tabs[idx].id;
            self.allow_always(tab, adblock::site_domain(&host), &who.name);
            return;
        }
        let tab = &self.tabs[idx];
        if blocked {
            log!(
                "tab {}: {} opens {} once past the ad blocker",
                tab.id,
                who.name,
                tab.host_for_log(&host)
            );
        }
        tab.blocks.allow_once(&host);
    }
}

const RESET: i32 = -3;
const NOTIFY: i32 = -4;
const REDUCE_MOTION: i32 = -5;
const FIRST_PERMISSION: i32 = -6;

/// How the site is asked to look.
pub(super) fn look_entries(reduced_motion: bool) -> Vec<MenuEntry> {
    let mut line = menu::line(REDUCE_MOTION, "Reduce motion", "", "");
    line.toggle = true;
    line.checked = reduced_motion;
    vec![line, menu::gap()]
}

pub(super) fn permission_entries(
    rows: &[PermissionData],
    notifications: Option<Decision>,
) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    if rows.is_empty() && notifications.is_none() {
        return entries;
    }
    let mut heading = menu::line(-1, "Site permissions", "", "");
    heading.enabled = false;
    entries.push(heading);
    let mut switch = |id, label: &str, checked| {
        let mut line = menu::line(id, label, "", "");
        line.toggle = true;
        line.checked = checked;
        entries.push(line);
    };
    for row in rows {
        switch(FIRST_PERMISSION - row.kind, &row.label, row.allowed);
    }
    if let Some(answer) = notifications {
        switch(NOTIFY, "Notifications", answer == Decision::Allow);
    }
    entries.push(menu::line(RESET, "Reset site permissions", "", ""));
    entries.push(menu::gap());
    entries
}

/// Nonnegative IDs are ad blocker host indexes.
pub(super) const PAGE_INFO_EDIT: i32 = -2;

/// The page info menu: a heading, the hosts blocked on the page with a switch that is on while
/// each is blocked, how many more there are, and blocklist.txt.
pub(super) fn page_info_entries(
    page: &adblock::PageBlocks,
    allowed: impl Fn(&str) -> bool,
) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    let mut heading = menu::line(
        -1,
        if page.is_empty() {
            "Nothing blocked on this page"
        } else {
            "Blocked on this page"
        },
        "",
        "",
    );
    heading.enabled = false;
    entries.push(heading);
    for (i, (host, _)) in page.hosts.iter().enumerate().take(MENU_HOSTS) {
        let mut line = menu::line(i as i32, host, "", "");
        line.toggle = true;
        line.checked = !allowed(host);
        entries.push(line);
    }
    let more = page.hosts.len().saturating_sub(MENU_HOSTS);
    let text = match (more, page.other_hosts) {
        (0, 0) => None,
        (more, 0) => Some(format!("{more} more hosts")),
        (more, requests) => Some(format!("{more} more hosts and {requests} more requests")),
    };
    if let Some(text) = text {
        let mut line = menu::line(-1, &text, "", "");
        line.enabled = false;
        entries.push(line);
    }
    entries.push(menu::gap());
    entries.push(menu::line(PAGE_INFO_EDIT, "Edit blocklist", "", ""));
    entries
}
