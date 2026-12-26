//! External app / custom protocol link validation, prompt formatting, and saved allowlist.
//!
//! `webview.rs` cancels every request CEF cannot load itself and reports it to the UI thread.
//! Nothing reaches the OS before [`validate_external_url`] accepts it and the user confirms it
//! (or already allowed that `(origin, scheme)` pair).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::notifications::{origin_of, site_label};

/// Schemes never handed to the OS from a page. Every other scheme asks the user, so list only
/// what belongs to a browser itself or names a handler with a history of running code or
/// reaching files without asking.
const BLOCKED_SCHEMES: &[&str] = &[
    // Loaded by the browser, or internal to one.
    "http",
    "https",
    "ws",
    "wss",
    "file",
    "filesystem",
    "javascript",
    "data",
    "blob",
    "about",
    "chrome",
    "chrome-extension",
    "chrome-untrusted",
    "devtools",
    "tachyon",
    "view-source",
    // Script and system handlers.
    "vbscript",
    "ms-msdt",
    "search-ms",
    "search",
    "ms-cxh",
    "ms-cxh-full",
    "ms-appinstaller",
    "ms-officecmd",
    "shell",
    "smb",
    "hcp",
    "its",
    "ms-its",
    "mk",
    "mhtml",
    "res",
];

/// Schemes CEF loads itself (`IsInternalHandledScheme` in its scheme_registration.cc).
/// A main frame navigation to any other scheme leaves the current page in place.
const ENGINE_SCHEMES: &[&str] = &[
    "about",
    "blob",
    "devtools",
    "chrome",
    "chrome-untrusted",
    "data",
    "chrome-extension",
    "file",
    "filesystem",
    "http",
    "https",
    "javascript",
    "ws",
    "wss",
];

/// True when `url` has a scheme that CEF cannot load, so opening it never replaces the page.
pub fn leaves_browser(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        is_scheme(scheme)
            && !ENGINE_SCHEMES
                .iter()
                .any(|s| s.eq_ignore_ascii_case(scheme))
    })
}

/// Why a link was not offered to another app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The scheme is in [`BLOCKED_SCHEMES`].
    Blocked(String),
    Invalid(&'static str),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blocked(scheme) => write!(f, "{scheme} links are blocked"),
            Self::Invalid(reason) => f.write_str(reason),
        }
    }
}

impl Refused {
    /// What the user reads when a page's link is refused.
    pub fn notice(&self, origin: Option<&str>) -> String {
        let from = origin.map_or(String::new(), |o| format!(" from {}", site_label(o)));
        match self {
            Self::Blocked(scheme) => format!(
                "Blocked a {scheme} link{from}. These links can run system tools or reach files \
                 on this PC, so Tachyon never opens them."
            ),
            Self::Invalid(reason) => {
                format!("Could not open a link{from} in another app: {reason}.")
            }
        }
    }
}

