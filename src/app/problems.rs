//! Errors that the user or an agent can act on, which used to reach only tachyon.log. Each kind has
//! one notice (see `notices`) that says what happened and what to do; Copy details holds the
//! technical text, and the log keeps it too.

use super::notices::Topic;
use super::{App, Tab};
use crate::logging::log;
use crate::storage::Unreadable;
use std::collections::BTreeMap;
use std::path::Path;

/// A problem found off the UI thread or before the window existed, shown once it can be.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Problem {
    pub(super) topic: Topic,
    pub(super) text: String,
    pub(super) details: String,
}

impl Problem {
    pub(super) fn new(topic: Topic, text: impl Into<String>, details: impl Into<String>) -> Self {
        Self {
            topic,
            text: text.into(),
            details: details.into(),
        }
    }
}

pub(super) const NO_MCP_SERVER: &str =
    "Agents cannot connect to Tachyon until it restarts, because its MCP server did not start.";
pub(super) const MCP_NOT_PUBLISHED: &str = "Agents cannot find Tachyon on their own until it \
     restarts. Copy its MCP address from Settings to connect one.";
pub(super) const CDP_NOT_PUBLISHED: &str =
    "Agents cannot find Tachyon's debug port until it restarts.";
pub(super) const NO_EXTENSIONS: &str =
    "Your extensions are off this time, because Tachyon could not read which ones you turned on.";
pub(super) const THEME_UNUSABLE: &str = "Tachyon could not use theme.toml, so it shows its \
     standard look. Fix the file, then press Ctrl+Alt+R.";
pub(super) const DEVTOOLS_UNDOCKED: &str =
    "DevTools could not open inside the window, so it opened in a window of its own.";

