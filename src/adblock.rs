//! Domain based request blocking.
//!
//! Deliberately simple: a set of domains, matched against the request host and its parent
//! domains. The CEF request handler shares this list across tabs. `@@domain` lines in
//! `blocklist.txt` let a domain through, and each tab keeps the sites opened there once and what
//! was blocked on its page ([`TabBlocks`]). Only a host the list covers costs more than the lookup.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, RwLock};

use crate::logging::log;

/// What a site on the built-in list does, which is why it is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ads,
    Tracking,
    ErrorReports,
    CookieBanners,
}

/// Ad networks, trackers, error reporting and cookie banner services that none of the sites we
/// care about need to work.
const BUILTIN: &[(&str, Kind)] = &[
    ("doubleclick.net", Kind::Ads),
    ("googlesyndication.com", Kind::Ads),
    ("googleadservices.com", Kind::Ads),
    ("adservice.google.com", Kind::Ads),
    ("amazon-adsystem.com", Kind::Ads),
    ("adnxs.com", Kind::Ads),
    ("adsrvr.org", Kind::Ads),
    ("criteo.com", Kind::Ads),
    ("criteo.net", Kind::Ads),
    ("taboola.com", Kind::Ads),
    ("outbrain.com", Kind::Ads),
    ("moatads.com", Kind::Ads),
    ("rubiconproject.com", Kind::Ads),
    ("pubmatic.com", Kind::Ads),
    ("openx.net", Kind::Ads),
    ("casalemedia.com", Kind::Ads),
    ("smartadserver.com", Kind::Ads),
    ("advertising.com", Kind::Ads),
    ("adform.net", Kind::Ads),
    ("bidswitch.net", Kind::Ads),
    ("yieldmo.com", Kind::Ads),
    ("33across.com", Kind::Ads),
    ("ads-twitter.com", Kind::Ads),
    ("ads.linkedin.com", Kind::Ads),
    ("bat.bing.com", Kind::Ads),
    ("googletagservices.com", Kind::Ads),
    ("pagead2.googlesyndication.com", Kind::Ads),
    ("adsafeprotected.com", Kind::Ads),
    ("doubleverify.com", Kind::Ads),
    ("popads.net", Kind::Ads),
    ("propellerads.com", Kind::Ads),
    ("revcontent.com", Kind::Ads),
    ("mgid.com", Kind::Ads),
    ("google-analytics.com", Kind::Tracking),
    ("scorecardresearch.com", Kind::Tracking),
    ("quantserve.com", Kind::Tracking),
    ("hotjar.com", Kind::Tracking),
    ("mouseflow.com", Kind::Tracking),
    ("googletagmanager.com", Kind::Tracking),
    ("analytics.tiktok.com", Kind::Tracking),
    ("pixel.facebook.com", Kind::Tracking),
    ("connect.facebook.net", Kind::Tracking),
    ("segment.io", Kind::Tracking),
    ("mixpanel.com", Kind::Tracking),
    ("amplitude.com", Kind::Tracking),
    ("fullstory.com", Kind::Tracking),
    ("clarity.ms", Kind::Tracking),
    ("omtrdc.net", Kind::Tracking),
    ("demdex.net", Kind::Tracking),
    ("krxd.net", Kind::Tracking),
    ("bluekai.com", Kind::Tracking),
    ("exelator.com", Kind::Tracking),
    ("sentry.io", Kind::ErrorReports),
    ("cookielaw.org", Kind::CookieBanners),
    ("onetrust.com", Kind::CookieBanners),
    ("trustarc.com", Kind::CookieBanners),
];

/// Different hosts a page's tally names; blocks of any more are counted together, and say so.
pub const PAGE_HOSTS: usize = 200;

/// What a new `blocklist.txt` says, so it can be edited without looking anything up.
const HEADER: &str = "# One domain per line to block, for example:\n\
# ads.example.com\n\
# Hosts-file format also works: 0.0.0.0 ads.example.com\n\
# @@ lets a domain through even when Tachyon's own list blocks it, for example:\n\
# @@sentry.io\n";

