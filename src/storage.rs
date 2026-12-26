//! Bookmarks, history and the saved session, stored as small JSON files.

use crate::mcp::agent::Identity;
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn unix_time() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub fn now_secs() -> u64 {
    unix_time().as_secs()
}

/// Stable names for stored data. The offset is part of the on-disk format.
pub(crate) fn fnv1a(text: &str, offset: u64) -> u64 {
    text.bytes().fold(offset, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A data file that is there but could not be read. Tachyon starts without what it held and
/// never writes over it: it is renamed to `<name>.broken`, or left alone when that fails.
#[derive(Clone, Debug, PartialEq)]
pub struct Unreadable {
    /// What the file holds, in the user's words ("bookmarks").
    pub what: &'static str,
    pub path: PathBuf,
    pub error: String,
    /// Where the file was moved, or why it could not be.
    pub moved: Result<PathBuf, String>,
}

/// Files this run must not write: unreadable ones that could not be moved aside.
static KEEP: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn load_json<T: DeserializeOwned + Default>(
    path: &Path,
    what: &'static str,
    unreadable: &mut Vec<Unreadable>,
) -> T {
    let error = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => return value,
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(e) => e.to_string(),
    };
    let moved = set_aside(path);
    if moved.is_err() {
        KEEP.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
    }
    unreadable.push(Unreadable {
        what,
        path: path.to_path_buf(),
        error,
        moved,
    });
    T::default()
}

/// Renames `path` to `<name>.broken`, or to `<name>.broken-<seconds>` when an older copy already
/// has that name, so no damaged copy replaces another.
fn set_aside(path: &Path) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut target = path.with_file_name(format!("{name}.broken"));
    if target.symlink_metadata().is_ok() {
        target = path.with_file_name(format!("{name}.broken-{}", now_secs()));
    }
    if target.symlink_metadata().is_ok() {
        return Err(format!("{} already exists", target.display()));
    }
    std::fs::rename(path, &target)
        .map(|()| target)
        .map_err(|e| e.to_string())
}

/// Writes `value` to `path`, except over an unreadable file that stayed in place: the user was told
/// it is kept, so it is not saved over this run.
fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if KEEP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|p| p == path)
    {
        return Ok(());
    }
    write_json(path, value).map_err(|e| e.to_string())
}

fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    crate::paths::write_atomic(path, &bytes)
}

fn save_dirty(path: &Path, value: &impl Serialize, dirty: &mut bool) -> Result<(), String> {
    if *dirty {
        save_json(path, value)?;
        *dirty = false;
    }
    Ok(())
}

/// Private permission stores have no path and never write to disk.
pub(crate) fn save_sites(
    path: Option<&Path>,
    sites: &impl Serialize,
    dirty: &mut bool,
) -> std::io::Result<()> {
    if let Some(path) = path.filter(|_| *dirty) {
        write_json(path, sites)?;
        *dirty = false;
    }
    Ok(())
}

/// Whether a visit belongs in browsing history.
pub fn is_recordable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file:")
}

// ---------------------------------------------------------------------------------------------
// Bookmarks

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub added: u64,
    /// Folder path like "Work/Projects"; "" = directly on the bookmarks bar. A folder exists while
    /// it holds a bookmark, so there is nothing else to store for it.
    #[serde(default)]
    pub folder: String,
}

/// What a folder shows, in bookmark order: its own bookmarks, and each subfolder once, where its
/// first bookmark is.
#[derive(Clone, Debug, PartialEq)]
pub enum FolderEntry {
    Bookmark(usize),
    /// Full path and display name.
    Folder(String, String),
}

/// Where imports file what lived outside the source browser's bar. Like Chrome's "Other
/// bookmarks", the bookmarks bar keeps it at its right end.
pub const OTHER_FOLDER: &str = "Other Bookmarks";

