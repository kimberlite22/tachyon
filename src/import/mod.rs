//! Importing data from Chrome, Edge, Brave, Vivaldi and Firefox.
//!
//! Scope, chosen so the code only ever reads non-sensitive data from other browsers:
//!   * **Bookmarks** and **History** are read directly because they are plaintext/unencrypted.
//!   * **Passwords** are imported from a CSV the user exports from the source browser (every major
//!     browser has a built-in, OS-authenticated "Export passwords") and written directly into
//!     Tachyon's own autofill store. Tachyon never reads another browser's password store;
//!     that also avoids Chrome's app-bound encryption, which blocks direct reads anyway.
//!
//! Readers are plain functions over files, so they are unit tested on any platform.

pub mod chromium;
pub mod crypto;
pub mod csv;
pub mod firefox;
pub mod login_db;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Decrypts a Windows DPAPI blob for the current user (used only for Tachyon's own key).
pub type Unprotect<'a> = &'a dyn Fn(&[u8]) -> Option<Vec<u8>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserKind {
    Chrome,
    Edge,
    Brave,
    Vivaldi,
    Firefox,
}

impl BrowserKind {
    pub fn label(self) -> &'static str {
        match self {
            BrowserKind::Chrome => "Google Chrome",
            BrowserKind::Edge => "Microsoft Edge",
            BrowserKind::Brave => "Brave",
            BrowserKind::Vivaldi => "Vivaldi",
            BrowserKind::Firefox => "Mozilla Firefox",
        }
    }
}

/// One browser profile found on this machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub kind: BrowserKind,
    /// Display name of the profile ("Default", "Work", ...).
    pub name: String,
    /// The profile folder (Chromium: `User Data\Default`; Firefox: the profile directory).
    pub dir: PathBuf,
}