/// Whose list a blocked domain is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Builtin(Kind),
    User,
}

/// Why a host is blocked: the listed domain that covers it, and whose list has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub domain: String,
    pub source: Source,
}

impl Rule {
    /// The reason in one line, as the blocked page and agents read it.
    pub fn reason(&self) -> String {
        let what = match self.source {
            Source::Builtin(Kind::Ads) => "Tachyon's built-in list of ad networks",
            Source::Builtin(Kind::Tracking) => "Tachyon's built-in list of trackers",
            Source::Builtin(Kind::ErrorReports) => {
                "Tachyon's built-in list of error reporting services"
            }
            Source::Builtin(Kind::CookieBanners) => {
                "Tachyon's built-in list of cookie banner services"
            }
            Source::User => "your blocklist.txt",
        };
        format!("{} is on {what}.", self.domain)
    }

    /// The list's name, for agents and the log.
    pub fn list(&self) -> &'static str {
        match self.source {
            Source::Builtin(_) => "built-in",
            Source::User => "blocklist.txt",
        }
    }
}

/// The domain to always allow for a site the user opened: without `www.`, which `@@` covers.
pub fn site_domain(host: &str) -> &str {
    host.strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(host)
}

/// `host` and each parent domain that still has a dot in it.
fn suffixes(host: &str) -> impl Iterator<Item = &str> {
    let mut next = Some(host.trim_end_matches('.'));
    std::iter::from_fn(move || {
        let h = next?;
        next = match h.split_once('.') {
            Some((_, parent)) if parent.contains('.') => Some(parent),
            _ => None,
        };
        Some(h)
    })
}

fn covered(set: &HashSet<String>, host: &str) -> bool {
    !set.is_empty() && suffixes(host).any(|h| set.contains(h))
}

/// A domain as a list line names it, or None for one that cannot be blocked or allowed.
fn domain_of(line: &str) -> Option<String> {
    let domain = line
        .trim_start_matches("||")
        .trim_end_matches('^')
        .trim_start_matches("*.")
        .trim_matches('.')
        .to_ascii_lowercase();
    (!domain.is_empty()
        && domain != "localhost"
        && domain.contains('.')
        && !domain.contains(char::is_whitespace))
    .then_some(domain)
}

#[derive(Debug, Default)]
pub struct Blocklist {
    domains: HashMap<String, Source>,
    /// `@@` lines and Always allow. Changes while Tachyon runs; only a listed host reads it.
    allowed: RwLock<HashSet<String>>,
    /// Where Always allow writes its `@@` lines.
    path: Option<PathBuf>,
}

impl Blocklist {
    pub fn builtin() -> Self {
        let mut list = Self::default();
        list.domains.extend(
            BUILTIN
                .iter()
                .map(|(d, kind)| (d.to_string(), Source::Builtin(*kind))),
        );
        list
    }

