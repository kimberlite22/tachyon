//! Importing data from Chrome, Edge, Brave and Firefox.
//!
//! Scope, chosen so the code only ever reads non-sensitive data from other browsers:
//!   * **Bookmarks** and **History** are read directly — they are plaintext/unencrypted.
//!   * **Passwords** are imported from a CSV the user exports from the source browser (every major
//!     browser has a built-in, OS-authenticated "Export passwords"). Tachyon writes them into
//!     its *own* Chromium store (see `login_db`). It never reads another browser's password store;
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

#[cfg(test)]
impl ImportedLogin {
    /// Chromium's grouping key, e.g. "https://github.com/".
    pub fn realm(&self) -> String {
        origin_of(&self.origin)
            .map(|o| format!("{o}/"))
            .unwrap_or_default()
    }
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
        let _ = std::fs::remove_file(&side_dst);
        if side.is_file() {
            let _ = std::fs::copy(&side, &side_dst);
        }
    }
    Ok(dst)
}

pub(crate) fn open_db(path: &Path) -> Result<rusqlite::Connection, String> {
    rusqlite::Connection::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------------------------
// Pending password imports (applied at startup, before Chromium locks its own Login Data)

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if self.password_csvs.is_empty() {
            let _ = std::fs::remove_file(path);
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::paths::write_atomic(path, &bytes)
    }

    #[cfg(test)]
    pub fn add_csv(&mut self, path: PathBuf) {
        if !self.password_csvs.contains(&path) {
            self.password_csvs.push(path);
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
    fn origins_and_realm() {
        assert_eq!(
            origin_of("https://GitHub.com/login?x=1").as_deref(),
            Some("https://GitHub.com")
        );
        assert_eq!(
            origin_of("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(origin_of("nope"), None);
        let login = ImportedLogin {
            origin: "https://a.com/login".into(),
            username: "u".into(),
            password: "p".into(),
        };
        assert_eq!(login.realm(), "https://a.com/");
    }

    #[test]
    fn pending_roundtrip() {
        let dir = test_dir("pending");
        let path = dir.join("p.json");
        let mut p = PendingImport::default();
        p.add_csv(PathBuf::from("C:/x.csv"));
        p.add_csv(PathBuf::from("C:/x.csv"));
        assert_eq!(p.password_csvs.len(), 1);
        p.save(&path).unwrap();
        assert_eq!(PendingImport::load(&path), p);
        PendingImport::default().save(&path).unwrap();
        assert!(!path.exists());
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
