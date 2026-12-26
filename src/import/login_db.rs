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
    fn autofill_store_orders_imported_logins_by_displayed_site_then_username() {
        let dir = super::super::test_dir("site-of-order");
        let identity = |b: &[u8]| Some(b.to_vec());
        let mut store = crate::autofill::AutofillStore::open_with(
            &dir.join("autofill.json"),
            &dir.join("autofill.key"),
            &identity,
            &identity,
        )
        .unwrap();
        let logins = vec![
            crate::import::ImportedLogin {
                origin: "https://www.zeta.com/login".into(),
                username: "zed".into(),
                password: "z-pw".into(),
            },
            crate::import::ImportedLogin {
                origin: "https://github.com/login".into(),
                username: "bob".into(),
                password: "b-pw".into(),
            },
            crate::import::ImportedLogin {
                origin: "https://github.com/login".into(),
                username: "alice".into(),
                password: "a-pw".into(),
            },
            crate::import::ImportedLogin {
                origin: "https://www.alpha.com/login".into(),
                username: "ann".into(),
                password: "an-pw".into(),
            },
        ];
        assert_eq!(
            store.import_csv_logins(&logins),
            crate::autofill::CsvImport {
                added: logins.len(),
                ..Default::default()
            }
        );
        let listed: Vec<(&str, &str)> = store
            .passwords()
            .iter()
            .map(|p| (p.display_site(), p.username.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("alpha.com", "ann"),
                ("github.com", "alice"),
                ("github.com", "bob"),
                ("zeta.com", "zed"),
            ]
        );
    }
}