    /// Built-in list plus the user's `blocklist.txt`.
    /// Accepts plain domains or hosts-file lines (`0.0.0.0 ads.example.com`); `#` starts a comment
    /// and `@@domain` lets a domain through.
    pub fn load(path: &Path) -> Self {
        let mut list = Self::builtin();
        list.path = Some(path.to_path_buf());
        match std::fs::read_to_string(path) {
            Ok(text) => list.add_lines(&text),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if let Err(e) = std::fs::write(path, HEADER) {
                    log!("could not create {}: {e}", path.display());
                }
            }
            // The user's rules may still be in there, so the file stays as it is.
            Err(e) => log!(
                "could not read {}, so its rules are off: {e}",
                path.display()
            ),
        }
        list
    }

    fn add_lines(&mut self, text: &str) {
        let allowed = self
            .allowed
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some(rest) = line.strip_prefix("@@") {
                allowed.extend(domain_of(rest.trim()));
                continue;
            }
            if let Some(domain) = domain_of(line.split_whitespace().last().unwrap_or("")) {
                // A domain on both lists is the built-in one's: taking it off blocklist.txt
                // would not let it through.
                self.domains.entry(domain).or_insert(Source::User);
            }
        }
    }

    /// The listed domain that covers `host` (lowercase), allowed or not.
    fn hit(&self, host: &str) -> Option<(&str, Source)> {
        suffixes(host).find_map(|h| self.domains.get_key_value(h).map(|(d, s)| (d.as_str(), *s)))
    }

    pub fn is_allowed(&self, host: &str) -> bool {
        covered(
            &self.allowed.read().unwrap_or_else(PoisonError::into_inner),
            host,
        )
    }

    /// Why `host` (lowercase) is blocked, or None when it is not.
    pub fn rule(&self, host: &str) -> Option<Rule> {
        let (domain, source) = self.hit(host)?;
        (!self.is_allowed(host)).then(|| Rule {
            domain: domain.to_string(),
            source,
        })
    }

    /// Whether requests to `host` (lowercase) are blocked: listed and not let through.
    pub fn is_blocked_host(&self, host: &str) -> bool {
        self.hit(host).is_some() && !self.is_allowed(host)
    }

    /// The host of `url`, lowercase, when requests to it are blocked.
    pub fn blocked_host<'a>(&self, url: &'a str) -> Option<Cow<'a, str>> {
        let host = crate::url_input::host_slice(url)?;
        let host = if host.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(host.to_ascii_lowercase())
        } else {
            Cow::Borrowed(host)
        };
        self.is_blocked_host(&host).then_some(host)
    }

    #[cfg(test)]
    pub fn is_blocked_url(&self, url: &str) -> bool {
        self.blocked_host(url).is_some()
    }

    /// Lets `domain` and its subdomains through from now on, and keeps it as an `@@` line in
    /// `blocklist.txt`. False when it was already allowed. An error says it could not be kept:
    /// it is let through until Tachyon closes.
    pub fn allow_always(&self, domain: &str) -> Result<bool, String> {
        let Some(domain) = domain_of(domain) else {
            return Err(format!("{domain} is not a domain"));
        };
        let added = self
            .allowed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(domain.clone());
        if !added {
            return Ok(false);
        }
        let Some(path) = &self.path else {
            return Ok(true);
        };
        let line = format!("@@{domain}");
        let failed = |e| format!("Could not save {line} to {}: {e}", path.display());
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(failed(e)),
        };
        if text.lines().any(|l| l.trim().eq_ignore_ascii_case(&line)) {
            return Ok(true);
        }
        let start = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(format!("{start}{line}\n").as_bytes()))
            .map_err(failed)?;
        Ok(true)
    }

    /// Blocks `domain` again: takes back Always allow and its `@@` line. Other `@@` lines that
    /// cover it stay; see [`Blocklist::is_allowed`] for the outcome.
    pub fn disallow(&self, domain: &str) -> Result<(), String> {
        let Some(domain) = domain_of(domain) else {
            return Err(format!("{domain} is not a domain"));
        };
        self.allowed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&domain);
        let Some(path) = &self.path else {
            return Ok(());
        };
        let line = format!("@@{domain}");
        let failed = |e| format!("Could not remove {line} from {}: {e}", path.display());
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(failed(e)),
        };
        if !text.lines().any(|l| l.trim().eq_ignore_ascii_case(&line)) {
            return Ok(());
        }
        let kept: String = text
            .lines()
            .filter(|l| !l.trim().eq_ignore_ascii_case(&line))
            .flat_map(|l| [l, "\n"])
            .collect();
        std::fs::write(path, kept).map_err(failed)
    }
}

/// What the blocker stopped on one page: the hosts it named, most blocked first, and the blocks
/// of hosts past [`PAGE_HOSTS`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageBlocks {
    pub hosts: Vec<(String, u32)>,
    pub other_hosts: u32,
}