/// "a / b/" → "a/b".
fn normalize_folder(folder: &str) -> String {
    folder
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

pub struct Bookmarks {
    items: Vec<Bookmark>,
    path: PathBuf,
    dirty: bool,
}

impl Bookmarks {
    pub fn load(path: &Path, unreadable: &mut Vec<Unreadable>) -> Self {
        Self {
            items: load_json(path, "bookmarks", unreadable),
            path: path.to_path_buf(),
            dirty: false,
        }
    }

    pub fn items(&self) -> &[Bookmark] {
        &self.items
    }

    pub fn contains(&self, url: &str) -> bool {
        self.items.iter().any(|b| b.url == url)
    }

    /// Adds or removes `url` on the bookmarks bar; returns whether it is bookmarked afterwards.
    pub fn toggle(&mut self, url: &str, title: &str) -> bool {
        if let Some(pos) = self.items.iter().position(|b| b.url == url) {
            self.items.remove(pos);
            self.dirty = true;
            false
        } else {
            self.add(url, title, "");
            true
        }
    }

    pub fn add(&mut self, url: &str, title: &str, folder: &str) {
        let title = if title.trim().is_empty() { url } else { title };
        let folder = normalize_folder(folder);
        self.items.push(Bookmark {
            title: title.to_string(),
            url: url.to_string(),
            added: now_secs(),
            folder,
        });
        self.dirty = true;
    }

    /// For a re-import: a bookmark still loose on the bar moves into the folder it has in the
    /// source browser (earlier versions imported everything flat onto the bar).
    pub fn file_if_loose(&mut self, url: &str, folder: &str) {
        let folder = normalize_folder(folder);
        if let Some(b) = self
            .items
            .iter_mut()
            .find(|b| b.url == url && b.folder.is_empty() && !folder.is_empty())
        {
            b.folder = folder;
            self.dirty = true;
        }
    }

    /// Edits a bookmark in place. An empty title falls back to the URL.
    pub fn update(&mut self, index: usize, title: &str, url: &str, folder: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        if let Some(b) = self.items.get_mut(index) {
            let title = title.trim();
            b.title = if title.is_empty() {
                url.to_string()
            } else {
                title.to_string()
            };
            b.url = url.to_string();
            b.folder = normalize_folder(folder);
            self.dirty = true;
        }
    }

    pub fn folder_entries(&self, folder: &str) -> Vec<FolderEntry> {
        let mut out = Vec::new();
        for (i, b) in self.items.iter().enumerate() {
            if b.folder == folder {
                out.push(FolderEntry::Bookmark(i));
                continue;
            }
            let rest = if folder.is_empty() {
                Some(b.folder.as_str())
            } else {
                b.folder
                    .strip_prefix(folder)
                    .and_then(|r| r.strip_prefix('/'))
            };
            let Some(name) = rest.and_then(|r| r.split('/').next()) else {
                continue;
            };
            let path = if folder.is_empty() {
                name.to_string()
            } else {
                format!("{folder}/{name}")
            };
            if !out
                .iter()
                .any(|e| matches!(e, FolderEntry::Folder(p, _) if *p == path))
            {
                out.push(FolderEntry::Folder(path, name.to_string()));
            }
        }
        out
    }

    /// Puts a folder's entries (as `folder_entries` lists them) in a new order. A subfolder moves
    /// with everything in it, and bookmarks outside `folder` keep their places: the folder's
    /// bookmarks are written back into the positions they held. Anything but a rearrangement of
    /// exactly those entries is ignored.
    pub fn reorder(&mut self, folder: &str, order: &[FolderEntry]) {
        let within = |b: &Bookmark, path: &str| {
            path.is_empty()
                || b.folder == path
                || b.folder
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        let slots: Vec<usize> = (0..self.items.len())
            .filter(|&i| within(&self.items[i], folder))
            .collect();
        let mut sequence = Vec::with_capacity(slots.len());
        for entry in order {
            match entry {
                FolderEntry::Bookmark(i) => sequence.push(*i),
                FolderEntry::Folder(path, _) => {
                    sequence.extend((0..self.items.len()).filter(|&i| within(&self.items[i], path)))
                }
            }
        }
        let mut taken = sequence.clone();
        taken.sort_unstable();
        if taken != slots {
            return;
        }
        let reordered: Vec<_> = sequence
            .into_iter()
            .map(|i| self.items[i].clone())
            .collect();
        for (slot, bookmark) in slots.into_iter().zip(reordered) {
            self.items[slot] = bookmark;
        }
        self.dirty = true;
    }

    /// Sorts a folder's entries by name like Chrome's "Sort by name": subfolders first.
    pub fn sort_by_name(&mut self, folder: &str) {
        let mut entries = self.folder_entries(folder);
        entries.sort_by_cached_key(|e| match e {
            FolderEntry::Folder(_, name) => (0, name.to_lowercase()),
            FolderEntry::Bookmark(i) => (1, self.items[*i].title.to_lowercase()),
        });
        self.reorder(folder, &entries);
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
            self.dirty = true;
        }
    }

    /// Saves when something changed. A failed save stays due, so the next one tries again.
    pub fn save_if_dirty(&mut self) -> Result<(), String> {
        save_dirty(&self.path, &self.items, &mut self.dirty)
    }
}

// ---------------------------------------------------------------------------------------------
// History

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub last_visit: u64,
    pub visits: u32,
}

const MAX_HISTORY: usize = 5000;

pub struct History {
    /// Most recent first.
    items: Vec<HistoryEntry>,
    path: PathBuf,
    dirty: bool,
}

impl History {
    pub fn load(path: &Path, unreadable: &mut Vec<Unreadable>) -> Self {
        let mut items: Vec<HistoryEntry> = load_json(path, "history", unreadable);
        items.sort_by_key(|e| std::cmp::Reverse(e.last_visit));
        Self {
            items,
            path: path.to_path_buf(),
            dirty: false,
        }
    }

    pub fn items(&self) -> &[HistoryEntry] {
        &self.items
    }

