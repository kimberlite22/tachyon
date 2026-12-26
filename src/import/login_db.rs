//! Host display helper for saved login realms.

/// "github.com" from "https://github.com/": what the passwords page shows and sorts by.
pub fn site_of(realm: &str) -> &str {
    let rest = realm.split_once("://").map_or(realm, |(_, rest)| rest);
    let host = rest.trim_end_matches('/');
    host.strip_prefix("www.").unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_of_strips_scheme_trailing_slash_and_www() {
        assert_eq!(site_of("https://github.com/"), "github.com");
        assert_eq!(site_of("https://www.zeta.com/"), "zeta.com");
        assert_eq!(site_of("http://localhost:3000/"), "localhost:3000");
        assert_eq!(site_of("example.com"), "example.com");
    }

    #[test]
    fn orders_saved_logins_by_displayed_site_then_username() {
        let mut entries = [
            ("https://www.zeta.com/", "zed"),
            ("https://github.com/", "bob"),
            ("https://github.com/", "alice"),
        ];
        entries.sort_by(|a, b| (site_of(a.0), a.1).cmp(&(site_of(b.0), b.1)));
        let listed: Vec<(&str, &str)> = entries
            .iter()
            .map(|(realm, user)| (site_of(realm), *user))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("github.com", "alice"),
                ("github.com", "bob"),
                ("zeta.com", "zed"),
            ]
        );
    }
}
