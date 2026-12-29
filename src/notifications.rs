//! Site notifications: Gmail, Discord or a calendar telling the user something while its tab is open.
//!
//! Chromium's own notifications stay off (`--disable-notifications` in `config.rs`). They would
//! show through Chrome's Windows setup, which Tachyon cannot point at its tabs, and Chromium's
//! push messages go through Google's servers. Instead [`page_script`] gives every page the
//! Notification API and hands what the page asks for and shows to Tachyon: Tachyon asks the user once
//! per site, remembers the answer here, and shows a Windows notification ([`toast`]). A site that
//! tries to subscribe to push messages is refused with the reason, and the user sees it.
//!
//! Nothing here runs until a page uses the API, and toasts start with the first one shown.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

mod page;
pub mod toast;

pub use page::{origin_of, page_script, Decision};

/// The answers by origin (`https://mail.google.com`), kept in `notifications.json`, or only in
/// memory for private tabs.
#[derive(Debug, Default)]
pub struct Decisions {
    sites: BTreeMap<String, Decision>,
    path: Option<PathBuf>,
    dirty: bool,
}

impl Decisions {
    pub fn load(path: &Path) -> Self {
        let sites = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, Decision>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(origin, _)| origin_of(origin).as_deref() == Some(origin.as_str()))
            .collect();
        Self {
            sites,
            path: Some(path.to_path_buf()),
            dirty: false,
        }
    }

    /// For private tabs: forgotten when Tachyon closes.
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn get(&self, origin: &str) -> Option<Decision> {
        self.sites.get(origin).copied()
    }

    pub fn allows(&self, origin: &str) -> bool {
        self.get(origin) == Some(Decision::Allow)
    }

    pub fn any_allowed(&self) -> bool {
        self.sites.values().any(|d| *d == Decision::Allow)
    }

    /// Records `decision` for `origin`; `None` forgets it, so the site asks again. True when this
    /// changed anything.
    pub fn set(&mut self, origin: &str, decision: Option<Decision>) -> bool {
        let changed = match decision {
            Some(d) => self.sites.insert(origin.to_string(), d) != Some(d),
            None => self.sites.remove(origin).is_some(),
        };
        self.dirty |= changed;
        changed
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Decision)> {
        self.sites.iter().map(|(origin, d)| (origin.as_str(), *d))
    }

    pub fn save_if_dirty(&mut self) -> std::io::Result<()> {
        crate::storage::save_sites(self.path.as_deref(), &self.sites, &mut self.dirty)
    }

    /// Every answer so far, as page processes take them ([`page_script`] reads it): one
    /// `origin=a` (allow) or `origin=b` (block) per site, separated by commas, which no origin
    /// contains.
    pub fn answers(&self) -> String {
        let mut out = String::new();
        for (origin, decision) in &self.sites {
            if !out.is_empty() {
                out.push(',');
            }
            out.push_str(origin);
            out.push_str(match decision {
                Decision::Allow => "=a",
                Decision::Block => "=b",
            });
        }
        out
    }
}

/// How long [`Decisions::answers`] may be to go on a page process's command line, which
/// Windows caps at 32,767 characters with Chromium's own switches: past this a new page sees
/// its site as not yet answered, until it asks and Tachyon answers from what the user chose.
pub const LAUNCH_ANSWERS_LIMIT: usize = 16 * 1024;

/// How the user sees a site: its host, with the port when it has one.
pub fn site_label(origin: &str) -> &str {
    crate::url_input::strip_http_scheme(origin)
}

/// A notification a page asked to show.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Shown {
    /// The page's own number for it.
    pub id: u64,
    pub title: String,
    pub body: String,
    /// A newer notification with the same tag replaces the older one.
    pub tag: String,
    pub silent: bool,
    /// Stays on screen until the user acts on it (`requireInteraction`).
    pub sticky: bool,
}

/// What the page script sent.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// `Notification.requestPermission()`: the page waits for the user's answer.
    Ask,
    Show(Shown),
    /// The page closed its notification.
    Close(u64),
    /// The page tried to subscribe to push messages.
    Push,
}

/// Reads a message from the page script: the origin the page says it is on, and what it wants.
/// The caller checks that origin against the tab's.
pub fn parse_call(payload: &str) -> Option<(String, Call)> {
    #[derive(Deserialize)]
    struct Message {
        t: String,
        origin: String,
        #[serde(flatten)]
        rest: Value,
    }
    let message: Message = serde_json::from_str(payload).ok()?;
    let call = match message.t.as_str() {
        "ask" => Call::Ask,
        "show" => {
            let mut shown: Shown = serde_json::from_value(message.rest).ok()?;
            shown.title = clip(&shown.title, 200);
            shown.body = clip(&shown.body, 1000);
            shown.tag = clip(&shown.tag, 200);
            Call::Show(shown)
        }
        "close" => Call::Close(message.rest["id"].as_u64()?),
        "push" => Call::Push,
        _ => return None,
    };
    Some((message.origin, call))
}