impl Profile {
    pub fn label(&self) -> String {
        format!("{} ({})", self.kind.label(), self.name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportedBookmark {
    pub title: String,
    pub url: String,
    /// "" = top level; otherwise a path like "Work/Docs".
    pub folder: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportedVisit {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix seconds.
    pub last_visit: u64,
}

/// A login to add to Tachyon's own store. Always comes from a user-exported CSV.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedLogin {
    /// Page the login is for, e.g. "https://github.com/login".
    pub origin: String,
    pub username: String,
    pub password: String,
}

/// "https://example.com:8443" from "https://example.com:8443/path?x".
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    (!host.is_empty() && !scheme.is_empty())
        .then(|| format!("{}://{}", scheme.to_ascii_lowercase(), host))
}

/// What was read from one profile.
#[derive(Debug, Default)]
pub struct ImportData {
    pub bookmarks: Vec<ImportedBookmark>,
    pub history: Vec<ImportedVisit>,
    /// Site icons as (page URL, image bytes), the size closest to 32 px first.
    pub icons: Vec<(String, Vec<u8>)>,
    pub errors: Vec<String>,
}

/// Icons are cosmetic: a missing or unreadable icon database must not turn the import into an
/// error, so failures just yield no icons.
fn read_icons(src: &Path, scratch: &Path, name: &str, sql: &str) -> Vec<(String, Vec<u8>)> {
    let Ok(db) = copy_db(src, scratch, name) else {
        return Vec::new();
    };
    let Ok(conn) = open_db(&db) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Selection {
    pub bookmarks: bool,
    pub history: bool,
}

/// Reads the selected non-sensitive data (bookmarks, history) from one profile.
pub fn read_profile(profile: &Profile, what: Selection, scratch: &Path) -> ImportData {
    match profile.kind {
        BrowserKind::Firefox => firefox::read(profile, what, scratch),
        _ => chromium::read(profile, what, scratch),
    }
}

/// Discover only the profile directories needed for bookmark and history import.
pub fn detect_profiles() -> Vec<Profile> {
    let directory = |var| std::env::var_os(var).map(PathBuf::from);
    #[cfg(windows)]
    if let (Some(local), Some(roaming)) = (directory("LOCALAPPDATA"), directory("APPDATA")) {
        return windows_profiles(&local, &roaming);
    }
    #[cfg(target_os = "linux")]
    if let Some(home) = directory("HOME") {
        let config = directory("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        return profiles_at(
            &config,
            &home.join(".mozilla/firefox"),
            [
                "google-chrome",
                "vivaldi",
                "microsoft-edge",
                "BraveSoftware/Brave-Browser",
            ],
        );
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = directory("HOME") {
        let support = home.join("Library/Application Support");
        return profiles_at(
            &support,
            &support.join("Firefox"),
            [
                "Google/Chrome",
                "Vivaldi",
                "Microsoft Edge",
                "BraveSoftware/Brave-Browser",
            ],
        );
    }
    Vec::new()
}

#[cfg(any(windows, test))]
fn windows_profiles(local: &Path, roaming: &Path) -> Vec<Profile> {
    profiles_at(
        local,
        &roaming.join("Mozilla/Firefox"),
        [
            "Google/Chrome/User Data",
            "Vivaldi/User Data",
            "Microsoft/Edge/User Data",
            "BraveSoftware/Brave-Browser/User Data",
        ],
    )
}

fn profiles_at(base: &Path, firefox_root: &Path, folders: [&str; 4]) -> Vec<Profile> {
    let mut out = Vec::new();
    let browsers = [
        BrowserKind::Chrome,
        BrowserKind::Vivaldi,
        BrowserKind::Edge,
        BrowserKind::Brave,
    ];
    for (kind, rel) in browsers.into_iter().zip(folders) {
        out.extend(chromium::profiles(kind, &base.join(rel)));
    }
    out.extend(firefox::profiles(firefox_root));
    out
}

pub(crate) const HISTORY_LIMIT: usize = 20_000;
pub(crate) const WINDOWS_TO_UNIX_SECS: i64 = 11_644_473_600;

/// Collects decoded SQLite rows, recording skipped row errors in `warnings` instead of dropping
/// them silently.
pub(crate) fn collect_rows<T>(
    rows: impl Iterator<Item = rusqlite::Result<T>>,
    kind: &str,
    warnings: &mut Vec<String>,
) -> Vec<T> {
    let mut out = Vec::new();
    let mut skipped = 0usize;
    let mut first_err = None;
    for row in rows {
        match row {
            Ok(item) => out.push(item),
            Err(e) => {
                skipped += 1;
                first_err.get_or_insert(e);
            }
        }
    }
    if let Some(err) = first_err {
        warnings.push(format!("Skipped {skipped} unreadable {kind} row(s): {err}"));
    }
    out
}

/// Runs a history SQL query returning `(url, title, visit_count, timestamp)` columns.
pub(crate) fn query_history(
    conn: &rusqlite::Connection,
    sql: &str,
    convert_ts: impl Fn(&rusqlite::Row<'_>, usize) -> rusqlite::Result<u64>,
    warnings: &mut Vec<String>,
) -> Result<Vec<ImportedVisit>, String> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("Failed to read history: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            let url: String = row.get(0)?;
            let title: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let visits: i64 = row.get(2)?;
            Ok(ImportedVisit {
                url,
                title,
                visits: visits.max(0) as u32,
                last_visit: convert_ts(row, 3)?,
            })
        })
        .map_err(|e| format!("Failed to read history: {e}"))?;
    Ok(collect_rows(rows, "history", warnings))
}

/// Copies a database to a scratch folder so it can be read while the browser holds a lock on it.
pub(crate) fn copy_db(src: &Path, scratch: &Path, name: &str) -> Result<PathBuf, String> {
    if !src.is_file() {
        return Err(format!("Not found: {}", src.display()));
    }
    std::fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let dst = scratch.join(name);
    std::fs::copy(src, &dst).map_err(|e| {
        format!(
            "Could not read {} (close that browser first): {e}",
            src.display()
        )
    })?;
    for suffix in ["-wal", "-journal"] {
        let side = PathBuf::from(format!("{}{suffix}", src.display()));
        let side_dst = PathBuf::from(format!("{}{suffix}", dst.display()));
        match std::fs::remove_file(&side_dst) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Could not remove stale sidecar {}: {e}",
                    side_dst.display()
                ));
            }
        }
        match std::fs::metadata(&side) {
            Ok(meta) if meta.is_file() => {
                std::fs::copy(&side, &side_dst).map_err(|e| {
                    format!(
                        "Could not read {} (close that browser first): {e}",
                        side.display()
                    )
                })?;
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Could not inspect {} (close that browser first): {e}",
                    side.display()
                ));
            }
        }
    }
    Ok(dst)
}

