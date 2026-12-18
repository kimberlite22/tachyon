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
            Topic::Roblox => "roblox",
            Topic::Update => "update",
            Topic::UpdateFailed => "update_failed",
            Topic::LastRun => "last_run",
            Topic::Plugin(_) => "plugin",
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

    /// What Tim sees, for agents.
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
}