fn is_scheme(raw: &str) -> bool {
    raw.starts_with(|c: char| c.is_ascii_alphabetic())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Validates a bare protocol scheme (RFC 3986 syntax, lowercased, not in [`BLOCKED_SCHEMES`]).
pub fn validate_external_scheme(raw: &str) -> Result<String, Refused> {
    if !is_scheme(raw) {
        return Err(Refused::Invalid("invalid scheme"));
    }
    let scheme = raw.to_ascii_lowercase();
    if BLOCKED_SCHEMES.contains(&scheme.as_str()) {
        return Err(Refused::Blocked(scheme));
    }
    Ok(scheme)
}

/// Escapes everything outside the URL characters Chrome passes to external handlers.
///
/// Windows pastes the URL into the handler's command line, so a raw quote or space would end the
/// URL argument and let a page add its own. A `%` that starts no escape is escaped too, which
/// keeps `%NAME%` from reading as an environment variable.
fn escape_for_handler(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut out = String::with_capacity(url.len());
    for (i, &b) in bytes.iter().enumerate() {
        let keep = match b {
            b'%' => bytes
                .get(i + 1..i + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)),
            _ => b.is_ascii_alphanumeric() || b"-_.!~*'();/?:@&=+$,#[]".contains(&b),
        };
        if keep {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A validated external protocol URL and its normalized lowercase scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedUrl {
    pub url: String,
    pub scheme: String,
}

/// Validates `raw_url` before prompting or handing it to the OS protocol handler.
///
/// Rejects empty strings, ASCII control characters, malformed schemes, unparseable URLs,
/// and all schemes listed in [`BLOCKED_SCHEMES`]. The returned URL is escaped for the
/// handler's command line; validating it again leaves it unchanged.
pub fn validate_external_url(raw_url: &str) -> Result<ValidatedUrl, Refused> {
    if raw_url.is_empty() {
        return Err(Refused::Invalid("empty url"));
    }
    if raw_url.bytes().any(|b| b <= 0x1F || b == 0x7F) {
        return Err(Refused::Invalid("control character in url"));
    }
    let Some((raw_scheme, rest)) = raw_url.split_once(':') else {
        return Err(Refused::Invalid("missing scheme"));
    };
    if rest.is_empty() {
        return Err(Refused::Invalid("empty target"));
    }
    let scheme = validate_external_scheme(raw_scheme)?;
    let parsed = url::Url::parse(raw_url).map_err(|_| Refused::Invalid("invalid url"))?;
    if parsed.scheme() != scheme {
        return Err(Refused::Invalid("scheme mismatch"));
    }
    Ok(ValidatedUrl {
        url: escape_for_handler(parsed.as_str()),
        scheme,
    })
}

/// Cleans a friendly OS handler name for display, falling back to `None` when empty or unsafe.
pub fn clean_app_name(raw: &str, scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .get(..4)
        .filter(|p| p.eq_ignore_ascii_case("url:"))
        .map_or(trimmed, |_| trimmed[4..].trim());
    let stripped = stripped
        .len()
        .checked_sub(" protocol".len())
        .filter(|&i| {
            stripped.is_char_boundary(i) && stripped[i..].eq_ignore_ascii_case(" protocol")
        })
        .map_or(stripped, |i| stripped[..i].trim());
    if stripped.is_empty() || stripped.bytes().any(|b| b <= 0x1F || b == 0x7F) || stripped == scheme
    {
        return None;
    }
    Some(stripped.to_string())
}

/// A pending external protocol confirmation for one tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPrompt {
    /// Never reused, so an answer reaches only the prompt it was given to.
    pub id: u64,
    pub url: String,
    pub scheme: String,
    /// The `http`/`https` origin that started the request, if it has one.
    /// Only requests with an origin can be persisted via "Always allow".
    pub origin: Option<String>,
    /// Friendly OS handler app name when available, otherwise `scheme`.
    pub app_label: String,
}

impl PendingPrompt {
    pub fn new(link: ValidatedUrl, origin: Option<String>, app_label: String) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            url: link.url,
            scheme: link.scheme,
            origin,
            app_label,
        }
    }

    /// Takes the prompt out of `slot` only if `id` is the one waiting there.
    pub fn take(slot: &mut Option<Self>, id: u64) -> Option<Self> {
        slot.take_if(|prompt| prompt.id == id)
    }

    pub fn headline(&self) -> String {
        match &self.origin {
            Some(origin) => format!("Open {} link from {}?", self.app_label, site_label(origin)),
            None => format!("Open {} link?", self.app_label),
        }
    }
}

/// Saved `(origin, scheme)` pairs allowed to launch without prompting.
///
/// Ordinary tabs persist to `external-protocols.json`; private tabs use [`Allowlist::in_memory`]
/// so choices are forgotten when Tachyon closes and never written to disk.
#[derive(Debug, Default)]
pub struct Allowlist {
    sites: BTreeMap<String, BTreeSet<String>>,
    path: Option<PathBuf>,
    dirty: bool,
}

