//! Turns what the user typed into the address bar into a URL to load.

use std::collections::BTreeMap;

/// Returns the URL to navigate to, expanding `!bang` shortcuts when configured.
pub fn to_url_with_bangs(
    input: &str,
    search_url: &str,
    bangs: &BTreeMap<String, String>,
) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('!') {
        let (key, query) = match rest.split_once(char::is_whitespace) {
            Some((k, q)) => (k.to_ascii_lowercase(), q.trim()),
            None => (rest.to_ascii_lowercase(), ""),
        };
        if let Some(template) = bangs.get(&key) {
            if query.is_empty() {
                // Open the site root when only `!yt` is typed with no query.
                if let Some(host) = host_of(template) {
                    return Some(format!("https://{host}/"));
                }
            }
            return Some(template.replace("{}", &encode_query(query)));
        }
    }
    to_url(text, search_url)
}

/// Returns the URL to navigate to, or `None` for empty input.
pub fn to_url(input: &str, search_url: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    // "Open with" and a second launch hand us a file path, and so does pasting one from Explorer.
    if let Some(url) = file_url(text.trim_matches('"')) {
        return Some(url);
    }
    if has_scheme(text) {
        return Some(text.to_string());
    }
    if !text.chars().any(char::is_whitespace) {
        let host = host_part(text);
        if is_local_host(host) {
            return Some(format!("http://{text}"));
        }
        if looks_like_domain(host) {
            return Some(format!("https://{text}"));
        }
    }
    Some(search_url.replace("{}", &encode_query(text)))
}

/// Ctrl+Enter in the address bar, as in Chrome: a bare name becomes `www.name.com`
/// (`google/maps` becomes `www.google.com/maps`). What already names a site, an address with a
/// scheme, a search with spaces and a `!bang` stay as they are.
pub fn with_www_com(input: &str) -> String {
    let text = input.trim();
    if text.starts_with('!') || text.chars().any(char::is_whitespace) || has_scheme(text) {
        return text.to_string();
    }
    let (host, rest) = text.split_at(text.find(['/', '?', '#']).unwrap_or(text.len()));
    let name = host.strip_prefix("www.").unwrap_or(host);
    if name.is_empty() || name.contains(['.', ':', '@', '[']) {
        return text.to_string();
    }
    format!("www.{name}.com{rest}")
}

/// `file:` URL for an absolute Windows path: `C:\dir\a.pdf`, `C:/dir/a.pdf` or `\\server\share\a`.
fn file_url(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let unc = text.starts_with(r"\\");
    if !drive && !unc {
        return None;
    }
    // Only what would end or change the URL is escaped; the engine encodes the rest itself.
    let path: String = text
        .trim_start_matches('\\')
        .chars()
        .map(|c| match c {
            '\\' => "/".to_string(),
            '%' => "%25".to_string(),
            ' ' => "%20".to_string(),
            '#' => "%23".to_string(),
            '?' => "%3F".to_string(),
            c => c.to_string(),
        })
        .collect();
    Some(if unc {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    })
}

fn has_scheme(text: &str) -> bool {
    if text.contains("://") {
        let scheme = &text[..text.find("://").unwrap_or(0)];
        return !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    }
    const SCHEMES: &[&str] = &[
        "about:",
        "data:",
        "file:",
        "mailto:",
        "view-source:",
        "edge:",
        "javascript:",
    ];
    let lower = text.to_ascii_lowercase();
    SCHEMES.iter().any(|s| lower.starts_with(s))
}

/// `host[:port]` part of `example.com:8080/path?q`.
fn host_part(text: &str) -> &str {
    let end = text.find(['/', '?', '#']).unwrap_or(text.len());
    &text[..end]
}

fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host; // IPv6 literal
    }
    match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    }
}

fn is_local_host(host: &str) -> bool {
    let h = strip_port(host).to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost") || is_ipv4(&h) || h.starts_with('[')
}