impl PageBlocks {
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty() && self.other_hosts == 0
    }

    /// As agents read it: host to count, and the hosts past the tally if there were any.
    pub fn to_json(&self) -> serde_json::Value {
        let hosts: serde_json::Map<_, _> = self
            .hosts
            .iter()
            .map(|(h, n)| (h.clone(), serde_json::json!(n)))
            .collect();
        let mut value = serde_json::json!({ "hosts": hosts });
        if self.other_hosts > 0 {
            value["more_hosts_requests"] = serde_json::json!(self.other_hosts);
            value["more_hosts_note"] = serde_json::json!(format!(
                "Requests to hosts past the first {PAGE_HOSTS} are counted together"
            ));
        }
        value
    }
}

/// One tab's side of the blocker: the sites opened there once, and what was blocked on its page.
/// CEF's IO thread writes it only when it blocks a request; the UI thread reads it.
#[derive(Debug, Default)]
pub struct TabBlocks(Mutex<TabState>);

#[derive(Debug, Default)]
struct TabState {
    once: HashSet<String>,
    hosts: HashMap<String, u32>,
    other_hosts: u32,
}

impl TabBlocks {
    fn state(&self) -> std::sync::MutexGuard<'_, TabState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `host` was opened once in this tab, which lets it and its subdomains through.
    pub fn allows(&self, host: &str) -> bool {
        covered(&self.state().once, host)
    }

    pub fn allow_once(&self, host: &str) {
        self.state().once.insert(host.to_ascii_lowercase());
    }

    /// A page starts loading in the tab: its blocks start from nothing, and a site opened once
    /// stays open only while the tab stays on it (`host` None: no site, such as about:blank).
    pub fn page_started(&self, host: Option<&str>) {
        let mut state = self.state();
        state.hosts.clear();
        state.other_hosts = 0;
        if let Some(host) = host {
            if !covered(&state.once, host) {
                state.once.clear();
            }
        }
    }

    /// A request from this tab's page to `host` (lowercase) was blocked.
    pub fn record(&self, host: &str) {
        let mut state = self.state();
        if let Some(count) = state.hosts.get_mut(host) {
            *count = count.saturating_add(1);
        } else if state.hosts.len() < PAGE_HOSTS {
            state.hosts.insert(host.to_string(), 1);
        } else {
            state.other_hosts = state.other_hosts.saturating_add(1);
        }
    }