    pub fn record(&mut self, url: &str, title: &str, now: u64) {
        if !is_recordable(url) {
            return;
        }
        let mut entry = match self.items.iter().position(|e| e.url == url) {
            Some(pos) => self.items.remove(pos),
            None => HistoryEntry {
                url: url.to_string(),
                title: String::new(),
                last_visit: 0,
                visits: 0,
            },
        };
        entry.visits = entry.visits.saturating_add(1);
        entry.last_visit = now;
        if !title.is_empty() {
            entry.title = title.to_string();
        }
        self.items.insert(0, entry);
        self.items.truncate(MAX_HISTORY);
        self.dirty = true;
    }

    pub fn update_title(&mut self, url: &str, title: &str) {
        if let Some(e) = self.items.iter_mut().find(|e| e.url == url) {
            if e.title != title && !title.is_empty() {
                e.title = title.to_string();
                self.dirty = true;
            }
        }
    }

    pub fn remove_url(&mut self, url: &str) {
        let before = self.items.len();
        self.items.retain(|e| e.url != url);
        self.dirty |= self.items.len() != before;
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.dirty = true;
    }

    /// Entries whose title or URL contains every word of `query` (case-insensitive), most recent first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&HistoryEntry> {
        let words = query_words(query);
        self.items
            .iter()
            .filter(|e| matches_words(&words, &e.title, &e.url))
            .take(limit)
            .collect()
    }

    /// Most visited sites, for the new tab page.
    pub fn top_sites(&self, limit: usize) -> Vec<&HistoryEntry> {
        let mut all: Vec<&HistoryEntry> = self.items.iter().take(500).collect();
        all.sort_by(|a, b| {
            b.visits
                .cmp(&a.visits)
                .then(b.last_visit.cmp(&a.last_visit))
        });
        all.truncate(limit);
        all
    }

    /// Saves when something changed. A failed save stays due, so the next one tries again.
    pub fn save_if_dirty(&mut self) -> Result<(), String> {
        save_dirty(&self.path, &self.items, &mut self.dirty)
    }
}

fn query_words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

fn matches_words(words: &[String], title: &str, url: &str) -> bool {
    let title = title.to_lowercase();
    let url = url.to_lowercase();
    words
        .iter()
        .all(|w| title.contains(w.as_str()) || url.contains(w.as_str()))
}

// ---------------------------------------------------------------------------------------------
// Address bar suggestions

/// Complete only the host. A frequent site can have hundreds of different page URLs, none of
/// which make the short dropdown list. Count them together, breaking ties by the latest visit.
pub fn inline_suffix<'a>(
    text: &str,
    tabs: &[(crate::tabs::TabId, &str, &'a str)],
    bookmarks: &'a Bookmarks,
    history: &'a History,
) -> Option<&'a str> {
    let prefix = crate::url_input::HostPrefix::parse(text)?;
    let mut scores = HashMap::<&str, (u64, u64)>::new();
    for entry in history.items() {
        if let Some(suffix) = prefix.suffix(&entry.url) {
            if suffix.is_empty() {
                return None;
            }
            let (visits, last) = scores.entry(suffix).or_default();
            *visits += u64::from(entry.visits);
            *last = (*last).max(entry.last_visit);
        }
    }
    let mut best = scores
        .into_iter()
        .max_by_key(|&(suffix, score)| (score, suffix))
        .map(|(suffix, _)| suffix);
    // A saved or open exact match also wins over a longer name.
    for url in bookmarks
        .items()
        .iter()
        .map(|b| b.url.as_str())
        .chain(tabs.iter().map(|&(_, _, url)| url))
    {
        if let Some(suffix) = prefix.suffix(url) {
            if suffix.is_empty() {
                return None;
            }
            best.get_or_insert(suffix);
        }
    }
    best
}