fn clip(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The page script call that tells a page about its notification `id`: "show", "error",
/// "click" or "close".
pub fn event_script(kind: &str, id: u64) -> String {
    format!("window.__tachyonNotifyEvent?.({},{id})", json!(kind))
}

/// The page script call that gives a page its permission: "granted", "denied" or "default".
pub fn state_script(decision: Option<Decision>) -> String {
    let state = decision.map_or("default", Decision::page_state);
    format!("window.__tachyonNotifyEvent?.('state',{})", json!(state))
}

/// How a notification an agent's tab showed appears in the agent's tool results.
pub fn agent_record(origin: &str, shown: &Shown, unix_ms: u64) -> Value {
    json!({
        "site": site_label(origin), "title": shown.title, "body": shown.body,
        "unix_ms": unix_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_what_pages_see_and_only_for_the_web() {
        assert_eq!(
            origin_of("https://mail.google.com/mail/u/0/#inbox").as_deref(),
            Some("https://mail.google.com")
        );
        assert_eq!(
            origin_of("http://127.0.0.1:8080/chat?x=1").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        for url in [
            "file:///C:/a.html",
            "about:blank",
            "tachyon://settings",
            "data:,x",
            "",
        ] {
            assert_eq!(origin_of(url), None, "{url}");
        }
    }

    #[test]
    fn answers_are_remembered_per_site_and_forgotten_on_remove() {
        let dir = crate::storage::TestDir::new();
        let path = dir.join("notifications.json");
        let mut decisions = Decisions::load(&path);
        assert!(!decisions.any_allowed());
        assert!(decisions.set("https://mail.google.com", Some(Decision::Allow)));
        assert!(!decisions.set("https://mail.google.com", Some(Decision::Allow)));
        decisions.set("https://ads.example", Some(Decision::Block));
        decisions.save_if_dirty().unwrap();

        let mut loaded = Decisions::load(&path);
        assert!(loaded.allows("https://mail.google.com"));
        assert_eq!(loaded.get("https://ads.example"), Some(Decision::Block));
        assert!(!loaded.allows("https://ads.example") && loaded.any_allowed());
        assert!(loaded.set("https://mail.google.com", None));
        assert!(!loaded.any_allowed());
        loaded.save_if_dirty().unwrap();
        assert_eq!(
            Decisions::load(&path).iter().collect::<Vec<_>>(),
            [("https://ads.example", Decision::Block)]
        );

        // A hand-edited file keeps only origins a page could have.
        std::fs::write(
            &path,
            r#"{"https://ok.example":"allow","mail.google.com":"allow","https://x.example/path":"block"}"#,
        )
        .unwrap();
        assert_eq!(
            Decisions::load(&path).iter().collect::<Vec<_>>(),
            [("https://ok.example", Decision::Allow)]
        );

        // Private answers never reach a file.
        let before = std::fs::read(&path).unwrap();
        let mut private = Decisions::in_memory();
        assert!(private.path.is_none());
        private.set("https://mail.google.com", Some(Decision::Allow));
        private.save_if_dirty().unwrap();
        assert!(private.allows("https://mail.google.com"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn the_page_script_carries_each_sites_answer() {
        let mut decisions = Decisions::in_memory();
        let empty = page_script(&decisions.answers());
        assert!(empty.contains("const decided = {};"), "{}", &empty[..200]);
        decisions.set("https://mail.google.com", Some(Decision::Allow));
        decisions.set("https://x.example", Some(Decision::Block));
        decisions.set("http://[::1]:8080", Some(Decision::Allow));
        let answers = decisions.answers();
        assert_eq!(
            answers,
            "http://[::1]:8080=a,https://mail.google.com=a,https://x.example=b"
        );
        let script = page_script(&answers);
        assert!(script.contains(
            r#"const decided = {"http://[::1]:8080":"granted","https://mail.google.com":"granted","https://x.example":"denied"};"#
        ));
        assert!(!script.contains("__DECISIONS__"));
        // What is not an answer never reaches a page, and what is goes in as JSON.
        let odd = page_script(
            r#"https://a.example=a,javascript:alert(1)=a,https://b.example/x=a,=b,https://c.example=x,https://d.example"=b"#,
        );
        assert!(
            odd.contains(
                r#"const decided = {"https://a.example":"granted","https://d.example\"":"denied"};"#
            ),
            "{}",
            &odd[..200]
        );
        // Small: it runs in every page.
        assert!(script.len() < 9 * 1024, "{} bytes", script.len());
    }

    #[test]
    fn page_calls_are_read_and_clipped() {
        let (origin, call) =
            parse_call(r#"{"t":"ask","origin":"https://mail.google.com"}"#).unwrap();
        assert_eq!(
            (origin.as_str(), call),
            ("https://mail.google.com", Call::Ask)
        );
        let long = "x".repeat(5000);
        let payload = json!({"t":"show","origin":"https://a.example","id":3,"title":"New mail",
            "body":long,"tag":"inbox","silent":true,"sticky":false})
        .to_string();
        let Some((_, Call::Show(shown))) = parse_call(&payload) else {
            panic!("a show call");
        };
        assert_eq!((shown.id, shown.title.as_str()), (3, "New mail"));
        assert_eq!(shown.body.chars().count(), 1001);
        assert!(shown.body.ends_with('…') && shown.silent && !shown.sticky);
        assert_eq!(
            parse_call(r#"{"t":"close","origin":"https://a.example","id":3}"#).map(|c| c.1),
            Some(Call::Close(3))
        );
        assert_eq!(
            parse_call(r#"{"t":"push","origin":"https://a.example"}"#).map(|c| c.1),
            Some(Call::Push)
        );
        for bad in [
            "",
            "{}",
            r#"{"t":"close","origin":"x"}"#,
            r#"{"t":"other","origin":"x"}"#,
        ] {
            assert_eq!(parse_call(bad), None, "{bad}");
        }
    }
}