    pub fn page(&self) -> PageBlocks {
        let state = self.state();
        let mut hosts: Vec<_> = state.hosts.iter().map(|(h, n)| (h.clone(), *n)).collect();
        hosts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        PageBlocks {
            hosts,
            other_hosts: state.other_hosts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_domain_and_subdomains() {
        let list = Blocklist::builtin();
        assert!(list.is_blocked_host("doubleclick.net"));
        assert!(list.is_blocked_host("stats.g.doubleclick.net"));
        assert!(!list.is_blocked_host("notdoubleclick.net"));
        assert!(!list.is_blocked_host("github.com"));
        assert!(!list.is_blocked_host("www.linkedin.com"));
        assert!(list.is_blocked_host("px.ads.linkedin.com"));
    }

    #[test]
    fn url_matching() {
        let list = Blocklist::builtin();
        assert!(list.is_blocked_url("https://www.google-analytics.com/collect?v=1"));
        assert!(!list.is_blocked_url("https://www.google.com/search?q=doubleclick.net"));
    }

    #[test]
    fn parses_user_lines() {
        let mut list = Blocklist::default();
        list.add_lines("# comment\n0.0.0.0 Tracker.Example.com\n*.ads.test.org  # trailing\n\nlocalhost\nnodot\n");
        assert!(list.is_blocked_host("tracker.example.com"));
        assert!(list.is_blocked_host("x.ads.test.org"));
        assert_eq!(list.domains.len(), 2);
    }

    #[test]
    fn rules_name_their_list_and_allow_lines_win() {
        let mut list = Blocklist::builtin();
        list.add_lines("tracker.example.com\nsentry.io\n@@cdn.example.org\n@@||clarity.ms^\n");
        let builtin = list.rule("o12.ingest.sentry.io").unwrap();
        assert_eq!(builtin.domain, "sentry.io");
        assert_eq!(builtin.source, Source::Builtin(Kind::ErrorReports));
        let user = list.rule("tracker.example.com").unwrap();
        assert_eq!(user.source, Source::User);
        assert!(list.rule("www.clarity.ms").is_none());
        assert!(!list.is_blocked_host("clarity.ms"));
        // An allow line alone blocks nothing.
        assert!(!list.is_blocked_host("cdn.example.org"));
        assert_eq!(
            list.blocked_host("https://Stats.G.DoubleClick.net/x")
                .as_deref(),
            Some("stats.g.doubleclick.net")
        );
    }

    #[test]
    fn always_allow_is_kept_in_the_file_and_taken_back() {
        let dir = std::env::temp_dir().join(format!("tachyon-blocklist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blocklist.txt");
        let _ = std::fs::remove_file(&path);
        let list = Blocklist::load(&path);
        let header = std::fs::read_to_string(&path).unwrap();
        assert!(list.is_blocked_host("sentry.io"));
        assert_eq!(list.allow_always("sentry.io"), Ok(true));
        assert_eq!(list.allow_always("sentry.io"), Ok(false));
        assert!(!list.is_blocked_host("docs.sentry.io"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("@@sentry.io\n"));
        assert!(!Blocklist::load(&path).is_blocked_host("sentry.io"));
        list.disallow("sentry.io").unwrap();
        assert!(list.is_blocked_host("sentry.io"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\n@@sentry.io"));
        assert_eq!(text, header);
        assert!(list.allow_always("not a domain").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_file_is_left_alone() {
        let dir =
            std::env::temp_dir().join(format!("tachyon-blocklist-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blocklist.txt");
        let bytes = b"ads.example.com\n# caf\xe9";
        std::fs::write(&path, bytes).unwrap();
        let list = Blocklist::load(&path);
        assert!(list.is_blocked_host("sentry.io"));
        assert!(list.allow_always("sentry.io").is_err());
        assert!(list.disallow("sentry.io").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn site_domain_drops_only_www() {
        assert_eq!(site_domain("www.sentry.io"), "sentry.io");
        assert_eq!(site_domain("docs.sentry.io"), "docs.sentry.io");
        assert_eq!(site_domain("www.com"), "www.com");
    }

    #[test]
    fn a_tab_keeps_its_page_tally_and_its_sites_opened_once() {
        let tab = TabBlocks::default();
        tab.allow_once("Sentry.io");
        assert!(tab.allows("docs.sentry.io"));
        for _ in 0..3 {
            tab.record("doubleclick.net");
        }
        tab.record("clarity.ms");
        let page = tab.page();
        assert_eq!(
            page.hosts,
            vec![("doubleclick.net".into(), 3), ("clarity.ms".into(), 1)]
        );
        assert_eq!(page.to_json()["hosts"]["doubleclick.net"], 3);
        assert!(page.to_json().get("more_hosts_requests").is_none());
        // Staying on the site keeps it open; the tally is the new page's.
        tab.page_started(Some("www.sentry.io"));
        assert!(tab.page().is_empty());
        assert!(tab.allows("sentry.io"));
        tab.page_started(None);
        assert!(tab.allows("sentry.io"));
        tab.page_started(Some("github.com"));
        assert!(!tab.allows("sentry.io"));
        for i in 0..PAGE_HOSTS + 5 {
            tab.record(&format!("h{i}.example.com"));
        }
        let page = tab.page();
        assert_eq!(page.hosts.len(), PAGE_HOSTS);
        assert_eq!(page.other_hosts, 5);
        assert_eq!(page.to_json()["more_hosts_requests"], 5);
    }
}