pub(crate) fn open_db(path: &Path) -> Result<rusqlite::Connection, String> {
    rusqlite::Connection::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))
}

/// Legacy `pending-import.json` reader and clearer; exists only to drain queues created by older
/// versions into the autofill store.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct PendingImport {
    /// Paths of user-exported password CSV files waiting to be applied.
    pub password_csvs: Vec<PathBuf>,
}

impl PendingImport {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Removes the legacy queue file. Writing new queues is no longer supported.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if !self.password_csvs.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Writing new pending-import.json queues is no longer supported",
            ));
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tachyon-import-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_of_extracts_scheme_and_host() {
        assert_eq!(
            origin_of("https://GitHub.com/login?x=1").as_deref(),
            Some("https://GitHub.com")
        );
        assert_eq!(
            origin_of("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(origin_of("nope"), None);
    }

    #[test]
    fn pending_loads_legacy_json_and_clears() {
        let dir = test_dir("pending");
        let path = dir.join("pending-import.json");
        std::fs::write(&path, r#"{"password_csvs":["C:/x.csv"]}"#).unwrap();
        let loaded = PendingImport::load(&path);
        assert_eq!(loaded.password_csvs, vec![PathBuf::from("C:/x.csv")]);
        assert!(loaded.save(&path).is_err());
        PendingImport::default().save(&path).unwrap();
        assert!(!path.exists());
        // Missing file is benign.
        PendingImport::default().save(&path).unwrap();
        // Other removal errors propagate.
        assert!(PendingImport::default().save(&dir).is_err());
    }

    #[test]
    fn collect_rows_keeps_good_rows_and_reports_errors() {
        let items = vec![
            Ok(1),
            Err(rusqlite::Error::InvalidColumnIndex(0)),
            Ok(2),
            Err(rusqlite::Error::InvalidColumnIndex(1)),
        ];
        let mut warnings = Vec::new();
        let out = collect_rows(items.into_iter(), "history", &mut warnings);
        assert_eq!(out, vec![1, 2]);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].starts_with("Skipped 2 unreadable history row(s):"),
            "{warnings:?}"
        );
    }

    #[test]
    fn detects_profiles() {
        let dir = test_dir("detect");
        let local = dir.join("local");
        let roaming = dir.join("roaming");
        let chrome = local.join("Google/Chrome/User Data");
        std::fs::create_dir_all(chrome.join("Default")).unwrap();
        std::fs::create_dir_all(chrome.join("Profile 2")).unwrap();
        std::fs::write(chrome.join("Default/Bookmarks"), "{}").unwrap();
        std::fs::write(chrome.join("Profile 2/History"), "").unwrap();
        std::fs::write(
            chrome.join("Local State"),
            r#"{"profile":{"info_cache":{"Default":{"name":"Personal"},"Profile 2":{"name":"Work"}}}}"#,
        )
        .unwrap();
        let ff = roaming.join("Mozilla/Firefox");
        std::fs::create_dir_all(ff.join("Profiles/abc.default-release")).unwrap();
        std::fs::write(ff.join("Profiles/abc.default-release/places.sqlite"), "").unwrap();
        std::fs::write(
            ff.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/abc.default-release\n",
        )
        .unwrap();

        let labels: Vec<String> = windows_profiles(&local, &roaming)
            .iter()
            .map(Profile::label)
            .collect();
        assert_eq!(
            labels,
            vec![
                "Google Chrome (Personal)",
                "Google Chrome (Work)",
                "Mozilla Firefox (default-release)"
            ]
        );
    }
}
