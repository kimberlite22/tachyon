//! The notices under the toolbar. Each says one thing and has its own close button. A new notice
//! goes under the ones already up instead of hiding them; only a newer notice about the same
//! thing takes its older one's place, because the older one no longer holds.

use serde_json::{json, Value};

/// What a notice is about. One notice per topic is up at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Topic {
    /// config.toml could not be read.
    Config,
    /// The Chromium engine did not start.
    Engine,
    /// A bookmarks, history, session or zoom file could not be read and was set aside.
    Unreadable,
    /// Bookmarks, history, open tabs, zoom levels or settings could not be saved.
    Unsaved,
    /// Agents cannot connect to Tachyon or find it.
    Agents,
    /// Extensions did not load.
    Extensions,
    /// theme.toml could not be used.
    Theme,
    /// Queued passwords did not import.
    Passwords,
    /// Registering Tachyon as the default browser failed.
    DefaultBrowser,
    /// An agent's request could not be shown to the user.
    Approval,
    /// DevTools could not dock into the window.
    DevTools,
    /// A Desk may still hold input after the user left it.
    Desk,
    /// A page stopped working and was reloaded.
    PageCrash,
    /// A Roblox account action.
    Roblox,
    /// A downloaded update waits for a restart.
    Update,
    /// A downloaded update did not install.
    UpdateFailed,
    /// The last run crashed, hung or restarted after a display error.
    LastRun,
    /// A plugin, by a hash of its ID: each plugin's trouble has a notice of its own.
    Plugin(u64),
    /// Downloads that did not finish.
    Download,
    /// A tab's page could not be made.
    Page,
    /// A saved password could not be decrypted.
    Password,
    /// Copying to the clipboard failed.
    Clipboard,
    /// A site's notification could not be shown.
    Notifications,
    /// A site tried to turn on push messages, which Tachyon turns off.
    Push,
    /// The user answered for more sites than new pages can be told up front.
    NotifyAnswers,
    /// An allow line could not be written to or removed from blocklist.txt.
    Blocklist,
}

impl Topic {
    pub fn plugin(id: &str) -> Topic {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        Topic::Plugin(hasher.finish())
    }