/// "a", "a and b", "a, b and c".
fn and_list<S: AsRef<str>>(items: &[S]) -> String {
    match items {
        [] => String::new(),
        [one] => one.as_ref().to_string(),
        [rest @ .., last] => format!(
            "{} and {}",
            rest.iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(", "),
            last.as_ref()
        ),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The notice for data files Tachyon could not read: what it started without, and where each
/// damaged file now is.
pub(super) fn unreadable_notice(files: &[Unreadable]) -> (String, String) {
    let whats: Vec<&str> = files.iter().map(|f| f.what).collect();
    let them = if whats == ["history"] { "it" } else { "them" };
    let mut text = format!(
        "Your {} could not be read, so Tachyon started without {them}.",
        and_list(&whats)
    );
    let moved: Vec<&Path> = files
        .iter()
        .filter_map(|f| f.moved.as_deref().ok())
        .collect();
    match moved.as_slice() {
        [] => {}
        [one] => text.push_str(&format!(" The damaged file is kept as {}.", one.display())),
        many => {
            let names: Vec<String> = many.iter().map(|p| file_name(p)).collect();
            let folder = many[0].parent().unwrap_or(Path::new(""));
            text.push_str(&format!(
                " The damaged files are kept in {} as {}.",
                folder.display(),
                and_list(&names)
            ));
        }
    }
    let stuck: Vec<String> = files
        .iter()
        .filter(|f| f.moved.is_err())
        .map(|f| file_name(&f.path))
        .collect();
    match stuck.as_slice() {
        [] => {}
        [one] => text.push_str(&format!(
            " {one} stays as it is, and Tachyon will not save over it until it restarts."
        )),
        many => text.push_str(&format!(
            " {} stay as they are, and Tachyon will not save over them until it restarts.",
            and_list(many)
        )),
    }
    let details = files
        .iter()
        .map(|f| match &f.moved {
            Ok(to) => format!(
                "{}: {}\nKept as {}",
                f.path.display(),
                f.error,
                to.display()
            ),
            Err(e) => format!("{}: {}\nNot moved: {e}", f.path.display(), f.error),
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, details)
}

/// What could not be saved, in the user's words, with the last error, until it saves again.
#[derive(Debug, Default)]
pub(super) struct Unsaved(BTreeMap<&'static str, String>);

impl Unsaved {
    fn notice(&self) -> (String, String) {
        let whats: Vec<&str> = self.0.keys().copied().collect();
        let text = format!(
            "Tachyon could not save your {}. It tries again with the next change.",
            and_list(&whats)
        );
        let details = self
            .0
            .iter()
            .map(|(what, e)| format!("{what}: {e}"))
            .collect::<Vec<_>>()
            .join("\n");
        (text, details)
    }
}

/// The notice for a page whose process stopped. A private tab's site is not named: agents read
/// the notices too.
fn crash_text(tab: &Tab, background: bool) -> String {
    let site = (!tab.private).then(|| tab.site());
    let page = site.as_deref().unwrap_or("A page");
    if background {
        format!(
            "{page} stopped working while its tab was in the background, so Tachyon reloaded it."
        )
    } else {
        format!("{page} stopped working, so Tachyon reloaded it.")
    }
}

impl App {
    /// Logs a problem and adds it to the notice about its kind.
    pub(super) fn report(&mut self, problem: Problem) {
        log!("{} {}", problem.text, problem.details);
        self.notices
            .add(problem.topic, problem.text, Some(problem.details));
        self.refresh_notices();
    }

    pub(super) fn report_unreadable(&mut self, files: Vec<Unreadable>) {
        if files.is_empty() {
            return;
        }
        let (text, details) = unreadable_notice(&files);
        log!("{text} {details}");
        self.show_notice(Topic::Unreadable, text, Some(details));
    }

    /// Says once when `what` could not be saved, and takes the notice down when everything that
    /// failed has saved since.
    pub(super) fn saved(&mut self, what: &'static str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                if self.unsaved.0.remove(what).is_some()
                    && self.unsaved.0.is_empty()
                    && self.notices.close_topic(Topic::Unsaved)
                {
                    log!("{what} saved again");
                    self.refresh_notices();
                }
            }
            Err(e) => {
                let before = self.unsaved.0.insert(what, e.clone());
                if before.as_ref() != Some(&e) {
                    log!("could not save {what}: {e}");
                }
                if before.is_none() {
                    let (text, details) = self.unsaved.notice();
                    self.show_notice(Topic::Unsaved, text, Some(details));
                }
            }
        }
    }

    pub(super) fn save_bookmarks(&mut self) {
        let result = self.bookmarks.save_if_dirty();
        self.saved("bookmarks", result);
    }

    pub(super) fn save_history(&mut self) {
        let result = self.history.save_if_dirty();
        self.saved("history", result);
    }

    pub(super) fn save_zoom(&mut self) {
        let result = self.zoom.save_if_dirty();
        self.saved("page zoom levels", result);
    }

    pub(super) fn save_config(&mut self) -> bool {
        let result = self
            .cfg
            .save(&self.paths.config())
            .map_err(|e| e.to_string());
        let written = result.is_ok();
        self.saved("settings", result);
        written
    }

    /// The page in tab `idx` stopped and is being reloaded; `background` when that happened
    /// out of sight and the user just opened the tab.
    pub(super) fn say_crashed(&mut self, idx: usize, background: bool) {
        let text = crash_text(&self.tabs[idx], background);
        self.show_notice(Topic::PageCrash, text, None);
    }

    /// theme.toml could not be used; Tachyon shows the default look until it can.
    pub(super) fn report_theme(&mut self, error: String) {
        let details = format!("{}\n{error}", self.paths.theme().display());
        log!("theme.toml: {error}");
        self.show_notice(Topic::Theme, THEME_UNUSABLE, Some(details));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_page_that_crashed_is_not_named() {
        let mut tab = Tab::new(1, "https://example.test/secret".into(), String::new());
        for background in [false, true] {
            tab.private = false;
            let public = crash_text(&tab, background);
            assert!(public.starts_with("example.test "));
            tab.private = true;
            let private = crash_text(&tab, background);
            assert_eq!(private, public.replacen("example.test", "A page", 1));
            assert!(!private.contains("example.test"));
            assert_eq!(private.contains("background"), background);
        }
    }
}
