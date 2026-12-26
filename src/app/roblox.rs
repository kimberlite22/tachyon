//! Same-tab account switching. The browser owns the picker and the list of profile IDs.
//! The site can supply a display label but cannot see the list or request a switch.
use super::notices::Topic;
use super::*;
use serde::{Deserialize, Serialize};

const HOME: &str = "https://www.roblox.com/home";
const LOGIN: &str = "https://www.roblox.com/login";

fn is_roblox(url: &str) -> bool {
    url.starts_with("https://www.roblox.com/") || url.starts_with("https://roblox.com/")
}

// Saved sessions also work on Roblox subdomains such as Creator Hub.
fn roblox_site(url: &str) -> bool {
    url.starts_with("https://")
        && url::Url::parse(url).is_ok_and(|u| {
            u.username().is_empty()
                && u.password().is_none()
                && u.host_str()
                    .is_some_and(|host| host == "roblox.com" || host.ends_with(".roblox.com"))
        })
}

impl Tab {
    pub(super) fn has_account_picker(&self) -> bool {
        !self.private && !self.agent && (self.roblox_profile != 0 || is_roblox(&self.url))
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Account {
    id: u64,
    name: String,
}

pub(super) struct Accounts {
    path: PathBuf,
    entries: Result<Vec<Account>, String>,
    default_name: String,
}

impl Accounts {
    pub(super) fn load(path: PathBuf) -> Self {
        let entries = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Vec<Account>>(&bytes)
                .map_err(|e| format!("Cannot read Roblox accounts. {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("Cannot open Roblox accounts. {e}")),
        };
        Self {
            path,
            entries,
            default_name: String::new(),
        }
    }

    fn entries(&self) -> Result<&[Account], String> {
        self.entries.as_deref().map_err(Clone::clone)
    }

    pub(super) fn check_account(&self, id: u64) -> Result<(), String> {
        if id != 0 && !self.entries()?.iter().any(|a| a.id == id) {
            return Err("Account removed. Reopen the list.".into());
        }
        Ok(())
    }

    fn save(&mut self, entries: Vec<Account>) -> Result<(), String> {
        let bytes = serde_json::to_vec(&entries).map_err(|e| e.to_string())?;
        crate::paths::write_atomic(&self.path, &bytes)
            .map_err(|e| format!("Cannot save Roblox accounts. {e}"))?;
        self.entries = Ok(entries);
        Ok(())
    }

    fn add(&mut self) -> Result<u64, String> {
        let mut entries = self.entries()?.to_vec();
        // An old profile must never be reassigned, even if the list was lost or restored.
        let mut bytes = [0; 8];
        getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
        let id = u64::from_le_bytes(bytes);
        if id == 0 || entries.iter().any(|a| a.id == id) {
            return Err("Could not allocate a new profile. Try again.".into());
        }
        entries.push(Account {
            id,
            name: String::new(),
        });
        self.save(entries)?;
        Ok(id)
    }

    fn label(&mut self, id: u64, name: String) -> Result<(), String> {
        if id == 0 {
            self.default_name = name;
        } else if self.entries()?.iter().any(|a| a.id == id && a.name != name) {
            let mut entries = self.entries()?.to_vec();
            if let Some(entry) = entries.iter_mut().find(|a| a.id == id) {
                entry.name = name;
            }
            self.save(entries)?;
        }
        Ok(())
    }

    fn labels(&self) -> Result<impl Iterator<Item = (u64, String)> + '_, String> {
        let names = std::iter::once((0, self.default_name.as_str()))
            .chain(self.entries()?.iter().map(|a| (a.id, a.name.as_str())));
        Ok(names.enumerate().map(|(index, (id, name))| {
            let label = if valid_name(name) {
                format!("@{name}")
            } else if index == 0 {
                "Default account".into()
            } else {
                format!("Account {}", index + 1)
            };
            (id, label)
        }))
    }

    fn has_saved_accounts(&self) -> bool {
        self.entries()
            .is_ok_and(|entries| !entries.is_empty() || !self.default_name.is_empty())
    }

    pub(super) fn add_status(&self, status: &mut serde_json::Value) {
        match self.labels() {
            Ok(labels) => {
                status["roblox_accounts"] = if self.has_saved_accounts() {
                    labels
                        .map(|(_, label)| serde_json::Value::String(label))
                        .collect()
                } else {
                    serde_json::json!([])
                };
            }
            Err(error) => status["roblox_accounts_error"] = error.into(),
        }
    }

    pub(super) fn agent_profile(
        &self,
        account: Option<&str>,
        url: &str,
        private: bool,
    ) -> Result<u64, String> {
        let Some(label) = account else { return Ok(0) };
        if private {
            return Err(
                "Saved accounts use persistent cookies. Omit private or omit account.".into(),
            );
        }
        if !roblox_site(url) {
            return Err("Use account with an HTTPS Roblox URL or omit account.".into());
        }
        let mut matches = self
            .labels()?
            .filter(|(_, name)| name.eq_ignore_ascii_case(label.trim()));
        let (id, _) = matches
            .next()
            .ok_or("Unknown Roblox account. Check browser_status for saved labels.")?;
        if matches.next().is_some() {
            return Err(
                "Multiple Roblox profiles have this label. Check the browser account picker."
                    .into(),
            );
        }
        Ok(id)
    }

    pub(super) fn prompt_available(&self, url: &str) -> bool {
        self.has_saved_accounts() && roblox_site(url)
    }

    fn rows(&self, active: u64, search: &str) -> Result<Vec<RobloxAccount>, String> {
        let query = search.trim().to_ascii_lowercase();
        let mut rows = Vec::new();
        for (id, label) in self.labels()? {
            if label.to_ascii_lowercase().contains(&query) {
                rows.push(RobloxAccount {
                    key: id.to_string().into(),
                    label: label.into(),
                    current: active == id,
                });
            }
        }
        Ok(rows)
    }
}

#[derive(Debug)]
pub enum Action {
    Open,
    Close,
    Search,
    Add,
    Switch(String),
    Remove(String),
}

pub(super) fn wire(ui: &AppWindow, send: impl Fn(UiEvent) + Copy + 'static) {
    ui.on_open_accounts(move || send(UiEvent::Roblox(Action::Open)));
    ui.on_close_accounts(move || send(UiEvent::Roblox(Action::Close)));
    ui.on_search_accounts(move || send(UiEvent::Roblox(Action::Search)));
    ui.on_add_account(move || send(UiEvent::Roblox(Action::Add)));
    ui.on_switch_account(move |key| send(UiEvent::Roblox(Action::Switch(key.into()))));
    ui.on_remove_account(move |key| send(UiEvent::Roblox(Action::Remove(key.into()))));
}

impl App {
    pub(super) fn read_roblox_name(&self, idx: usize) {
        let tab = &self.tabs[idx];
        if !tab.has_account_picker() || !is_roblox(&tab.url) {
            return;
        }
        let Some(view) = &tab.view else { return };
        let id = tab.id;
        // Check the actual document too. The address bar can already point at the next page.
        view.execute_script(r#"(() => {
            if (location.origin !== "https://www.roblox.com" && location.origin !== "https://roblox.com") return null;
            return document.querySelector('meta[name="user-data"]')?.getAttribute("data-name") || null;
        })()"#, move |result| {
            if let Some(name) = result.ok().and_then(|json| serde_json::from_str::<String>(&json).ok()) {
                post(Event::RobloxName(id, name));
            }
        });
    }

    pub(super) fn remember_roblox_name(&mut self, id: TabId, name: String) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if !tab.has_account_picker() || !is_roblox(&tab.url) || !valid_name(&name) {
            return;
        }
        if let Err(e) = self.roblox.label(tab.roblox_profile, name) {
            self.show_notice(Topic::Roblox, e, None);
        } else if self.ui.get_accounts_open() {
            self.roblox_action(Action::Search);
        }
    }

    fn list_accounts(&self) -> Result<(), String> {
        let rows = self.roblox.rows(
            self.tabs[self.active].roblox_profile,
            &self.ui.get_account_query(),
        )?;
        self.ui.set_account_rows(ModelRc::new(VecModel::from(rows)));
        Ok(())
    }

    pub(super) fn roblox_action(&mut self, action: Action) {
        if let Err(message) = self.try_roblox_action(action) {
            self.ui.set_account_error(message.into());
        }
    }

    fn try_roblox_action(&mut self, action: Action) -> Result<(), String> {
        let Some(tab) = self.tabs.get(self.active) else {
            return Ok(());
        };
        let current = tab.roblox_profile;
        if matches!(action, Action::Open) && tab.has_account_picker() {
            self.set_suggestions_open(false);
            self.ui.set_account_query(SharedString::new());
            self.ui.set_account_error(SharedString::new());
            self.ui.set_account_rows(ModelRc::default());
            self.ui.set_accounts_open(true);
            self.layout_views();
            if let Some(hwnd) = self.hwnd {
                win::focus_main_window(hwnd);
            }
            self.ui.invoke_focus_account_search();
            self.read_roblox_name(self.active);
            return self.list_accounts();
        }
        if !self.ui.get_accounts_open() {
            return Ok(());
        }
        if matches!(action, Action::Close) || !tab.has_account_picker() {
            self.ui.set_accounts_open(false);
            self.layout_views();
            self.with_active_view(WebView::focus);
            return Ok(());
        }
        self.ui.set_account_error(SharedString::new());
        match action {
            Action::Search => return self.list_accounts(),
            Action::Add => {
                let id = self.roblox.add()?;
                self.switch_roblox(id, LOGIN);
            }
            Action::Switch(key) => {
                let id = key.parse::<u64>().map_err(|_| "Unknown account")?;
                self.roblox.check_account(id)?;
                if id == current && is_roblox(&tab.url) {
                    return self.try_roblox_action(Action::Close);
                }
                self.switch_roblox(id, HOME);
            }
            Action::Remove(key) if current != 0 && key == current.to_string() => {
                if self
                    .all_tabs()
                    .any(|other| other.id != tab.id && other.roblox_profile == current)
                {
                    return Err("Close the other tabs using this account first.".into());
                }
                let mut entries = self.roblox.entries()?.to_vec();
                entries.retain(|a| a.id != current);
                tab.view
                    .as_ref()
                    .ok_or("Wait for the page to load.")?
                    .remove_account_profile(&self.paths.webview_data(), current)?;
                self.closed.retain(|(t, _)| t.roblox_profile != current);
                self.switch_roblox(0, HOME);
                match self.roblox.save(entries) {
                    Ok(()) => self.show_notice(
                        Topic::Roblox,
                        "Account removed. Its site data will be deleted when Tachyon closes.",
                        None,
                    ),
                    Err(e) => self.show_notice(Topic::Roblox, e, None),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn switch_roblox(&mut self, profile: u64, url: &str) {
        // Keep the slot and its pin, but retire the old event target. Queued callbacks,
        // back history and popups from the old login cannot follow a switch.
        let tab = &mut self.tabs[self.active];
        self.devtools_tabs.remove(&tab.id);
        let mut next = Tab::new(self.next_id, url.into(), "Roblox".into());
        self.next_id += 1;
        next.pinned = tab.pinned;
        next.muted = tab.muted;
        next.agent = tab.agent;
        next.group.clone_from(&tab.group);
        next.work = tab.work.popup();
        next.roblox_profile = profile;
        *tab = next;
        self.activate(self.active);
    }
}

fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_sees_picker_labels_only_and_selects_the_matching_profile() {
        let mut accounts = Accounts {
            path: PathBuf::new(),
            entries: Ok(Vec::new()),
            default_name: String::new(),
        };
        let mut status = json!({});
        accounts.add_status(&mut status);
        assert_eq!(status, json!({"roblox_accounts":[]}));
        assert!(!accounts.prompt_available(LOGIN));
        accounts.entries = Ok(serde_json::from_value(json!([
            {"id":89123, "name":"Test_42", "password":"ignored", "cookie":"ignored"},
            {"id":45678, "name":""}
        ]))
        .unwrap());
        accounts.add_status(&mut status);
        assert_eq!(
            status,
            json!({"roblox_accounts":["Default account", "@Test_42", "Account 3"]})
        );
        let rows = accounts.rows(0, "").unwrap();
        for (i, row) in rows.iter().enumerate() {
            let label = status["roblox_accounts"][i].as_str().unwrap();
            assert_eq!(label, row.label.as_str());
            assert_eq!(
                accounts
                    .agent_profile(Some(label), HOME, false)
                    .unwrap()
                    .to_string(),
                row.key.as_str()
            );
        }
        assert!(accounts.prompt_available(LOGIN));
        let creator = "https://create.roblox.com/dashboard";
        assert_eq!(
            accounts.agent_profile(Some(" @test_42 "), creator, false),
            Ok(89123)
        );
        for url in [
            "http://www.roblox.com/",
            "https://roblox.com.test/",
            "https://roblox.com@test.invalid/",
            "https://notroblox.com/",
        ] {
            assert!(!accounts.prompt_available(url));
            assert!(accounts
                .agent_profile(Some("@Test_42"), url, false)
                .is_err());
            assert_eq!(accounts.agent_profile(None, url, true), Ok(0));
        }
        assert!(accounts
            .agent_profile(Some("@Test_42"), HOME, true)
            .is_err());
        for invalid in ["", "@Test", "89123", "missing"] {
            assert!(accounts.agent_profile(Some(invalid), HOME, false).is_err());
        }
        accounts.default_name = "test_42".into();
        assert!(accounts
            .agent_profile(Some("@Test_42"), HOME, false)
            .is_err());
        accounts.entries = Err("unavailable".into());
        let mut status = json!({});
        accounts.add_status(&mut status);
        assert_eq!(status, json!({"roblox_accounts_error":"unavailable"}));
        assert!(accounts
            .agent_profile(Some("@Test_42"), HOME, false)
            .is_err());
    }

    #[test]
    fn picker_is_scoped_to_roblox_and_its_profiles() {
        let mut tab = Tab::new(1, HOME.into(), String::new());
        assert!(tab.has_account_picker());
        for url in [
            "http://www.roblox.com/",
            "https://www.roblox.com.fake.test/",
            "https://www.roblox.com@fake.test/",
            "https://fake.test/https://www.roblox.com/",
        ] {
            tab.url = url.into();
            assert!(!tab.has_account_picker());
        }
        tab.roblox_profile = 20;
        assert!(tab.has_account_picker());
        tab.private = true;
        assert!(!tab.has_account_picker());
        tab.private = false;
        tab.agent = true;
        assert!(!tab.has_account_picker());
        assert!(valid_name("Woodland_1"));
        assert!(!valid_name("Alice\nCurrent"));
        assert!(!valid_name(&"a".repeat(80)));
    }

    #[test]
    fn one_searchable_list_survives_restart_beyond_a_hundred_logins() {
        let path =
            std::env::temp_dir().join(format!("tachyon-accounts-{}.json", std::process::id()));
        let mut accounts = Accounts::load(path.clone());
        accounts
            .save(
                (1..=125)
                    .map(|id| Account {
                        id,
                        name: format!("Player{id}"),
                    })
                    .collect(),
            )
            .unwrap();
        let id = accounts.add().unwrap();
        assert!(id > 125);
        accounts.label(id, "Orchard_2".into()).unwrap();
        let restored = Accounts::load(path.clone());
        let rows = restored.rows(id, "").unwrap();
        assert_eq!(rows.len(), 127);
        assert_eq!(rows.iter().filter(|row| row.current).count(), 1);
        let filtered = restored.rows(id, " ORCHard ").unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].key.as_str(), id.to_string());
        assert!(filtered[0].current);
        assert!(restored.rows(0, "missing").unwrap().is_empty());
        std::fs::write(&path, "broken").unwrap();
        assert!(Accounts::load(path.clone()).add().is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
        std::fs::remove_file(path).unwrap();
    }
}