fn is_ipv4(h: &str) -> bool {
    let parts: Vec<&str> = h.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

fn looks_like_domain(host: &str) -> bool {
    let h = strip_port(host);
    let Some((_, tld)) = h.rsplit_once('.') else {
        return false;
    };
    tld.chars().count() >= 2
        && tld.chars().all(char::is_alphabetic)
        && h.split('.')
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-'))
}

/// Parse the typed prefix once, then borrow matching suffixes directly from saved URLs.
pub struct HostPrefix<'a> {
    scheme: Option<&'a str>,
    host: &'a str,
}

impl<'a> HostPrefix<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        let (scheme, host) = match text.split_once("://") {
            Some((scheme, host)) => (Some(scheme), host),
            None => (None, text),
        };
        // Stick to the ASCII spelling Chromium stores, including punycode for IDNs.
        if host.is_empty()
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        {
            return None;
        }
        Some(Self { scheme, host })
    }

    /// An empty suffix means the user finished a known host. Leave that address alone.
    pub fn suffix<'u>(&self, url: &'u str) -> Option<&'u str> {
        let (scheme, rest) = url.split_once("://")?;
        if !matches!(scheme, "https" | "http")
            || self.scheme.is_some_and(|s| !s.eq_ignore_ascii_case(scheme))
        {
            return None;
        }
        // "w" should find whatsapp.com, not every site that happens to start with www.
        let rest = if self
            .host
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("www."))
        {
            rest
        } else {
            rest.strip_prefix("www.").unwrap_or(rest)
        };
        if !rest.get(..self.host.len())?.eq_ignore_ascii_case(self.host) {
            return None;
        }
        let host = host_part(rest);
        if !host.is_ascii() || !looks_like_domain(host) {
            return None;
        }
        Some(&host[self.host.len()..])
    }
}