    fn name(self) -> &'static str {
        match self {
            Topic::Config => "config",
            Topic::Engine => "engine",
            Topic::Unreadable => "unreadable",
            Topic::Unsaved => "unsaved",
            Topic::Agents => "agents",
            Topic::Extensions => "extensions",
            Topic::Theme => "theme",
            Topic::Passwords => "passwords",
            Topic::DefaultBrowser => "default_browser",
            Topic::Approval => "approval",
            Topic::DevTools => "devtools",
            Topic::Desk => "desk",
            Topic::PageCrash => "page_crash",
            Topic::Roblox => "roblox",
            Topic::Update => "update",
            Topic::UpdateFailed => "update_failed",
            Topic::LastRun => "last_run",
            Topic::Plugin(_) => "plugin",
            Topic::Download => "download",
            Topic::Page => "page",
            Topic::Password => "password",
            Topic::Clipboard => "clipboard",
            Topic::Notifications => "notifications",
            Topic::Push => "push",
            Topic::NotifyAnswers => "notification_answers",
            Topic::Blocklist => "blocklist",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Notice {
    pub id: i32,
    pub topic: Topic,
    pub text: String,
    /// What Copy details copies, for notices that have it.
    pub details: Option<String>,
}

/// `text` as its notice row shows it: a Windows path stays whole, since a line break after its
/// drive's colon reads as two words. Agents get `text` as it is.
pub(super) fn on_screen(text: &str) -> String {
    // A word joiner, which draws nothing, holds the colon and the backslash together.
    text.replace(":\\", ":\u{2060}\\")
}

#[derive(Debug, Default)]
pub(super) struct Notices {
    list: Vec<Notice>,
    last_id: i32,
}

impl Notices {
    /// Shows `text` about `topic`, in place of an older notice about the same topic, otherwise
    /// under the others. Returns its ID.
    pub fn show(&mut self, topic: Topic, text: String, details: Option<String>) -> i32 {
        self.last_id += 1;
        let notice = Notice {
            id: self.last_id,
            topic,
            text,
            details,
        };
        match self.list.iter_mut().find(|n| n.topic == topic) {
            Some(old) => *old = notice,
            None => self.list.push(notice),
        }
        self.last_id
    }

    /// Adds `text` to the notice about `topic` when one is up, since that one still holds;
    /// otherwise shows it like `show`.
    pub fn add(&mut self, topic: Topic, text: String, details: Option<String>) -> i32 {
        let Some(old) = self.list.iter_mut().find(|n| n.topic == topic) else {
            return self.show(topic, text, details);
        };
        if !old.text.contains(&text) {
            old.text = format!("{} {text}", old.text);
        }
        old.details = match (old.details.take(), details) {
            (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
            (a, b) => a.or(b),
        };
        old.id
    }

    /// Takes the notice about `topic` down, when it no longer holds.
    pub fn close_topic(&mut self, topic: Topic) -> bool {
        let before = self.list.len();
        self.list.retain(|n| n.topic != topic);
        self.list.len() != before
    }

    /// Takes the notice with `id` down, and hands it back.
    pub fn close(&mut self, id: i32) -> Option<Notice> {
        let i = self.list.iter().position(|n| n.id == id)?;
        Some(self.list.remove(i))
    }

    pub fn get(&self, id: i32) -> Option<&Notice> {
        self.list.iter().find(|n| n.id == id)
    }

    pub fn has(&self, topic: Topic) -> bool {
        self.list.iter().any(|n| n.topic == topic)
    }

    /// From the oldest, at the top, to the newest.
    pub fn iter(&self) -> impl Iterator<Item = &Notice> {
        self.list.iter()
    }

    /// What the user sees, for agents.
    pub fn status(&self) -> Value {
        self.list
            .iter()
            .map(|n| json!({"topic": n.topic.name(), "text": n.text}))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_stack_and_a_newer_one_about_the_same_thing_takes_its_place() {
        let mut notices = Notices::default();
        let crash = notices.show(
            Topic::LastRun,
            "Tachyon crashed at 01:48.".into(),
            Some("details".into()),
        );
        let update = notices.show(Topic::Update, "Downloaded Tachyon 2.".into(), None);
        notices.show(Topic::Roblox, "Could not open Roblox profile.".into(), None);
        let texts = |n: &Notices| n.iter().map(|n| n.text.clone()).collect::<Vec<_>>();
        assert_eq!(
            texts(&notices),
            [
                "Tachyon crashed at 01:48.",
                "Downloaded Tachyon 2.",
                "Could not open Roblox profile."
            ]
        );

        // A newer download replaces the older offer in its place, under a new ID.
        let newer = notices.show(Topic::Update, "Downloaded Tachyon 3.".into(), None);
        assert_ne!(newer, update);
        assert_eq!(notices.get(update), None);
        assert_eq!(texts(&notices)[1], "Downloaded Tachyon 3.");

        // Closing one leaves the others up.
        let closed = notices.close(crash).expect("the crash notice was up");
        assert_eq!(closed.details.as_deref(), Some("details"));
        assert_eq!(notices.close(crash), None, "it closes once");
        assert!(notices.has(Topic::Update) && !notices.has(Topic::LastRun));
        assert_eq!(
            notices.status(),
            json!([
                {"topic": "update", "text": "Downloaded Tachyon 3."},
                {"topic": "roblox", "text": "Could not open Roblox profile."}
            ])
        );
    }

    #[test]
    fn a_path_stays_whole_on_screen_only() {
        let text = r"The damaged files are kept in C:\Users\Me\Tachyon as a.broken. Note: none.";
        assert_eq!(
            on_screen(text),
            "The damaged files are kept in C:\u{2060}\\Users\\Me\\Tachyon as a.broken. Note: none."
        );
        let mut notices = Notices::default();
        notices.show(Topic::LastRun, text.into(), None);
        assert_eq!(notices.status()[0]["text"], text);
    }

    #[test]
    fn a_problem_that_still_holds_adds_to_its_notice() {
        let mut notices = Notices::default();
        let first = notices.show(Topic::Agents, "A.".into(), Some("a".into()));
        assert_eq!(
            notices.add(Topic::Agents, "B.".into(), Some("b".into())),
            first
        );
        assert_eq!(notices.add(Topic::Agents, "B.".into(), None), first);
        let n = notices.get(first).unwrap();
        assert_eq!(
            (n.text.as_str(), n.details.as_deref()),
            ("A. B.", Some("a\nb"))
        );
        notices.add(Topic::Theme, "C.".into(), None);
        assert!(notices.close_topic(Topic::Agents));
        assert!(!notices.close_topic(Topic::Agents));
        assert_eq!(notices.iter().count(), 1);
    }
}