#[derive(Clone, Debug, PartialEq)]
pub enum SuggestionKind {
    Bookmark,
    History,
    Search,
    Url,
    /// An open tab: picking it switches there instead of loading the page a second time.
    Tab(crate::tabs::TabId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    pub title: String,
    /// What to load when picked (already a URL).
    pub url: String,
}

/// `tabs` are the open tabs the user may switch to: id, title, URL.
pub fn suggestions(
    query: &str,
    tabs: &[(crate::tabs::TabId, &str, &str)],
    bookmarks: &Bookmarks,
    history: &History,
    search_url: &str,
    limit: usize,
) -> Vec<Suggestion> {
    let mut out = Vec::new();
    if let Some(target) = crate::url_input::to_url(query, search_url) {
        let is_search =
            target == search_url.replace("{}", &crate::url_input::encode_query(query.trim()));
        out.push(Suggestion {
            kind: if is_search {
                SuggestionKind::Search
            } else {
                SuggestionKind::Url
            },
            title: if is_search {
                format!("Search \"{}\"", query.trim())
            } else {
                target.clone()
            },
            url: target,
        });
    } else {
        return out;
    }
    let words = query_words(query);
    // An open tab goes ahead of bookmarks and history, which then skip its URL: a second copy of
    // a page costs a second renderer.
    for &(id, title, url) in tabs
        .iter()
        .filter(|(_, title, url)| matches_words(&words, title, url))
    {
        if out.len() > limit / 2 {
            break;
        }
        if !out
            .iter()
            .any(|s| matches!(s.kind, SuggestionKind::Tab(_)) && s.url == url)
        {
            let title = if title.is_empty() { url } else { title };
            out.push(Suggestion {
                kind: SuggestionKind::Tab(id),
                title: title.to_string(),
                url: url.to_string(),
            });
        }
    }
    for b in bookmarks
        .items()
        .iter()
        .filter(|b| matches_words(&words, &b.title, &b.url))
    {
        if out.len() > limit / 2 {
            break;
        }
        if !out.iter().any(|s| s.url == b.url) {
            out.push(Suggestion {
                kind: SuggestionKind::Bookmark,
                title: b.title.clone(),
                url: b.url.clone(),
            });
        }
    }
    let mut hist = history.search(query, limit * 4);
    hist.sort_by(|a, b| {
        b.visits
            .cmp(&a.visits)
            .then(b.last_visit.cmp(&a.last_visit))
    });
    for h in hist {
        if out.len() >= limit {
            break;
        }
        if !out.iter().any(|s| s.url == h.url) {
            let title = if h.title.is_empty() {
                h.url.clone()
            } else {
                h.title.clone()
            };
            out.push(Suggestion {
                kind: SuggestionKind::History,
                title,
                url: h.url.clone(),
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Page zoom

/// Page zoom per host, as Chrome keeps it: a site comes back at the zoom it was left at, in
/// every tab and after a discarded tab reloads.
pub struct ZoomLevels {
    levels: BTreeMap<String, f64>,
    path: PathBuf,
    dirty: bool,
}

impl ZoomLevels {
    pub fn load(path: &Path, unreadable: &mut Vec<Unreadable>) -> Self {
        Self {
            levels: load_json(path, "page zoom levels", unreadable),
            path: path.to_path_buf(),
            dirty: false,
        }
    }

    pub fn get(&self, host: &str) -> f64 {
        self.levels.get(host).copied().unwrap_or(1.0)
    }

    /// 100 % is what every site gets anyway, so it is dropped rather than stored.
    pub fn set(&mut self, host: &str, factor: f64) {
        let changed = if (factor - 1.0).abs() < 0.001 {
            self.levels.remove(host).is_some()
        } else {
            self.levels.insert(host.to_string(), factor) != Some(factor)
        };
        self.dirty |= changed;
    }

    /// Saves when something changed. A failed save stays due, so the next one tries again.
    pub fn save_if_dirty(&mut self) -> Result<(), String> {
        save_dirty(&self.path, &self.levels, &mut self.dirty)
    }
}

// ---------------------------------------------------------------------------------------------
// Session

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    /// Set on an agent's tab, so it comes back to the same agent and group.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent: Option<AgentTab>,
}

/// A damaged record about agents loses only that, never the user's own tabs with the whole session.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    input: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(input)?).ok())
}

fn lenient_groups<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, SessionGroup>, D::Error> {
    Ok(lenient(input)?.unwrap_or_default())
}

fn is_false(value: &bool) -> bool {
    !value
}

/// An agent's tab as it was left. Private tabs and Canvas pages are never saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentTab {
    /// The ID the agent knew the tab by. The tab comes back under a new one.
    pub id: u64,
    pub owner: Identity,
    /// Its tab group, when that is not its owner's own group.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub direct_cdp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opener: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub muted: bool,
    /// The user interacted with the tab, so it stays until they close it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub important: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    /// Where the agent parked it, until the tab is used again.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub parked: Value,
    /// The user dragged it out of its group: it sits among their tabs, drawn as a plain tab.
    #[serde(default, skip_serializing_if = "is_false")]
    pub loose: bool,
}

impl AgentTab {
    /// The key of its tab group.
    pub fn group_key(&self) -> &str {
        if self.group.is_empty() {
            &self.owner.session
        } else {
            &self.group
        }
    }
}

/// An agent tab group's chip: the words its agent gave, and whether the user folded it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionGroup {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub folded: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    /// Logical size of the window when it was last not maximized.
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
    /// Only references to canvases the user explicitly chose to keep. No
    /// source markup, input, screenshots or ordinary private tabs here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub canvases: Vec<(String, String)>,
    #[serde(default)]
    pub window: Option<WindowState>,
    /// The browser windows besides the first, in the order they were opened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SessionWindow>,
    /// The groups of the agent tabs above, by key.
    #[serde(
        default,
        deserialize_with = "lenient_groups",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub groups: BTreeMap<String, SessionGroup>,
    /// The tab IDs this run handed out, from the first to the next one. The next run keeps
    /// clear of them, so an agent's command for an old tab never reaches a new one.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub ids: Option<(u64, u64)>,
}

/// One more browser window: its tabs, the one in front, and its size.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionWindow {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
    #[serde(default)]
    pub window: Option<WindowState>,
}

impl Session {
    pub fn load(path: &Path, unreadable: &mut Vec<Unreadable>) -> Self {
        load_json(path, "open tabs", unreadable)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        save_json(path, self)
    }