/// Percent-encodes a search query (`application/x-www-form-urlencoded` style).
pub fn encode_query(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Borrowed host slice of a URL, preserving original case, without port or credentials.
pub fn host_slice(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = strip_port(authority)
        .trim_start_matches('[')
        .trim_end_matches(']');
    (!host.is_empty()).then_some(host)
}

/// Host name of a URL, lowercased, without port or credentials.
pub fn host_of(url: &str) -> Option<String> {
    host_slice(url).map(str::to_ascii_lowercase)
}

/// The search box's placeholder, naming the engine `search_url` points at.
pub fn search_hint(search_url: &str) -> String {
    const ENGINES: &[(&str, &str)] = &[
        ("google", "Google"),
        ("bing", "Bing"),
        ("duckduckgo", "DuckDuckGo"),
        ("yahoo", "Yahoo"),
        ("ecosia", "Ecosia"),
    ];
    let host = host_of(search_url).unwrap_or_default();
    let name = ENGINES
        .iter()
        .find(|(label, _)| host.split('.').any(|part| part == *label))
        .map(|e| e.1);
    match name {
        Some(name) => format!("Search {name} or enter URL"),
        None => "Search or enter URL".into(),
    }
}

/// How the omnibox shows a URL while it is not being edited: no http(s) scheme (the site icon
/// already tells them apart) and no lone trailing slash, as Chrome and Firefox show it.
pub fn display(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    match rest.strip_suffix('/') {
        Some(host) if !host.contains('/') => host.to_string(),
        _ => rest.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "https://www.google.com/search?q={}";

    fn url(s: &str) -> String {
        to_url(s, S).unwrap()
    }

    #[test]
    fn keeps_full_urls() {
        assert_eq!(url("https://github.com/a/b"), "https://github.com/a/b");
        assert_eq!(url("  http://x.y  "), "http://x.y");
        assert_eq!(url("about:blank"), "about:blank");
        assert_eq!(url("file:///C:/tmp/a.html"), "file:///C:/tmp/a.html");
    }

    #[test]
    fn adds_https_to_domains() {
        assert_eq!(url("github.com"), "https://github.com");
        assert_eq!(
            url("app.clickup.com/123/home"),
            "https://app.clickup.com/123/home"
        );
        assert_eq!(url("claude.ai"), "https://claude.ai");
        assert_eq!(url("example.com:8443/x"), "https://example.com:8443/x");
    }

    #[test]
    fn local_hosts_use_http() {
        assert_eq!(url("localhost:3000"), "http://localhost:3000");
        assert_eq!(url("192.168.1.10/admin"), "http://192.168.1.10/admin");
    }

    #[test]
    fn everything_else_is_a_search() {
        assert_eq!(
            url("rust slint"),
            "https://www.google.com/search?q=rust+slint"
        );
        assert_eq!(url("hello"), "https://www.google.com/search?q=hello");
        assert_eq!(url("1.5"), "https://www.google.com/search?q=1.5");
        assert_eq!(
            url("what is a.b c"),
            "https://www.google.com/search?q=what+is+a.b+c"
        );
    }

    #[test]
    fn windows_paths_open_as_files() {
        assert_eq!(
            url(r"C:\Users\ricky\Downloads\a.pdf"),
            "file:///C:/Users/ricky/Downloads/a.pdf"
        );
        assert_eq!(
            url(r#""D:\report 2026\q#3.pdf""#),
            "file:///D:/report%202026/q%233.pdf"
        );
        assert_eq!(url("C:/tmp/a.html"), "file:///C:/tmp/a.html");
        assert_eq!(url(r"\\nas\share\a.pdf"), "file://nas/share/a.pdf");
        assert_eq!(url("c:"), "https://www.google.com/search?q=c%3A");
        assert_eq!(url("localhost:3000"), "http://localhost:3000");
    }

    #[test]
    fn empty_input() {
        assert_eq!(to_url("   ", S), None);
    }

    #[test]
    fn display_hides_only_the_scheme_and_a_lone_slash() {
        assert_eq!(display("https://github.com/"), "github.com");
        assert_eq!(display("http://example.com/a/"), "example.com/a/");
        assert_eq!(
            display("https://www.google.com/search?q=x"),
            "www.google.com/search?q=x"
        );
        assert_eq!(display("file:///C:/a.html"), "file:///C:/a.html");
        assert_eq!(display(""), "");
    }

    #[test]
    fn search_hint_names_known_engines_only() {
        assert_eq!(search_hint(S), "Search Google or enter URL");
        assert_eq!(
            search_hint("https://www.google.com.tw/search?q={}"),
            "Search Google or enter URL"
        );
        assert_eq!(
            search_hint("https://duckduckgo.com/?q={}"),
            "Search DuckDuckGo or enter URL"
        );
        assert_eq!(
            search_hint("https://notgoogle.example/?q={}"),
            "Search or enter URL"
        );
        assert_eq!(
            search_hint("https://search.internal.corp/?q={}"),
            "Search or enter URL"
        );
    }

    #[test]
    fn ctrl_enter_adds_www_and_com() {
        assert_eq!(with_www_com("google"), "www.google.com");
        assert_eq!(with_www_com(" youtube "), "www.youtube.com");
        assert_eq!(
            with_www_com("google/maps?hl=de"),
            "www.google.com/maps?hl=de"
        );
        assert_eq!(with_www_com("www.github"), "www.github.com");
        // Already a site, an address, a search or a bang: left alone.
        assert_eq!(with_www_com("example.org"), "example.org");
        assert_eq!(with_www_com("localhost:8080"), "localhost:8080");
        assert_eq!(with_www_com("https://news"), "https://news");
        assert_eq!(with_www_com("rust borrow checker"), "rust borrow checker");
        assert_eq!(with_www_com("!yt"), "!yt");
        assert_eq!(with_www_com(""), "");
    }

    #[test]
    fn host_extraction() {
        assert_eq!(
            host_of("https://Ads.Example.com:443/x?y").as_deref(),
            Some("ads.example.com")
        );
        assert_eq!(
            host_of("https://user:pw@example.com/").as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("about:blank"), None);
    }
}