impl Allowlist {
    pub fn load(path: &Path) -> Self {
        let raw = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, Vec<String>>>(&bytes).ok())
            .unwrap_or_default();
        let mut sites: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (origin, schemes) in raw {
            if origin_of(&origin).as_deref() != Some(origin.as_str()) {
                continue;
            }
            let valid: BTreeSet<String> = schemes
                .into_iter()
                .filter_map(|s| validate_external_scheme(&s).ok())
                .collect();
            if !valid.is_empty() {
                sites.insert(origin, valid);
            }
        }
        Self {
            sites,
            path: Some(path.to_path_buf()),
            dirty: false,
        }
    }

    /// For private tabs: kept only in memory and never saved to disk.
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn allows(&self, origin: &str, scheme: &str) -> bool {
        let Ok(scheme) = validate_external_scheme(scheme) else {
            return false;
        };
        self.sites
            .get(origin)
            .is_some_and(|schemes| schemes.contains(&scheme))
    }

    /// Adds `(origin, scheme)` when both are valid. Returns true if the set changed.
    pub fn allow(&mut self, origin: &str, scheme: &str) -> bool {
        if origin_of(origin).as_deref() != Some(origin) {
            return false;
        }
        let Ok(scheme) = validate_external_scheme(scheme) else {
            return false;
        };
        let changed = self
            .sites
            .entry(origin.to_string())
            .or_default()
            .insert(scheme);
        self.dirty |= changed;
        changed
    }

    /// Removes `(origin, scheme)`. Returns true if it was present.
    pub fn remove(&mut self, origin: &str, scheme: &str) -> bool {
        let scheme = scheme.to_ascii_lowercase();
        let Some(schemes) = self.sites.get_mut(origin) else {
            return false;
        };
        let removed = schemes.remove(&scheme);
        if schemes.is_empty() {
            self.sites.remove(origin);
        }
        self.dirty |= removed;
        removed
    }

    /// Removes every saved `(origin, scheme)` entry. Returns true if anything was cleared.
    pub fn clear_all(&mut self) -> bool {
        if self.sites.is_empty() {
            return false;
        }
        self.sites.clear();
        self.dirty = true;
        true
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.sites.iter().flat_map(|(origin, schemes)| {
            schemes
                .iter()
                .map(move |scheme| (origin.as_str(), scheme.as_str()))
        })
    }

    pub fn save_if_dirty(&mut self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(&self.sites).map_err(std::io::Error::other)?;
        crate::paths::write_atomic(path, &bytes)?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_schemes_the_engine_cannot_load_leave_the_browser() {
        for url in [
            "discord://invite/abc",
            "mailto:user@example.com",
            "MS-MSDT:/id x",
            "tachyon://settings",
        ] {
            assert!(leaves_browser(url), "{url}");
        }
        for url in [
            "",
            "no scheme",
            "/a:b",
            "http://example.com",
            "HTTPS://example.com",
            "file:///C:/a.html",
            "about:blank",
            "data:text/html,hi",
            "chrome-extension://abc/x.html",
        ] {
            assert!(!leaves_browser(url), "{url}");
        }
    }

    #[test]
    fn a_link_cannot_add_arguments_to_the_app_it_opens() {
        for (raw, safe) in [
            (r#"scheme:foo" --flag"#, "scheme:foo%22%20--flag"),
            (r#"scheme://host/a" "b"#, "scheme://host/a%22%20%22b"),
            (
                r#"scheme:foo?q=" --flag#" x"#,
                "scheme:foo?q=%22%20--flag#%22%20x",
            ),
            (
                r"scheme:a\b`c^d|e<f>g{h}",
                "scheme:a%5Cb%60c%5Ed%7Ce%3Cf%3Eg%7Bh%7D",
            ),
            ("scheme:%PATH%", "scheme:%25PATH%25"),
            ("scheme:a%20b%", "scheme:a%20b%25"),
            ("scheme:caf\u{e9}\u{a0}x", "scheme:caf%C3%A9%C2%A0x"),
            (
                "magnet:?xt=urn:btih:01&dn=a+b",
                "magnet:?xt=urn:btih:01&dn=a+b",
            ),
            (
                "ms-word:ofe|u|https://a.example/b.docx",
                "ms-word:ofe%7Cu%7Chttps://a.example/b.docx",
            ),
        ] {
            let link = validate_external_url(raw).unwrap();
            assert_eq!(link.url, safe, "{raw}");
            assert_eq!(validate_external_url(&link.url).unwrap(), link, "{raw}");
        }
    }

    #[test]
    fn an_answer_reaches_only_the_prompt_it_was_given_to() {
        let prompt = |url| {
            let link = validate_external_url(url).unwrap();
            let label = link.scheme.clone();
            PendingPrompt::new(link, None, label)
        };
        let first = prompt("discord://invite/abc");
        let second = prompt("steam://run/1");
        assert!(second.id > first.id);
        let mut slot = Some(second.clone());
        assert_eq!(PendingPrompt::take(&mut slot, first.id), None);
        assert_eq!(slot.as_ref(), Some(&second));
        assert_eq!(PendingPrompt::take(&mut slot, second.id), Some(second));
        assert_eq!(slot, None);
    }

    #[test]
    fn a_refused_link_names_its_scheme_and_site() {
        let refused = validate_external_url("search-ms:query=x").unwrap_err();
        assert_eq!(refused, Refused::Blocked("search-ms".into()));
        let text = refused.notice(Some("https://example.com"));
        assert!(text.contains("search-ms") && text.contains("example.com"));
    }

    #[test]
    fn scheme_validation_allows_external_apps_and_blocks_unsafe_schemes() {
        for (input, expected_scheme) in [
            ("discord://invite/abc", "discord"),
            ("DISCORD://invite/abc", "discord"),
            ("steam://rungameid/440", "steam"),
            ("vscode://file/C:/repo/src/main.rs", "vscode"),
            ("zoommtg://zoom.us/join?confno=123", "zoommtg"),
            (
                "roblox-player:1+launchmode:play+gameinfo:abc",
                "roblox-player",
            ),
            ("spotify:track:1234", "spotify"),
            ("mailto:user@example.com?subject=Hello", "mailto"),
            ("tel:+15551234567", "tel"),
            ("magnet:?xt=urn:btih:0123456789abcdef", "magnet"),
            ("ms-word:ofe|u|https://example.com/a.docx", "ms-word"),
            ("ms-excel:ofe|u|https://example.com/a.xlsx", "ms-excel"),
            ("odopen://sync?siteId=1", "odopen"),
            ("ms-windows-store://pdp?productid=1", "ms-windows-store"),
            ("ms-settings:defaultapps", "ms-settings"),
            ("sftp://example.com/a", "sftp"),
            ("vnc://example.com", "vnc"),
            ("rdp://example.com", "rdp"),
            ("ftp://example.com/a", "ftp"),
        ] {
            let validated = validate_external_url(input).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(validated.scheme, expected_scheme, "{input}");
        }

        for rejected in [
            "",
            "   ",
            "discord",
            "discord:",
            "://invite/abc",
            "1bad://x",
            "bad_scheme://x",
            "http://example.com",
            "https://example.com",
            "ws://example.com",
            "wss://example.com",
            "file:///C:/Windows/System32/cmd.exe",
            "filesystem:https://example.com/temporary/a",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:https://example.com/123",
            "about:blank",
            "chrome://settings",
            "chrome-extension://abcdef/index.html",
            "devtools://devtools/bundled/inspector.html",
            "tachyon://settings",
            "view-source:https://example.com",
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:displayname=x&crumb=y",
            "ms-cxh://nth",
            "ms-cxh-full://nth",
            "ms-appinstaller:?source=https://evil.example/a.msix",
            "ms-officecmd:ofv|u|https://evil.example/a.docx",
            "vbscript:msgbox(1)",
            "shell:Desktop",
            "smb://evil.example/share",
            "discord://invite/abc\r\nX-Test: 1",
            "discord://invite/abc\0def",
            "discord://invite/abc\tdef",
            "discord://invite/abc\ndef",
        ] {
            assert!(
                validate_external_url(rejected).is_err(),
                "should reject {rejected:?}"
            );
        }
    }

    #[test]
    fn allowlist_matches_exact_origin_and_scheme_and_persists_valid_entries() {
        let dir = std::env::temp_dir().join(format!("tachyon-protocol-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("external-protocols.json");
        let _ = std::fs::remove_file(&path);

        let mut list = Allowlist::load(&path);
        assert!(list.allow("https://example.com", "DISCORD"));
        assert!(!list.allow("https://example.com", "discord"));
        assert!(list.allow("https://example.com", "steam"));
        assert!(!list.allow("https://example.com", "file"));
        assert!(!list.allow("file:///C:/a.html", "discord"));
        assert!(!list.allow("https://example.com/path", "discord"));
        list.save_if_dirty().unwrap();

        let mut loaded = Allowlist::load(&path);
        assert!(loaded.allows("https://example.com", "discord"));
        assert!(loaded.allows("https://example.com", "DISCORD"));
        assert!(loaded.allows("https://example.com", "steam"));
        assert!(!loaded.allows("https://example.com", "vscode"));
        assert!(!loaded.allows("https://other.com", "discord"));
        assert!(!loaded.allows("http://example.com", "discord"));
        assert!(!loaded.allows("https://example.com:8443", "discord"));

        assert!(loaded.remove("https://example.com", "discord"));
        assert!(!loaded.allows("https://example.com", "discord"));
        assert!(loaded.allows("https://example.com", "steam"));
        loaded.save_if_dirty().unwrap();

        let mut reloaded = Allowlist::load(&path);
        assert_eq!(
            reloaded.iter().collect::<Vec<_>>(),
            vec![("https://example.com", "steam")]
        );
        assert!(reloaded.clear_all());
        assert!(!reloaded.clear_all());
        reloaded.save_if_dirty().unwrap();
        assert!(Allowlist::load(&path).iter().next().is_none());

        // Hand-edited files keep only canonical web origins and safe schemes.
        std::fs::write(
            &path,
            r#"{
                "https://ok.example": ["Discord", "ms-msdt", "file", "steam"],
                "https://bad.example/path": ["discord"],
                "file:///C:/a.html": ["discord"]
            }"#,
        )
        .unwrap();
        assert_eq!(
            Allowlist::load(&path).iter().collect::<Vec<_>>(),
            vec![
                ("https://ok.example", "discord"),
                ("https://ok.example", "steam"),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_allowlist_stays_in_memory_only() {
        let mut ordinary = Allowlist::in_memory();
        let mut private = Allowlist::in_memory();
        assert!(private.allow("https://example.com", "discord"));
        private.save_if_dirty().unwrap();
        assert!(private.allows("https://example.com", "discord"));
        assert!(!ordinary.allows("https://example.com", "discord"));
        assert!(ordinary.allow("https://example.com", "steam"));
        assert!(!private.allows("https://example.com", "steam"));
    }

    #[test]
    fn app_name_cleanup_and_prompt_headline() {
        assert_eq!(
            clean_app_name("URL:Discord Protocol", "discord").as_deref(),
            Some("Discord")
        );
        assert_eq!(
            clean_app_name("Visual Studio Code", "vscode").as_deref(),
            Some("Visual Studio Code")
        );
        assert_eq!(clean_app_name("discord", "discord"), None);
        assert_eq!(clean_app_name("URL:discord", "discord"), None);
        assert_eq!(clean_app_name("bad\nname", "discord"), None);
        assert_eq!(clean_app_name("   ", "discord"), None);

        let with_origin = PendingPrompt {
            id: 1,
            url: "discord://invite/abc".into(),
            scheme: "discord".into(),
            origin: Some("https://example.com".into()),
            app_label: "discord".into(),
        };
        assert_eq!(
            with_origin.headline(),
            "Open discord link from example.com?"
        );

        let with_app = PendingPrompt {
            app_label: "Discord".into(),
            ..with_origin.clone()
        };
        assert_eq!(with_app.headline(), "Open Discord link from example.com?");

        let no_origin = PendingPrompt {
            origin: None,
            ..with_origin
        };
        assert_eq!(no_origin.headline(), "Open discord link?");
    }
}
