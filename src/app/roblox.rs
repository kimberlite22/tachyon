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

    fn rows(&self, active: u64, search: &str) -> Result<Vec<RobloxAccount>, String> {
        let query = search.trim().to_ascii_lowercase();
        let mut rows = Vec::new();
        let mut push = |id: u64, name: &str, fallback: String| {
            let label = if name.is_empty() {
                fallback
            } else {
                format!("@{name}")
            };
            if label.to_ascii_lowercase().contains(&query) {
                rows.push(RobloxAccount {
                    key: id.to_string().into(),
                    label: label.into(),
                    current: active == id,
                });
            }
        };
        push(0, &self.default_name, "Default account".into());
        for (index, account) in self.entries()?.iter().enumerate() {
            push(account.id, &account.name, format!("Account {}", index + 2));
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
        let tab = &mut self.current.tabs[self.current.active];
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