    /// The user turned session restore off: none of their tabs come back. With `keep_agents` the
    /// agents' tabs still do, all in the first window.
    pub fn only_agent_tabs(&mut self, keep_agents: bool) {
        let windows = std::mem::take(&mut self.windows);
        let tabs = std::mem::take(&mut self.tabs);
        self.tabs = tabs
            .into_iter()
            .chain(windows.into_iter().flat_map(|w| w.tabs))
            .filter(|t| keep_agents && t.agent.is_some())
            .collect();
        self.active = 0;
    }
}

/// "3m ago" style relative time.
pub fn relative_time(then: u64, now: u64) -> String {
    let d = now.saturating_sub(then);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86_399 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86_400),
    }
}

#[cfg(test)]
pub(crate) struct TestDir(PathBuf);

#[cfg(test)]
impl TestDir {
    pub(crate) fn new() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("tachyon-test-{}-{id}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("Could not create {}: {e}", dir.display()),
            }
        }
    }
}

#[cfg(test)]
impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_toggle_and_persist() {
        let dir = TestDir::new();
        let path = dir.join("b.json");
        let mut b = Bookmarks::load(&path, &mut Vec::new());
        assert!(b.toggle("https://github.com", "GitHub"));
        assert!(b.contains("https://github.com"));
        b.save_if_dirty().unwrap();
        let mut b2 = Bookmarks::load(&path, &mut Vec::new());
        assert_eq!(b2.items().len(), 1);
        assert!(!b2.toggle("https://github.com", ""));
        assert!(b2.items().is_empty());
    }

    #[test]
    fn a_damaged_file_is_set_aside_and_never_saved_over() {
        let dir = TestDir::new();
        let path = dir.join("bookmarks.json");
        std::fs::write(&path, b"[{\"title\": \"cut off").unwrap();
        let mut unreadable = Vec::new();
        let mut b = Bookmarks::load(&path, &mut unreadable);
        assert!(b.items().is_empty());
        let kept = dir.join("bookmarks.json.broken");
        assert_eq!(unreadable.len(), 1);
        assert_eq!(unreadable[0].what, "bookmarks");
        assert_eq!(unreadable[0].moved, Ok(kept.clone()));
        assert!(!unreadable[0].error.is_empty());
        assert_eq!(std::fs::read(&kept).unwrap(), b"[{\"title\": \"cut off");
        b.add("https://a.test/", "A", "");
        b.save_if_dirty().unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"[{\"title\": \"cut off");

        // A second damaged file keeps the first copy too.
        std::fs::write(&path, b"{").unwrap();
        let mut again = Vec::new();
        Session::load(&path, &mut again);
        let second = again[0].moved.clone().unwrap();
        assert_ne!(second, kept);
        assert_eq!(std::fs::read(&second).unwrap(), b"{");
        assert_eq!(std::fs::read(&kept).unwrap(), b"[{\"title\": \"cut off");

        // A missing file is no problem.
        let mut none = Vec::new();
        History::load(&dir.join("history.json"), &mut none);
        assert!(none.is_empty());
    }

    #[test]
    fn a_damaged_file_that_cannot_move_stays_as_it_is() {
        let dir = TestDir::new();
        let path = dir.join("zoom.json");
        std::fs::write(&path, b"not json").unwrap();
        // Every name it could move to is taken.
        std::fs::write(dir.join("zoom.json.broken"), b"older").unwrap();
        let now = now_secs();
        for s in now..now + 30 {
            std::fs::write(dir.join(format!("zoom.json.broken-{s}")), b"older").unwrap();
        }
        let mut unreadable = Vec::new();
        let mut z = ZoomLevels::load(&path, &mut unreadable);
        assert!(unreadable[0].moved.is_err());
        z.set("a.test", 1.5);
        z.save_if_dirty().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"not json");
    }

    #[test]
    fn bookmarks_can_be_edited() {
        let dir = TestDir::new();
        let path = dir.join("b.json");
        let mut b = Bookmarks::load(&path, &mut Vec::new());
        b.toggle("https://a.com", "A");
        b.update(0, "  Renamed  ", " https://b.com ", " Work / Projects/ ");
        assert_eq!(b.items()[0].title, "Renamed");
        assert_eq!(b.items()[0].url, "https://b.com");
        assert_eq!(b.items()[0].folder, "Work/Projects");
        // An empty title falls back to the URL; an empty URL is rejected.
        b.update(0, "", "https://c.com", "");
        assert_eq!(b.items()[0].title, "https://c.com");
        assert_eq!(
            b.items()[0].folder,
            "",
            "an empty folder puts it back on the bar"
        );
        b.update(0, "keep", "   ", "");
        assert_eq!(b.items()[0].url, "https://c.com");
        b.update(9, "x", "https://x.com", ""); // out of range is a no-op
        assert_eq!(b.items().len(), 1);
    }

    #[test]
    fn folders_show_where_their_first_bookmark_is() {
        let dir = TestDir::new();
        let mut b = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        b.add("https://a.com", "A", "");
        b.add("https://w1.com", "W1", "Work");
        b.add("https://b.com", "B", "");
        b.add("https://p.com", "P", "Work/Projects");
        b.add("https://w2.com", "W2", "Work");
        b.add("https://x.com", "X", "Workspace"); // a sibling whose name starts like Work
        use FolderEntry::*;
        assert_eq!(
            b.folder_entries(""),
            vec![
                Bookmark(0),
                Folder("Work".into(), "Work".into()),
                Bookmark(2),
                Folder("Workspace".into(), "Workspace".into())
            ]
        );
        assert_eq!(
            b.folder_entries("Work"),
            vec![
                Bookmark(1),
                Folder("Work/Projects".into(), "Projects".into()),
                Bookmark(4)
            ]
        );

        // Re-importing files a loose bar bookmark into its source folder, and leaves filed ones alone.
        b.file_if_loose("https://a.com", "Other Bookmarks");
        b.file_if_loose("https://w1.com", "Other Bookmarks");
        assert_eq!(b.items()[0].folder, "Other Bookmarks");
        assert_eq!(b.items()[1].folder, "Work");
    }

    fn titles(b: &Bookmarks) -> Vec<&str> {
        b.items().iter().map(|x| x.title.as_str()).collect()
    }

    #[test]
    fn a_folder_moves_with_everything_in_it() {
        let dir = TestDir::new();
        let mut b = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        b.add("https://a.com", "A", "");
        b.add("https://w1.com", "W1", "Work");
        b.add("https://b.com", "B", "");
        b.add("https://p.com", "P", "Work/Projects");
        b.add("https://w2.com", "W2", "Work");
        use FolderEntry::*;
        // Drag Work to the bar's end: its three bookmarks go after B, in their own order.
        let work = Folder("Work".into(), "Work".into());
        b.reorder("", &[Bookmark(0), Bookmark(2), work.clone()]);
        assert_eq!(titles(&b), ["A", "B", "W1", "P", "W2"]);
        assert_eq!(b.folder_entries(""), vec![Bookmark(0), Bookmark(1), work]);

        // Inside a folder only that folder's places are reused; the bar's bookmarks stay put.
        b.reorder(
            "Work",
            &[
                Folder("Work/Projects".into(), "Projects".into()),
                Bookmark(4),
                Bookmark(2),
            ],
        );
        assert_eq!(titles(&b), ["A", "B", "P", "W2", "W1"]);

        // Not a rearrangement of exactly the folder's entries: nothing happens.
        let before = titles(&b).join(",");
        b.reorder("", &[Bookmark(0)]);
        b.reorder(
            "",
            &[
                Bookmark(0),
                Bookmark(0),
                Bookmark(1),
                Folder("Work".into(), "Work".into()),
            ],
        );
        assert_eq!(titles(&b).join(","), before);
    }

    #[test]
    fn sorting_by_name_puts_folders_first() {
        let dir = TestDir::new();
        let mut b = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        b.add("https://z.com", "zeta", "");
        b.add("https://o.com", "Other", "Other Bookmarks");
        b.add("https://a.com", "Alpha", "");
        b.add("https://w.com", "W", "Work");
        b.add("https://b.com", "beta", "");
        b.sort_by_name("");
        // Folders ("Other Bookmarks", "Work") come first in alphabetical order, then bookmarks, ignoring case.
        assert_eq!(titles(&b), ["Other", "W", "Alpha", "beta", "zeta"]);
        assert!(b.dirty);
    }

    #[test]
    fn history_dedupes_and_orders() {
        let dir = TestDir::new();
        let mut h = History::load(&dir.join("h.json"), &mut Vec::new());
        h.record("https://a.com", "A", 1);
        h.record("https://b.com", "B", 2);
        h.record("https://a.com", "", 3);
        h.record("about:blank", "", 4);
        assert_eq!(h.items().len(), 2);
        assert_eq!(h.items()[0].url, "https://a.com");
        assert_eq!(h.items()[0].visits, 2);
        assert_eq!(h.items()[0].title, "A");
        h.save_if_dirty().unwrap();
        let h2 = History::load(&dir.join("h.json"), &mut Vec::new());
        assert_eq!(h2.items(), h.items());
    }

    #[test]
    fn history_search_matches_all_words() {
        let dir = TestDir::new();
        let mut h = History::load(&dir.join("h.json"), &mut Vec::new());
        h.record("https://github.com/slint-ui/slint", "Slint GitHub", 1);
        h.record("https://gitlab.com/x", "GitLab", 2);
        assert_eq!(h.search("git slint", 10).len(), 1);
        assert_eq!(h.search("GIT", 10).len(), 2);
    }

    #[test]
    fn inline_completion_ranks_hosts_across_pages_before_recency() {
        let dir = TestDir::new();
        let bm = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        let mut h = History::load(&dir.join("h.json"), &mut Vec::new());
        assert_eq!(inline_suffix("x", &[], &bm, &h), None);
        h.record("https://x.com/home", "Home", 1);
        h.record("https://www.x.com/user?q=1", "Profile", 2);
        h.record("https://xbox.com/", "Xbox", 3);
        // Even a full dropdown of newer title, path or substring matches cannot drown it out.
        for i in 0..40 {
            h.record(&format!("https://example.org/{i}"), "X", 4 + i);
        }
        assert_eq!(inline_suffix("X", &[], &bm, &h), Some(".com"));
        h.record("https://xbox.com/", "Xbox", 50);
        assert_eq!(inline_suffix("x", &[], &bm, &h), Some("box.com"));
        h.clear();
        assert_eq!(inline_suffix("x", &[], &bm, &h), None);
    }

    #[test]
    fn inline_completion_uses_only_matching_web_hosts() {
        let dir = TestDir::new();
        let mut bm = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        let mut h = History::load(&dir.join("h.json"), &mut Vec::new());
        let tabs = [(7, "Chat", "https://web.example.org:8443/chat#recent")];
        bm.add("https://www.whatsapp.com/download", "WhatsApp", "");
        h.record("https://www.google.com/search?q=whatsapp", "WhatsApp", 1);
        h.record("https://wrong.com@another.com/", "", 2);
        bm.add("file:///work.txt", "", "");
        bm.add("javascript://wrong.com/", "", "");
        let suffix = |s: &str| inline_suffix(s, &tabs, &bm, &h);
        assert_eq!(suffix("w"), Some("hatsapp.com"));
        assert_eq!(suffix("https://WWW.WH"), Some("atsapp.com"));
        assert_eq!(suffix("web."), Some("example.org:8443"));
        for s in [
            "",
            "http://wh",
            "what is",
            "w ",
            "!w",
            "wrong",
            "whatsapp.com/",
            "w?",
            "w@",
            "é",
        ] {
            assert_eq!(suffix(s), None, "{s}");
        }
        h.record("https://whatsapp.com.example.org", "", 3);
        assert_eq!(inline_suffix("whatsapp.com", &tabs, &bm, &h), None);
    }

    #[test]
    fn suggestions_put_action_first() {
        let dir = TestDir::new();
        let mut bm = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        bm.toggle("https://app.clickup.com", "ClickUp");
        let mut h = History::load(&dir.join("h.json"), &mut Vec::new());
        h.record("https://app.clickup.com", "ClickUp", 1);
        h.record("https://clickup.com/blog", "Blog", 2);
        let s = suggestions("clickup", &[], &bm, &h, "https://s/?q={}", 6);
        assert_eq!(s[0].kind, SuggestionKind::Search);
        assert_eq!(s[1].url, "https://app.clickup.com");
        assert_eq!(s.len(), 3, "bookmark and history duplicates are merged");
        let s = suggestions("github.com", &[], &bm, &h, "https://s/?q={}", 6);
        assert_eq!(s[0].kind, SuggestionKind::Url);
        assert_eq!(s[0].url, "https://github.com");
    }

    #[test]
    fn open_tabs_are_offered_instead_of_loading_the_page_again() {
        let dir = TestDir::new();
        let mut bm = Bookmarks::load(&dir.join("b.json"), &mut Vec::new());
        bm.toggle("https://app.clickup.com", "ClickUp");
        let mut h = History::load(&dir.join("h.json"), &mut Vec::new());
        h.record("https://app.clickup.com", "ClickUp", 1);
        h.record("https://clickup.com/pricing", "Pricing", 2);
        let tabs = [
            (7, "ClickUp", "https://app.clickup.com"),
            (8, "Inbox", "https://mail.example.com"),
            (9, "", "https://clickup.com/blog"),
            (10, "ClickUp copy", "https://app.clickup.com"),
        ];
        let s = suggestions("clickup", &tabs, &bm, &h, "https://s/?q={}", 8);
        let kinds: Vec<_> = s.iter().map(|s| s.kind.clone()).collect();
        assert_eq!(
            kinds[..3],
            [
                SuggestionKind::Search,
                SuggestionKind::Tab(7),
                SuggestionKind::Tab(9)
            ]
        );
        assert_eq!(
            s[2].title, "https://clickup.com/blog",
            "an untitled tab shows its URL"
        );
        // Its bookmark and history rows would load the page a second time.
        assert_eq!(
            s.iter()
                .filter(|s| s.url == "https://app.clickup.com")
                .count(),
            1
        );
        assert_eq!(s.last().unwrap().url, "https://clickup.com/pricing");
    }

    #[test]
    fn zoom_is_remembered_per_host() {
        let dir = TestDir::new();
        let path = dir.join("z.json");
        let mut z = ZoomLevels::load(&path, &mut Vec::new());
        assert_eq!(z.get("github.com"), 1.0);
        z.set("github.com", 1.25);
        z.set("example.com", 0.9);
        z.set("example.com", 1.0); // Ctrl+0
        z.save_if_dirty().unwrap();
        let z = ZoomLevels::load(&path, &mut Vec::new());
        assert_eq!(z.get("github.com"), 1.25);
        assert_eq!(z.get("example.com"), 1.0);
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("example.com"),
            "a site back at 100 % is forgotten"
        );
    }

    #[test]
    fn session_roundtrip() {
        let dir = TestDir::new();
        let agent = AgentTab {
            id: 41,
            owner: Identity::new("thread", "Agent", "Research"),
            group: String::new(),
            direct_cdp: false,
            opener: Some(40),
            muted: true,
            important: true,
            review: Some("Check prices".into()),
            parked: serde_json::json!({"url":"https://c.com/v","time":12.5}),
            loose: true,
        };
        let s = Session {
            canvases: vec![("agent".into(), "board".into())],
            tabs: vec![SessionTab {
                url: "https://a.com".into(),
                title: "A".into(),
                pinned: true,
                ..SessionTab::default()
            }],
            active: 0,
            window: Some(WindowState {
                width: 800.0,
                height: 600.0,
                maximized: true,
            }),
            windows: vec![SessionWindow {
                tabs: vec![
                    SessionTab {
                        url: "https://b.com".into(),
                        title: "B".into(),
                        ..SessionTab::default()
                    },
                    SessionTab {
                        url: "about:blank".into(),
                        agent: Some(agent),
                        ..SessionTab::default()
                    },
                ],
                active: 0,
                window: None,
            }],
            groups: BTreeMap::from([(
                "thread".into(),
                SessionGroup {
                    label: "Research".into(),
                    folded: true,
                },
            )]),
            ids: Some((40, 42)),
        };
        s.save(&dir.join("s.json")).unwrap();
        assert_eq!(Session::load(&dir.join("s.json"), &mut Vec::new()), s);
        assert_eq!(
            Session::load(&dir.join("missing.json"), &mut Vec::new()),
            Session::default()
        );
    }

    #[test]
    fn legacy_account_tabs_restore_as_ordinary_tabs() {
        let dir = TestDir::new();
        let path = dir.join("session.json");
        std::fs::write(
            &path,
            r#"{"tabs":[{"url":"https://example.test/","title":"A","pinned":true,"roblox_profile":123}],"active":0}"#,
        )
        .unwrap();
        let mut problems = Vec::new();
        let session = Session::load(&path, &mut problems);
        assert!(problems.is_empty());
        assert_eq!(
            session.tabs,
            [SessionTab {
                url: "https://example.test/".into(),
                title: "A".into(),
                pinned: true,
                agent: None,
            }]
        );
        session.save(&path).unwrap();
        assert!(!std::fs::read_to_string(path)
            .unwrap()
            .contains("roblox_profile"));
    }

    #[test]
    fn a_damaged_agent_record_keeps_the_rest_of_the_session() {
        let dir = TestDir::new();
        let path = dir.join("s.json");
        std::fs::write(
            &path,
            r#"{"tabs":[{"url":"https://a.com","title":"A","agent":{"id":"x"}}],
                "active":0,"ids":[1],"groups":{"k":5}}"#,
        )
        .unwrap();
        let s = Session::load(&path, &mut Vec::new());
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tabs[0].url, "https://a.com");
        assert!(s.tabs[0].agent.is_none() && s.ids.is_none() && s.groups.is_empty());
    }

    #[test]
    fn without_session_restore_only_agent_tabs_come_back_and_only_when_asked() {
        let tab = |url: &str, agent: bool| SessionTab {
            url: url.into(),
            agent: agent.then(|| AgentTab {
                id: 1,
                owner: Identity::new("thread", "Agent", ""),
                group: String::new(),
                direct_cdp: false,
                opener: None,
                muted: false,
                important: false,
                review: None,
                parked: Value::Null,
                loose: false,
            }),
            ..SessionTab::default()
        };
        let saved = Session {
            tabs: vec![
                tab("https://mine.test/", false),
                tab("https://a.test/", true),
            ],
            active: 1,
            windows: vec![SessionWindow {
                tabs: vec![
                    tab("https://b.test/", true),
                    tab("https://other.test/", false),
                ],
                ..SessionWindow::default()
            }],
            ..Session::default()
        };
        let mut kept = saved.clone();
        kept.only_agent_tabs(true);
        let urls: Vec<_> = kept.tabs.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(urls, ["https://a.test/", "https://b.test/"]);
        assert!(kept.windows.is_empty() && kept.active == 0);
        let mut fresh = saved;
        fresh.only_agent_tabs(false);
        assert!(fresh.tabs.is_empty() && fresh.windows.is_empty());
    }

    #[test]
    fn single_window_sessions_still_load() {
        let dir = TestDir::new();
        let path = dir.join("s.json");
        std::fs::write(
            &path,
            r#"{"tabs":[{"url":"https://a.com","title":"A"}],"active":0}"#,
        )
        .unwrap();
        let s = Session::load(&path, &mut Vec::new());
        assert_eq!(s.tabs.len(), 1);
        assert!(s.windows.is_empty());
        s.save(&path).unwrap();
        assert!(
            !std::fs::read_to_string(&path).unwrap().contains("windows"),
            "one window writes the old shape"
        );
    }
}
