//! Autofill UI, non-focus-stealing page dropdown, save/update prompt bar, and agent MCP handler.

use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Value};
#[cfg(windows)]
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::*;
use crate::autofill::{
    self, AddressInput, AutofillStore, CardInput, EntryKind, PasswordInput, Suggestion, Tier,
};
use crate::mcp::agent::{Identity, APPROVAL_SECONDS, MAX_WAIT_MS};
use crate::mcp::guardrails::{self, AUTOFILL_PROTECTED};
use crate::webview::FillFrames;

#[derive(Clone, Debug)]
struct FocusRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    dpr: f64,
    top: bool,
}

#[derive(Clone, Debug)]
struct PendingIframeFocus {
    seq: u64,
    tab: TabId,
    frame_id: String,
    password_origin: Option<url::Origin>,
    rect: FocusRect,
    suggestions: Vec<Suggestion>,
}

/// What one tab's forms gave the user to act on.
#[derive(Default)]
pub(super) struct TabAutofill {
    prompt: Option<autofill::SavePrompt>,
    /// Tells one offer from the next, so the bar keeps what the user typed until a new one comes.
    prompt_id: i32,
    /// The page the offer came from: it ends when the tab leaves that site.
    prompt_page: String,
    /// The user closed the bar without an answer; the key button still has the offer.
    dismissed: bool,
    /// The page that showed login fields.
    pub login_page: Option<String>,
}

impl TabAutofill {
    fn offer(&mut self, prompt: autofill::SavePrompt, page: &str) {
        // 0 is no offer.
        self.prompt_id = self.prompt_id.wrapping_add(1).max(1);
        self.prompt = Some(prompt);
        self.prompt_page = page.to_string();
        self.dismissed = false;
    }

    /// The offer in the bar.
    pub fn shown(&self) -> Option<&autofill::SavePrompt> {
        self.prompt.as_ref().filter(|_| !self.dismissed)
    }

    /// A captured login not saved yet, in the bar or closed there.
    fn unsaved_login(&self) -> Option<&autofill::SavePrompt> {
        self.prompt.as_ref().filter(|p| p.login().is_some())
    }

    /// The tab went to `url`. An offer stays through its own site's redirects after a login.
    pub fn moved_to(&mut self, url: &str) {
        if self.prompt.is_some() && autofill::site_match_score(url, &self.prompt_page) == 0 {
            self.prompt = None;
        }
        let page = |url: &str| url.split(['?', '#']).next().map(str::to_string);
        if self
            .login_page
            .as_deref()
            .is_some_and(|p| page(p) != page(url))
        {
            self.login_page = None;
        }
    }
}

/// The dropdown row that makes up a password instead of filling a saved one.
const GENERATE: &str = "generate";

/// The key menu's lines besides the logins: fill is a login's index, copy is `COPY` more.
const COPY: i32 = 1_000_000;
const REOPEN_PROMPT: i32 = -2;
const MANAGE: i32 = -3;

/// The key menu: a captured login waiting to be saved, the logins saved for this site to fill or
/// copy, and the passwords page.
pub(super) fn passwords_menu_lines(
    site: &str,
    logins: &[Suggestion],
    unsaved: Option<&autofill::SavePrompt>,
) -> Vec<menu::Line> {
    let mut entries = Vec::new();
    if let Some(prompt) = unsaved {
        let name = prompt.login().map_or("", |(name, _)| name);
        let label = match name {
            "" => format!("{} password", prompt.primary_label()),
            name => format!("{} password for {name}", prompt.primary_label()),
        };
        entries.push(menu::line(REOPEN_PROMPT, &label, "", ""));
        entries.push(menu::gap());
    }
    if logins.is_empty() {
        let mut none = menu::line(-1, &format!("No passwords saved for {site}"), "", "");
        none.enabled = false;
        entries.push(none);
    }
    // The same name on two of the site's hosts needs its host to be told apart.
    let name = |login: &Suggestion| {
        let twice = logins.iter().filter(|l| l.title == login.title).count() > 1;
        if twice {
            format!("{} on {}", login.title, login.subtitle)
        } else {
            login.title.clone()
        }
    };
    for (i, login) in logins.iter().enumerate() {
        entries.push(menu::line(
            i as i32,
            &format!("Fill {}", name(login)),
            "",
            "",
        ));
    }
    let mut lines = menu::Line::flat(entries);
    match logins {
        [] => {}
        [_] => lines.extend(menu::Line::flat(vec![menu::line(
            COPY,
            "Copy password",
            "",
            "",
        )])),
        _ => {
            let mut copy = menu::line(-1, "Copy password", "", "");
            copy.submenu = true;
            let names = logins
                .iter()
                .enumerate()
                .map(|(i, login)| menu::line(COPY + i as i32, &name(login), "", ""))
                .collect();
            lines.push(menu::Line {
                entry: copy,
                sub: menu::Line::flat(names),
            });
        }
    }
    lines.extend(menu::Line::flat(vec![
        menu::gap(),
        menu::line(MANAGE, "Manage passwords", "", ""),
    ]));
    lines
}

struct PendingAgentFill {
    entry_id: String,
    kind: &'static str,
    tier: Tier,
    wait_ms: u64,
    expected: usize,
    received: usize,
    filled: BTreeSet<String>,
    answer: McpAnswer,
    _timeout: Timer,
}

#[derive(Default)]
pub(super) struct AutofillState {
    pub store: Option<AutofillStore>,
    pub load_error: Option<String>,
    pub active_tab: i32,
    pub query: String,
    pub revealed: BTreeSet<String>,
    popup: Option<AutofillPopup>,
    popup_model: Rc<VecModel<AutofillSuggestion>>,
    popup_owner: Option<NativeWindow>,
    popup_tab: Option<TabId>,
    popup_frame: String,
    popup_password_origin: Option<url::Origin>,
    popup_anchor: Bounds,
    popup_suggestions: Vec<Suggestion>,
    /// The longest password the new password field takes; 0 for any.
    popup_max_length: usize,
    iframe_seq: u64,
    pending_iframe: Option<PendingIframeFocus>,
    fill_seq: u64,
    pending_fills: HashMap<u64, PendingAgentFill>,
    /// A fill from the key menu: its request and the frames that have not answered yet.
    menu_fill: Option<(u64, usize)>,
    /// Whether the last page asked about has a saved login, until the store changes: the toolbar
    /// asks on every refresh.
    saved_here: RefCell<Option<(String, bool)>>,
}

fn parse_rect(v: &Value) -> Option<FocusRect> {
    Some(FocusRect {
        x: v.get("x")?.as_f64()?,
        y: v.get("y")?.as_f64()?,
        w: v.get("w")?.as_f64()?,
        h: v.get("h")?.as_f64()?,
        dpr: v.get("dpr").and_then(Value::as_f64).unwrap_or(1.0).max(0.5),
        top: v.get("top").and_then(Value::as_bool).unwrap_or(true),
    })
}

fn parse_kind(s: &str) -> Option<EntryKind> {
    match s.trim().to_ascii_lowercase().as_str() {
        "password" | "passwords" | "login" | "logins" => Some(EntryKind::Password),
        "card" | "cards" | "payment" | "payments" => Some(EntryKind::Card),
        "address" | "addresses" => Some(EntryKind::Address),
        _ => None,
    }
}

fn place_popup(popup: &AutofillPopup, anchor: Bounds, scale: f32) {
    let w = (popup.get_natural_width() * scale).round() as i32;
    let h = (popup.get_natural_height() * scale).round() as i32;
    let work = win::work_area_at((anchor.left, anchor.bottom));
    let x = anchor
        .left
        .clamp(work.left, (work.right - w).max(work.left));
    let below = anchor.bottom + 2;
    let y = if below + h <= work.bottom {
        below
    } else if anchor.top - 2 - h >= work.top {
        anchor.top - 2 - h
    } else {
        (work.bottom - h).max(work.top)
    };
    popup
        .window()
        .set_position(slint::PhysicalPosition::new(x, y));
}

impl App {
    /// Opens Tachyon's encrypted autofill store and performs one-time CEF migration if needed.
    pub(super) fn init_autofill(&mut self) {
        if self.autofill.store.is_some() {
            return;
        }
        match AutofillStore::open(&self.paths) {
            Ok(mut store) => {
                if !store.migrated_cef() {
                    let report = store.migrate_cef(&self.paths);
                    if report.total() > 0 {
                        log!(
                            "migrated autofill from CEF: {} passwords, {} cards, {} addresses",
                            report.passwords,
                            report.cards,
                            report.addresses
                        );
                    }
                    if report.failed() > 0 {
                        log!(
                            "could not decrypt {} CEF autofill entries ({} passwords, {} cards)",
                            report.failed(),
                            report.passwords_failed,
                            report.cards_failed
                        );
                        self.show_notice(
                            notices::Topic::Passwords,
                            format!(
                                "Migrated {} saved entries, but {} could not be decrypted ({} passwords, {} cards).",
                                report.total(),
                                report.failed(),
                                report.passwords_failed,
                                report.cards_failed
                            ),
                            None,
                        );
                    }
                    if let Err(e) = store.save_if_dirty(&self.paths) {
                        log!("could not save migrated autofill store: {e}");
                    }
                }
                // Apply any legacy pending CSV imports immediately.
                let pending_path = self.paths.root.join("pending-import.json");
                let pending = import::PendingImport::load(&pending_path);
                if !pending.password_csvs.is_empty() {
                    let mut all = Vec::new();
                    for csv in &pending.password_csvs {
                        if let Ok(mut found) = import::csv::read_logins_file(csv) {
                            all.append(&mut found);
                        }
                    }
                    let (added, skipped) = store.import_csv_logins(&all);
                    if added > 0 || skipped > 0 {
                        log!("imported {added} queued CSV passwords ({skipped} already present)");
                    }
                    let _ = store.save_if_dirty(&self.paths);
                    let _ = import::PendingImport::default().save(&pending_path);
                }
                self.autofill.store = Some(store);
                self.autofill.saved_here.take();
                self.autofill.load_error = None;
            }
            Err(e) => {
                log!("could not open autofill store: {e}");
                self.autofill.load_error = Some(e);
            }
        }
    }

    fn save_autofill_store(&mut self) {
        self.autofill.saved_here.take();
        if let Some(store) = self.autofill.store.as_mut() {
            if let Err(e) = store.save_if_dirty(&self.paths) {
                log!("could not save autofill store: {e}");
                self.show_notice(
                    notices::Topic::Passwords,
                    format!("Could not save autofill changes: {e}"),
                    None,
                );
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Live CSV import

    pub(super) fn import_passwords_csv(&mut self) {
        self.init_autofill();
        let Some(hwnd) = self.hwnd else { return };
        let Some(path) = platform::open_csv_dialog(hwnd) else {
            return;
        };
        match import::csv::read_logins_file(&path) {
            Ok(logins) => {
                let Some(store) = self.autofill.store.as_mut() else {
                    let msg = self
                        .autofill
                        .load_error
                        .clone()
                        .unwrap_or_else(|| "Autofill store unavailable".into());
                    self.set_import_message(msg.into());
                    return;
                };
                let (added, skipped) = store.import_csv_logins(&logins);
                self.save_autofill_store();
                self.refresh_autofill_page();
                let msg = if skipped > 0 {
                    format!("Imported {added} passwords ({skipped} already saved).")
                } else {
                    format!("Imported {added} passwords.")
                };
                self.set_import_message(msg.clone().into());
                self.set_status(&msg);
            }
            Err(e) => self.set_import_message(format!("Could not read CSV: {e}").into()),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Autofill management page (tachyon://passwords, tachyon://autofill)

    pub(super) fn load_autofill_page(&mut self) {
        self.init_autofill();
        self.autofill.query.clear();
        self.autofill.revealed.clear();
        self.cancel_autofill_edit();
        let msg = self.autofill.load_error.clone().unwrap_or_default();
        self.set_passwords_message(msg.into());
        self.refresh_autofill_page();
    }

    pub(super) fn forget_autofill_page(&mut self) {
        self.autofill.revealed.clear();
        self.cancel_autofill_edit();
        self.models.passwords.set_vec(Vec::new());
        self.models.cards.set_vec(Vec::new());
        self.models.addresses.set_vec(Vec::new());
        self.models.never_save_sites.set_vec(Vec::new());
    }

    pub(super) fn set_autofill_tab(&mut self, tab: i32) {
        let tab = tab.clamp(0, 2);
        if self.autofill.active_tab != tab {
            self.autofill.active_tab = tab;
            self.autofill.revealed.clear();
            self.cancel_autofill_edit();
        }
        self.each_ui(|ui| ui.set_autofill_tab(tab));
        self.refresh_autofill_page();
    }

    pub(super) fn set_autofill_search(&mut self, query: String) {
        self.autofill.query = query;
        self.refresh_autofill_page();
    }

    pub(super) fn refresh_autofill_page(&mut self) {
        let Some(store) = self.autofill.store.as_ref() else {
            self.models.passwords.set_vec(Vec::new());
            self.models.cards.set_vec(Vec::new());
            self.models.addresses.set_vec(Vec::new());
            self.models.never_save_sites.set_vec(Vec::new());
            return;
        };
        let q = self.autofill.query.trim().to_ascii_lowercase();

        let pw_rows: Vec<PasswordData> = store
            .passwords()
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.display_site().to_ascii_lowercase().contains(&q)
                    || p.username.to_ascii_lowercase().contains(&q)
                    || p.note.to_ascii_lowercase().contains(&q)
            })
            .map(|p| {
                let revealed = self.autofill.revealed.contains(&p.id);
                let password = if revealed {
                    store
                        .decrypt_password(&p.id)
                        .map(|s| s.password)
                        .unwrap_or_else(|| "(could not decrypt)".into())
                } else {
                    String::new()
                };
                PasswordData {
                    id: p.id.as_str().into(),
                    site: p.display_site().into(),
                    username: p.username.as_str().into(),
                    password: password.into(),
                    note: p.note.as_str().into(),
                    revealed,
                    protected: p.tier == Tier::Protected,
                    favicon: self.favicons.borrow_mut().get(&p.site).unwrap_or_default(),
                }
            })
            .collect();
        self.models.passwords.set_vec(pw_rows);

        let card_rows: Vec<CardData> = store
            .cards()
            .iter()
            .filter(|c| {
                q.is_empty()
                    || c.label.to_ascii_lowercase().contains(&q)
                    || c.holder.to_ascii_lowercase().contains(&q)
                    || c.brand.to_ascii_lowercase().contains(&q)
                    || c.last4.contains(&q)
            })
            .map(|c| {
                let revealed = self.autofill.revealed.contains(&c.id);
                let (number, cvc) = if revealed {
                    store
                        .decrypt_card(&c.id)
                        .map(|s| (s.number, s.cvc))
                        .unwrap_or_else(|| ("(could not decrypt)".into(), String::new()))
                } else {
                    (String::new(), String::new())
                };
                let exp = c.expiry_text();
                let subtitle = match (c.holder.is_empty(), exp.is_empty()) {
                    (false, false) => format!("{}, {}", c.holder, exp),
                    (false, true) => c.holder.clone(),
                    (true, false) => exp,
                    (true, true) => c.brand.clone(),
                };
                CardData {
                    id: c.id.as_str().into(),
                    title: c.display_name().into(),
                    subtitle: subtitle.into(),
                    number: number.into(),
                    cvc: cvc.into(),
                    revealed,
                    protected: c.tier == Tier::Protected,
                }
            })
            .collect();
        self.models.cards.set_vec(card_rows);

        let addr_rows: Vec<AddressData> = store
            .addresses()
            .iter()
            .filter(|a| {
                q.is_empty()
                    || a.label.to_ascii_lowercase().contains(&q)
                    || a.full_name.to_ascii_lowercase().contains(&q)
                    || a.city.to_ascii_lowercase().contains(&q)
                    || a.country.to_ascii_lowercase().contains(&q)
            })
            .map(|a| {
                let details = store
                    .decrypt_address(&a.id)
                    .map(|s| {
                        [s.street, s.postal_code, s.email, s.phone]
                            .into_iter()
                            .filter(|v| !v.is_empty())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                AddressData {
                    id: a.id.as_str().into(),
                    title: a.display_title().into(),
                    subtitle: a.display_summary().into(),
                    details: details.into(),
                    protected: a.tier == Tier::Protected,
                }
            })
            .collect();
        self.models.addresses.set_vec(addr_rows);
        let never: Vec<SharedString> = store
            .never_save_sites()
            .into_iter()
            .map(Into::into)
            .collect();
        self.models.never_save_sites.set_vec(never);
    }

    pub(super) fn remove_never_save_site(&mut self, site: String) {
        let Some(store) = self.autofill.store.as_mut() else {
            return;
        };
        if store.remove_never_save_site(&site) {
            self.save_autofill_store();
            self.refresh_autofill_page();
        }
    }

    pub(super) fn toggle_autofill_reveal(&mut self, id: String) {
        if !self.autofill.revealed.remove(&id) {
            self.autofill.revealed.insert(id);
        }
        self.refresh_autofill_page();
    }

    pub(super) fn copy_autofill_secret(&mut self, kind: EntryKind, id: String) {
        let Some(hwnd) = self.hwnd else { return };
        let Some(store) = self.autofill.store.as_ref() else {
            return;
        };
        let (text, label) = match kind {
            EntryKind::Password => (
                store.decrypt_password(&id).map(|s| s.password),
                "Password copied",
            ),
            EntryKind::Card => (
                store.decrypt_card(&id).map(|s| s.number),
                "Card number copied",
            ),
            EntryKind::Address => {
                let formatted = store.addresses().iter().find(|a| a.id == id).and_then(|a| {
                    let s = store.decrypt_address(&id)?;
                    let city_line = format!("{} {} {}", s.postal_code, a.city, s.state);
                    let lines = [
                        a.full_name.as_str(),
                        s.organization.as_str(),
                        s.street.as_str(),
                        s.street2.as_str(),
                        city_line.trim(),
                        a.country.as_str(),
                        s.email.as_str(),
                        s.phone.as_str(),
                    ]
                    .into_iter()
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                    Some(lines)
                });
                (formatted, "Address copied")
            }
        };
        match text {
            Some(secret) if platform::copy_secret_to_clipboard(hwnd, &secret) => self.copied(label),
            Some(_) => self.clipboard_failed(),
            None => self.show_notice(
                notices::Topic::Password,
                "Tachyon could not decrypt this entry, so it was not copied.",
                None,
            ),
        }
    }

    pub(super) fn toggle_autofill_tier(&mut self, id: String) {
        let Some(store) = self.autofill.store.as_mut() else {
            return;
        };
        let Some((_, current, _)) = store.describe(&id) else {
            return;
        };
        let next = match current {
            Tier::Agent => Tier::Protected,
            Tier::Protected => Tier::Agent,
        };
        store.set_tier(&id, next);
        self.save_autofill_store();
        self.refresh_autofill_page();
    }

    pub(super) fn delete_autofill_entry(&mut self, id: String) {
        let Some(store) = self.autofill.store.as_mut() else {
            return;
        };
        if store.delete(&id) {
            self.autofill.revealed.remove(&id);
            if self.ui.get_autofill_edit_id().as_str() == id {
                self.cancel_autofill_edit();
            }
            self.save_autofill_store();
            self.refresh_autofill_page();
        }
    }

    fn clear_autofill_editor_fields(&self) {
        self.ui.set_autofill_edit_id(SharedString::new());
        self.ui.set_autofill_edit_error(SharedString::new());
        self.ui.set_autofill_f1(SharedString::new());
        self.ui.set_autofill_f2(SharedString::new());
        self.ui.set_autofill_f3(SharedString::new());
        self.ui.set_autofill_f4(SharedString::new());
        self.ui.set_autofill_f5(SharedString::new());
        self.ui.set_autofill_f6(SharedString::new());
        self.ui.set_autofill_f7(SharedString::new());
        self.ui.set_autofill_f8(SharedString::new());
        self.ui.set_autofill_f9(SharedString::new());
        self.ui.set_autofill_f10(SharedString::new());
        self.ui.set_autofill_f11(SharedString::new());
    }

    pub(super) fn start_autofill_add(&mut self) {
        self.init_autofill();
        self.clear_autofill_editor_fields();
        self.ui
            .set_autofill_edit_protected(self.autofill.active_tab == 1);
        self.ui.set_autofill_editing(true);
    }

    pub(super) fn start_autofill_edit(&mut self, id: String) {
        self.init_autofill();
        let Some(store) = self.autofill.store.as_ref() else {
            return;
        };
        self.clear_autofill_editor_fields();
        match store.decrypt(&id) {
            Ok(autofill::DecryptedEntry::Password { entry, secret }) => {
                self.autofill.active_tab = 0;
                self.each_ui(|ui| ui.set_autofill_tab(0));
                self.ui.set_autofill_edit_id(entry.id.as_str().into());
                self.ui
                    .set_autofill_edit_protected(entry.tier == Tier::Protected);
                self.ui.set_autofill_f1(entry.display_site().into());
                self.ui.set_autofill_f2(entry.username.into());
                self.ui.set_autofill_f3(secret.password.into());
                self.ui.set_autofill_f4(entry.note.into());
                self.ui.set_autofill_editing(true);
            }
            Ok(autofill::DecryptedEntry::Card { entry, secret }) => {
                self.autofill.active_tab = 1;
                self.each_ui(|ui| ui.set_autofill_tab(1));
                self.ui.set_autofill_edit_id(entry.id.into());
                self.ui
                    .set_autofill_edit_protected(entry.tier == Tier::Protected);
                self.ui.set_autofill_f1(entry.label.into());
                self.ui.set_autofill_f2(entry.holder.into());
                self.ui.set_autofill_f3(secret.number.into());
                self.ui.set_autofill_f4(if entry.exp_month > 0 {
                    format!("{:02}", entry.exp_month).into()
                } else {
                    SharedString::new()
                });
                self.ui.set_autofill_f5(if entry.exp_year > 0 {
                    entry.exp_year.to_string().into()
                } else {
                    SharedString::new()
                });
                self.ui.set_autofill_f6(secret.cvc.into());
                self.ui.set_autofill_f7(entry.billing_zip.into());
                self.ui.set_autofill_editing(true);
            }
            Ok(autofill::DecryptedEntry::Address { entry, secret }) => {
                self.autofill.active_tab = 2;
                self.each_ui(|ui| ui.set_autofill_tab(2));
                self.ui.set_autofill_edit_id(entry.id.into());
                self.ui
                    .set_autofill_edit_protected(entry.tier == Tier::Protected);
                self.ui.set_autofill_f1(entry.label.into());
                self.ui.set_autofill_f2(entry.full_name.into());
                self.ui.set_autofill_f3(secret.email.into());
                self.ui.set_autofill_f4(secret.phone.into());
                self.ui.set_autofill_f5(secret.organization.into());
                self.ui.set_autofill_f6(secret.street.into());
                self.ui.set_autofill_f7(secret.street2.into());
                self.ui.set_autofill_f8(entry.city.into());
                self.ui.set_autofill_f9(secret.state.into());
                self.ui.set_autofill_f10(secret.postal_code.into());
                self.ui.set_autofill_f11(entry.country.into());
                self.ui.set_autofill_editing(true);
            }
            Err(e) => {
                self.show_notice(
                    notices::Topic::Password,
                    format!("Could not open entry for editing: {e}"),
                    None,
                );
            }
        }
    }

    pub(super) fn cancel_autofill_edit(&mut self) {
        self.clear_autofill_editor_fields();
        self.ui.set_autofill_editing(false);
    }

    pub(super) fn save_autofill_edit(&mut self) {
        self.init_autofill();
        let Some(store) = self.autofill.store.as_mut() else {
            self.ui
                .set_autofill_edit_error("Autofill store unavailable".into());
            return;
        };
        let edit_id = self.ui.get_autofill_edit_id().to_string();
        let tier = if self.ui.get_autofill_edit_protected() {
            Tier::Protected
        } else {
            Tier::Agent
        };
        let result = match self.autofill.active_tab {
            0 => {
                let input = PasswordInput {
                    site: self.ui.get_autofill_f1().to_string(),
                    username: self.ui.get_autofill_f2().to_string(),
                    password: self.ui.get_autofill_f3().to_string(),
                    note: self.ui.get_autofill_f4().to_string(),
                    tier,
                };
                if edit_id.is_empty() {
                    store.add_password(input).map(|_| ())
                } else {
                    store.update_password(&edit_id, input)
                }
            }
            1 => {
                let month = self.ui.get_autofill_f4().trim().parse::<u8>().unwrap_or(0);
                let year = self.ui.get_autofill_f5().trim().parse::<u16>().unwrap_or(0);
                let input = CardInput {
                    label: self.ui.get_autofill_f1().to_string(),
                    holder: self.ui.get_autofill_f2().to_string(),
                    number: self.ui.get_autofill_f3().to_string(),
                    exp_month: month,
                    exp_year: year,
                    cvc: self.ui.get_autofill_f6().to_string(),
                    billing_zip: self.ui.get_autofill_f7().to_string(),
                    tier,
                };
                if edit_id.is_empty() {
                    store.add_card(input).map(|_| ())
                } else {
                    store.update_card(&edit_id, input)
                }
            }
            _ => {
                let input = AddressInput {
                    label: self.ui.get_autofill_f1().to_string(),
                    full_name: self.ui.get_autofill_f2().to_string(),
                    email: self.ui.get_autofill_f3().to_string(),
                    phone: self.ui.get_autofill_f4().to_string(),
                    organization: self.ui.get_autofill_f5().to_string(),
                    street: self.ui.get_autofill_f6().to_string(),
                    street2: self.ui.get_autofill_f7().to_string(),
                    city: self.ui.get_autofill_f8().to_string(),
                    state: self.ui.get_autofill_f9().to_string(),
                    postal_code: self.ui.get_autofill_f10().to_string(),
                    country: self.ui.get_autofill_f11().to_string(),
                    tier,
                };
                if edit_id.is_empty() {
                    store.add_address(input).map(|_| ())
                } else {
                    store.update_address(&edit_id, input)
                }
            }
        };
        match result {
            Ok(()) => {
                self.save_autofill_store();
                self.cancel_autofill_edit();
                self.refresh_autofill_page();
            }
            Err(e) => self.ui.set_autofill_edit_error(e.into()),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Page save/update prompt bar

    pub(super) fn refresh_autofill_prompt(&self) {
        let tab = self.tabs.get(self.active).filter(|t| !t.agent);
        let prompt = tab.and_then(|t| Some((t, t.autofill.shown()?)));
        // A new offer, or another tab's: only then does the bar take its username from here,
        // so refreshing the toolbar never undoes typing.
        let id = prompt.map_or((0, 0), |(t, _)| (t.id as i32, t.autofill.prompt_id));
        let changed = (
            self.ui.get_autofill_prompt_tab(),
            self.ui.get_autofill_prompt_id(),
        ) != id;
        if changed {
            let (username, password) = prompt.and_then(|(_, p)| p.login()).unwrap_or_default();
            self.ui.set_autofill_prompt_username(username.into());
            self.ui.set_autofill_prompt_password(password.into());
            self.ui.set_autofill_prompt_revealed(false);
            self.ui.set_autofill_prompt_tab(id.0);
            self.ui.set_autofill_prompt_id(id.1);
        }
        let prompt = prompt.map(|(_, p)| p);
        self.ui
            .set_autofill_prompt_login(prompt.is_some_and(|p| p.login().is_some()));
        self.ui
            .set_autofill_prompt_has_never(prompt.is_some_and(|p| p.never_site().is_some()));
        self.ui
            .set_autofill_prompt_text(prompt.map(|p| p.headline()).unwrap_or_default().into());
        if let Some(p) = prompt {
            self.ui.set_autofill_prompt_action(p.primary_label().into());
        }
        self.ui.set_show_passwords_key(
            self.page() == Page::Web
                && tab.is_some_and(|t| {
                    t.blocked.is_none()
                        && t.cert_error.is_none()
                        && (t.autofill.unsaved_login().is_some()
                            || t.autofill.login_page.is_some()
                            || self.has_login_for(&t.url))
                }),
        );
    }

    fn has_login_for(&self, url: &str) -> bool {
        let mut last = self.autofill.saved_here.borrow_mut();
        if let Some((known, has)) = last.as_ref() {
            if known == url {
                return *has;
            }
        }
        let has = self
            .autofill
            .store
            .as_ref()
            .is_some_and(|s| s.has_password_for(url));
        *last = Some((url.to_string(), has));
        has
    }

    /// The bar's username field changed: that decides which saved login this updates, if any.
    pub(super) fn edit_autofill_prompt_username(&mut self, username: &str) {
        let Some(store) = self.autofill.store.as_ref() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let edited = tab
            .autofill
            .shown()
            .and_then(|p| store.with_username(p, username));
        if let Some(prompt) = edited {
            tab.autofill.prompt = Some(prompt);
            self.refresh_autofill_prompt();
        }
    }

    fn offer_autofill(&mut self, idx: usize, prompt: autofill::SavePrompt) {
        let tab = &mut self.tabs[idx];
        tab.autofill.offer(prompt, &tab.url);
        if idx == self.active {
            self.refresh_autofill_prompt();
            self.layout_views();
        }
    }

    pub(super) fn answer_autofill_prompt(&mut self, answer: i32) {
        let Some(tab) = self
            .tabs
            .get_mut(self.active)
            .filter(|t| t.autofill.shown().is_some())
        else {
            return;
        };
        // A login closed without an answer stays behind the key button.
        let prompt = if answer == 0 && tab.autofill.unsaved_login().is_some() {
            tab.autofill.dismissed = true;
            None
        } else {
            tab.autofill.prompt.take()
        };
        self.init_autofill();
        match (answer, prompt) {
            (1, Some(prompt)) => {
                if let Some(store) = self.autofill.store.as_mut() {
                    if let Err(e) = store.apply_prompt(prompt) {
                        log!("could not apply autofill prompt: {e}");
                        self.show_notice(
                            notices::Topic::Passwords,
                            format!("Could not save autofill entry: {e}"),
                            None,
                        );
                    } else {
                        self.save_autofill_store();
                        if self.page() == Page::Passwords {
                            self.refresh_autofill_page();
                        }
                    }
                }
            }
            (2, Some(prompt)) => {
                if let Some(site) = prompt.never_site() {
                    if let Some(store) = self.autofill.store.as_mut() {
                        store.never_save_site(site);
                        self.save_autofill_store();
                    }
                }
            }
            _ => {}
        }
        self.refresh_autofill_prompt();
        self.layout_views();
    }

    // -----------------------------------------------------------------------------------------
    // The address bar's key button

    pub(super) fn passwords_menu(&mut self, at: [f32; 4]) {
        let Some(button) = self.screen_rect(at) else {
            return;
        };
        self.close_autofill_popup();
        self.dismiss_transient();
        self.init_autofill();
        let Some(tab) = self.tabs.get(self.active).filter(|t| !t.agent) else {
            return;
        };
        let logins = self
            .autofill
            .store
            .as_ref()
            .map(|s| s.suggestions(&tab.url, EntryKind::Password, ""))
            .unwrap_or_default();
        let kind = MenuKind::Passwords {
            tab: tab.id,
            logins: logins.iter().map(|l| l.id.clone()).collect(),
        };
        if self.menu.press_closed_it(self.win, &kind, button) {
            return;
        }
        let lines = passwords_menu_lines(
            &autofill::normalize_host(&tab.url),
            &logins,
            tab.autofill.unsaved_login(),
        );
        let anchor = menu::Anchor::Below {
            button,
            right_aligned: true,
        };
        self.open_menu(kind, anchor, lines);
    }

    pub(super) fn passwords_menu_picked(&mut self, tab: TabId, logins: &[String], id: i32) {
        // Agents may have moved on in the meantime: the menu was for this tab only.
        let Some(idx) = self.index_of(tab).filter(|&idx| idx == self.active) else {
            return;
        };
        match id {
            MANAGE => self.show_page(Page::Passwords),
            REOPEN_PROMPT => {
                self.tabs[idx].autofill.dismissed = false;
                self.refresh_autofill_prompt();
                self.layout_views();
            }
            id if id >= COPY => {
                if let Some(entry) = logins.get((id - COPY) as usize) {
                    self.copy_autofill_secret(EntryKind::Password, entry.clone());
                }
            }
            id => {
                if let Some(entry) = usize::try_from(id).ok().and_then(|i| logins.get(i)) {
                    self.fill_from_menu(idx, entry);
                }
            }
        }
    }

    fn fill_from_menu(&mut self, idx: usize, entry: &str) {
        let decrypted = match self.autofill.store.as_ref().map(|s| s.decrypt(entry)) {
            Some(Ok(decrypted)) => decrypted,
            Some(Err(e)) => {
                self.show_notice(notices::Topic::Password, e, None);
                return;
            }
            None => return,
        };
        let Some(view) = &self.tabs[idx].view else {
            return;
        };
        self.autofill.fill_seq += 1;
        let request = self.autofill.fill_seq;
        let site = decrypted.password_site().unwrap_or_default();
        let sent = view.send_autofill_fill(
            &decrypted.fill_payload().to_string(),
            FillFrames::Site(site),
            Some(request),
        );
        self.autofill.menu_fill = (sent > 0).then_some((request, sent));
        if sent == 0 {
            self.show_notice(
                notices::Topic::Password,
                "No matching frame received this login.",
                None,
            );
        }
    }

    // -----------------------------------------------------------------------------------------
    // Non-focus-stealing page autofill dropdown

    pub(super) fn close_autofill_popup(&mut self) {
        self.autofill.pending_iframe = None;
        self.autofill.popup_password_origin = None;
        if let Some(tab_id) = self.autofill.popup_tab.take() {
            let frame_id = std::mem::take(&mut self.autofill.popup_frame);
            if let Some(idx) = self.index_of(tab_id) {
                if let Some(view) = &self.tabs[idx].view {
                    view.send_autofill_popup(&frame_id, false);
                }
            }
        }
        self.autofill.popup_suggestions.clear();
        self.autofill.popup_model.set_vec(Vec::new());
        if let Some(popup) = self.autofill.popup.as_ref() {
            let _ = popup.hide();
        }
    }

    pub(super) fn on_autofill_event(&mut self, idx: usize, frame_id: String, payload: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        let kind = msg.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "focus" => {
                if idx != self.active
                    || self.tabs[idx].agent
                    || self.tabs[idx].work.injecting()
                    || self.page() != Page::Web
                {
                    return;
                }
                let Some(cat) = msg
                    .get("category")
                    .and_then(Value::as_str)
                    .and_then(parse_kind)
                else {
                    return;
                };
                let Some(rect) = msg.get("rect").and_then(parse_rect) else {
                    return;
                };
                let query = msg.get("query").and_then(Value::as_str).unwrap_or_default();
                self.init_autofill();
                // A login belongs to the frame that asks, which may be another site's.
                let url = match (cat, &self.tabs[idx].view) {
                    (EntryKind::Password, Some(view)) => {
                        view.frame_url(&frame_id).unwrap_or_default()
                    }
                    _ => self.tabs[idx].url.clone(),
                };
                let mut suggestions = self
                    .autofill
                    .store
                    .as_ref()
                    .map(|s| s.suggestions(&url, cat, query))
                    .unwrap_or_default();
                let max = msg.get("max_length").and_then(Value::as_u64).unwrap_or(0) as usize;
                // Only where it can be saved: not in a private tab, nor on a never-save site.
                let can_save = !self.tabs[idx].private
                    && self
                        .autofill
                        .store
                        .as_ref()
                        .is_some_and(|s| !s.is_never_save(&url));
                if msg.get("field").and_then(Value::as_str) == Some("new-password")
                    && can_save
                    && (max == 0 || max >= autofill::MIN_GENERATED)
                {
                    self.autofill.popup_max_length = max;
                    suggestions.insert(
                        0,
                        Suggestion {
                            id: GENERATE.into(),
                            kind: EntryKind::Password,
                            title: "Suggest strong password".into(),
                            subtitle: String::new(),
                        },
                    );
                }
                if suggestions.is_empty() {
                    self.close_autofill_popup();
                    return;
                }
                // Remember the requesting origin before waiting for an iframe's position.
                let password_origin = if cat == EntryKind::Password {
                    url::Url::parse(&url).ok().map(|u| u.origin())
                } else {
                    None
                };
                let tab_id = self.tabs[idx].id;
                if rect.top {
                    self.show_autofill_popup(
                        tab_id,
                        frame_id,
                        password_origin,
                        rect,
                        (0.0, 0.0),
                        suggestions,
                    );
                } else {
                    // Cross-origin iframe (e.g. Stripe Elements): ask main frame for iframe rect.
                    self.autofill.iframe_seq += 1;
                    let seq = self.autofill.iframe_seq;
                    self.autofill.pending_iframe = Some(PendingIframeFocus {
                        seq,
                        tab: tab_id,
                        frame_id,
                        password_origin,
                        rect,
                        suggestions,
                    });
                    if let Some(view) = &self.tabs[idx].view {
                        view.request_main_frame_active_rect(seq);
                    }
                }
            }
            "login_fields" => {
                self.tabs[idx].autofill.login_page = Some(self.tabs[idx].url.clone());
                if idx == self.active {
                    self.refresh_autofill_prompt();
                }
            }
            "blur" => {
                if self.autofill.popup_tab == Some(self.tabs[idx].id) {
                    self.close_autofill_popup();
                }
            }
            "key" => {
                if self.autofill.popup_tab != Some(self.tabs[idx].id) {
                    return;
                }
                let key = msg.get("key").and_then(Value::as_str).unwrap_or_default();
                self.handle_autofill_popup_key(key);
            }
            "capture_password" => {
                if self.tabs[idx].private || self.tabs[idx].agent {
                    return;
                }
                self.init_autofill();
                let origin = msg
                    .get("origin")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.tabs[idx].url);
                let username = msg.get("username").and_then(Value::as_str).unwrap_or("");
                let password = msg.get("password").and_then(Value::as_str).unwrap_or("");
                let offered = self.tabs[idx]
                    .autofill
                    .unsaved_login()
                    .and_then(|p| p.login());
                if username.is_empty() && offered.is_some_and(|(_, p)| p == password) {
                    // The same password, still without a name: keep the one typed into the bar.
                    self.tabs[idx].autofill.dismissed = false;
                    if idx == self.active {
                        self.refresh_autofill_prompt();
                        self.layout_views();
                    }
                    return;
                }
                let had_offer = offered.is_some();
                let prompt = self
                    .autofill
                    .store
                    .as_ref()
                    .and_then(|s| s.check_captured_password(origin, username, password));
                match prompt {
                    Some(prompt) => self.offer_autofill(idx, prompt),
                    // What the page took in the end is saved already: an earlier try is stale.
                    None if had_offer => {
                        self.tabs[idx].autofill.prompt = None;
                        if idx == self.active {
                            self.refresh_autofill_prompt();
                            self.layout_views();
                        }
                    }
                    None => {}
                }
            }
            "capture_card" => {
                if self.tabs[idx].private || self.tabs[idx].agent {
                    return;
                }
                self.init_autofill();
                let card = CardInput {
                    label: String::new(),
                    holder: msg
                        .get("holder")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    number: msg
                        .get("number")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    exp_month: msg.get("exp_month").and_then(Value::as_u64).unwrap_or(0) as u8,
                    exp_year: msg.get("exp_year").and_then(Value::as_u64).unwrap_or(0) as u16,
                    cvc: msg.get("cvc").and_then(Value::as_str).unwrap_or("").into(),
                    billing_zip: msg
                        .get("billing_zip")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    tier: Tier::Protected,
                };
                if let Some(prompt) = self
                    .autofill
                    .store
                    .as_ref()
                    .and_then(|s| s.check_captured_card(card))
                {
                    self.offer_autofill(idx, prompt);
                }
            }
            "capture_address" => {
                if self.tabs[idx].private || self.tabs[idx].agent {
                    return;
                }
                self.init_autofill();
                let addr = AddressInput {
                    label: String::new(),
                    full_name: msg
                        .get("full_name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    email: msg
                        .get("email")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    phone: msg
                        .get("phone")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    organization: msg
                        .get("organization")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    street: msg
                        .get("street")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    street2: msg
                        .get("street2")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    city: msg.get("city").and_then(Value::as_str).unwrap_or("").into(),
                    state: msg
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    postal_code: msg
                        .get("postal_code")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    country: msg
                        .get("country")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    tier: Tier::Agent,
                };
                if let Some(prompt) = self
                    .autofill
                    .store
                    .as_ref()
                    .and_then(|s| s.check_captured_address(addr))
                {
                    self.offer_autofill(idx, prompt);
                }
            }
            _ => {}
        }
    }

    pub(super) fn on_autofill_frame_rect(&mut self, idx: usize, seq: u64, payload: &str) {
        let Some(pending) = self.autofill.pending_iframe.take() else {
            return;
        };
        if pending.seq != seq || idx != self.active || self.tabs[idx].id != pending.tab {
            return;
        }
        let offset = serde_json::from_str::<Value>(payload)
            .ok()
            .and_then(|v| Some((v.get("x")?.as_f64()?, v.get("y")?.as_f64()?)))
            .unwrap_or((0.0, 0.0));
        self.show_autofill_popup(
            pending.tab,
            pending.frame_id,
            pending.password_origin,
            pending.rect,
            offset,
            pending.suggestions,
        );
    }

    fn show_autofill_popup(
        &mut self,
        tab_id: TabId,
        frame_id: String,
        password_origin: Option<url::Origin>,
        rect: FocusRect,
        offset: (f64, f64),
        suggestions: Vec<Suggestion>,
    ) {
        let Some(hwnd) = self.hwnd else { return };
        let Some(idx) = self.index_of(tab_id) else {
            return;
        };
        let Some(view) = &self.tabs[idx].view else {
            return;
        };
        let (origin, _) = win::client_origin_and_width(hwnd);
        let view_bounds = view.client_bounds();
        let dpr = rect.dpr;
        let left = origin.0 + view_bounds.left + ((offset.0 + rect.x) * dpr).round() as i32;
        let top = origin.1 + view_bounds.top + ((offset.1 + rect.y) * dpr).round() as i32;
        let right = left + (rect.w * dpr).round() as i32;
        let bottom = top + (rect.h * dpr).round() as i32;
        let anchor = Bounds {
            left,
            top,
            right,
            bottom,
        };

        let rows: Vec<AutofillSuggestion> = suggestions
            .iter()
            .map(|s| AutofillSuggestion {
                id: s.id.as_str().into(),
                title: s.title.as_str().into(),
                subtitle: s.subtitle.as_str().into(),
            })
            .collect();
        self.autofill.popup_model.set_vec(rows);
        self.autofill.popup_suggestions = suggestions;
        self.autofill.popup_tab = Some(tab_id);
        self.autofill.popup_frame = frame_id.clone();
        self.autofill.popup_password_origin = password_origin;
        self.autofill.popup_anchor = anchor;

        let need_new = self.autofill.popup.is_none() || self.autofill.popup_owner != Some(hwnd);
        if need_new {
            let border = theme::parse_hex_color(&self.theme.border)
                .map(|(_, r, g, b)| (r, g, b))
                .unwrap_or((60, 65, 74));
            win::own_later_windows(hwnd);
            let popup = match win::make_menu(border, false, AutofillPopup::new) {
                Ok(p) => p,
                Err(e) => {
                    log!("could not create autofill popup: {e}");
                    return;
                }
            };
            theme_globals(&self.theme, &popup.global::<Theme>());
            popup.set_items(ModelRc::from(self.autofill.popup_model.clone()));
            popup.set_outline(!win::draws_menu_frame());
            popup.on_picked(|row| {
                if row >= 0 {
                    post(Event::Ui(
                        ANY_WINDOW,
                        UiEvent::AutofillPopupPick(row as usize),
                    ));
                }
            });
            popup.on_size_changed(|| {
                post(Event::Ui(ANY_WINDOW, UiEvent::AutofillPopupPlace));
            });
            #[cfg(windows)]
            {
                let no_act = Cell::new(false);
                popup.window().on_winit_window_event(move |window, _| {
                    if !no_act.get() {
                        if let Some(h) = win::window_of(window) {
                            win::never_activate(h);
                            no_act.set(true);
                        }
                    }
                    EventResult::Propagate
                });
            }
            self.autofill.popup = Some(popup);
            self.autofill.popup_owner = Some(hwnd);
        }

        if let Some(popup) = self.autofill.popup.as_ref() {
            popup.set_highlighted(-1);
            let scale = self.ui.window().scale_factor();
            place_popup(popup, anchor, scale);
            let _ = popup.show();
        }
        view.send_autofill_popup(&frame_id, true);
    }

    pub(super) fn place_autofill_popup(&self) {
        if self.autofill.popup_tab.is_none() {
            return;
        }
        if let Some(popup) = self.autofill.popup.as_ref() {
            place_popup(
                popup,
                self.autofill.popup_anchor,
                self.ui.window().scale_factor(),
            );
        }
    }

    fn handle_autofill_popup_key(&mut self, key: &str) {
        let len = self.autofill.popup_suggestions.len() as i32;
        if len == 0 {
            self.close_autofill_popup();
            return;
        }
        match key {
            "Escape" => self.close_autofill_popup(),
            "ArrowDown" => {
                if let Some(popup) = self.autofill.popup.as_ref() {
                    let cur = popup.get_highlighted();
                    popup.set_highlighted((cur + 1).rem_euclid(len));
                }
            }
            "ArrowUp" => {
                if let Some(popup) = self.autofill.popup.as_ref() {
                    let cur = popup.get_highlighted();
                    popup.set_highlighted(if cur <= 0 { len - 1 } else { cur - 1 });
                }
            }
            "Enter" => {
                let row = self
                    .autofill
                    .popup
                    .as_ref()
                    .map_or(-1, |p| p.get_highlighted());
                match usize::try_from(row) {
                    Ok(row) => self.pick_autofill_suggestion(row),
                    Err(_) => self.close_autofill_popup(),
                }
            }
            _ => {}
        }
    }

    pub(super) fn pick_autofill_suggestion(&mut self, row: usize) {
        let Some(suggestion) = self.autofill.popup_suggestions.get(row).cloned() else {
            self.close_autofill_popup();
            return;
        };
        let Some(tab_id) = self.autofill.popup_tab else {
            self.close_autofill_popup();
            return;
        };
        let frame_id = self.autofill.popup_frame.clone();
        let password_origin = self.autofill.popup_password_origin.take();
        self.close_autofill_popup();
        let payload = if suggestion.id == GENERATE {
            // The page script reports it back with the form's username, which opens the save bar.
            autofill::generate_password(self.autofill.popup_max_length)
                .map(|password| json!({ "kind": "new-password", "password": password }))
        } else {
            let Some(store) = self.autofill.store.as_ref() else {
                return;
            };
            store.decrypt(&suggestion.id).map(|d| d.fill_payload())
        };
        let payload = match payload {
            Ok(payload) => payload.to_string(),
            Err(e) => {
                self.show_notice(notices::Topic::Password, e, None);
                return;
            }
        };
        // A login goes only to the frame that asked for it.
        let to = match suggestion.kind {
            EntryKind::Password => {
                let Some(origin) = password_origin.as_ref() else {
                    return;
                };
                FillFrames::One {
                    id: &frame_id,
                    origin,
                }
            }
            EntryKind::Card | EntryKind::Address => FillFrames::All,
        };
        if let Some(view) = self
            .index_of(tab_id)
            .and_then(|idx| self.tabs[idx].view.as_ref())
        {
            view.send_autofill_fill(&payload, to, None);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Agent MCP `autofill` handler

    pub(super) fn mcp_autofill(
        &mut self,
        who: &Identity,
        args: &Value,
        answer: &McpAnswer,
    ) -> Result<Option<Value>, String> {
        self.init_autofill();
        if self.autofill.store.is_none() {
            return Err(self
                .autofill
                .load_error
                .clone()
                .unwrap_or_else(|| "Autofill store unavailable".into()));
        }
        let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
        let approval_timeout = |args: &Value| -> Result<u64, String> {
            let max_secs = MAX_WAIT_MS / 1000;
            match args.get("timeout_seconds") {
                None | Some(Value::Null) => Ok(APPROVAL_SECONDS),
                Some(v) => v
                    .as_u64()
                    .filter(|&s| (1..=max_secs).contains(&s))
                    .ok_or_else(|| {
                        format!("timeout_seconds must be an integer from 1 to {max_secs}")
                    }),
            }
        };
        let fill_wait_ms = |args: &Value| -> Result<u64, String> {
            match args.get("wait_ms") {
                None | Some(Value::Null) => Ok(350),
                Some(v) => v
                    .as_u64()
                    .filter(|&ms| (50..=10_000).contains(&ms))
                    .ok_or_else(|| "wait_ms must be an integer from 50 to 10000".to_string()),
            }
        };
        let protected_guardrail_on = !guardrails::is_off(&who.session, AUTOFILL_PROTECTED);
        match action {
            "list" => {
                let kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
                    .map(|s| {
                        parse_kind(s).ok_or_else(|| {
                            format!("Unknown kind \"{s}\": use password, card, address, or all")
                        })
                    })
                    .transpose()?;
                let mut site = args.get("site").and_then(Value::as_str).map(str::to_string);
                if site.is_none() {
                    if let Some(tab_id) = args.get("tab").and_then(Value::as_u64) {
                        let idx = self.mcp_tab_index(Some(tab_id))?;
                        self.tabs[idx].check_session(Some(who))?;
                        site = Some(self.tabs[idx].url.clone());
                    }
                }
                let query = args.get("query").and_then(Value::as_str);
                let out = self.autofill.store.as_ref().unwrap().list_for_agent(
                    kind,
                    site.as_deref(),
                    query,
                );
                Ok(Some(out))
            }
            "get" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("get requires an entry id (call autofill action=\"list\" first)")?
                    .to_string();
                let (_, tier, desc) = self
                    .autofill
                    .store
                    .as_ref()
                    .unwrap()
                    .describe(&id)
                    .ok_or_else(|| format!("No autofill entry with id {id}"))?;
                if tier == Tier::Protected && protected_guardrail_on {
                    let seconds = approval_timeout(args)?;
                    let reason = format!("{} wants to read protected {desc}", who.name);
                    let tx = answer.clone();
                    self.request_approval_then(who, reason, seconds, move |app, ans| {
                        if ans != approval::Answer::Allowed {
                            let _ = tx.send(Ok(ans.reply(seconds)));
                            return;
                        }
                        let res = app
                            .autofill
                            .store
                            .as_ref()
                            .ok_or_else(|| "Autofill store unavailable".to_string())
                            .and_then(|s| s.decrypt(&id))
                            .map(|d| d.agent_json());
                        let _ = tx.send(res);
                    })?;
                    return Ok(None);
                }
                let dec = self.autofill.store.as_ref().unwrap().decrypt(&id)?;
                Ok(Some(dec.agent_json()))
            }
            "fill" => {
                let tab_id = args
                    .get("tab")
                    .and_then(Value::as_u64)
                    .ok_or("fill requires tab")?;
                let wait_ms = fill_wait_ms(args)?;
                let idx = self.mcp_tab_index(Some(tab_id))?;
                self.tabs[idx].check_session(Some(who))?;
                let url = self.tabs[idx].url.clone();
                let id = match args
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(id) => id.to_string(),
                    None => {
                        let kind = args
                            .get("kind")
                            .and_then(Value::as_str)
                            .and_then(parse_kind)
                            .unwrap_or(EntryKind::Password);
                        self.autofill
                            .store
                            .as_ref()
                            .unwrap()
                            .best_match(&url, kind)
                            .ok_or_else(|| {
                                format!(
                                    "No saved {} matches {}",
                                    kind.as_str(),
                                    import::login_db::site_of(&url)
                                )
                            })?
                    }
                };
                let (kind, tier, desc) = self
                    .autofill
                    .store
                    .as_ref()
                    .unwrap()
                    .describe(&id)
                    .ok_or_else(|| format!("No autofill entry with id {id}"))?;
                if tier == Tier::Protected && protected_guardrail_on {
                    let seconds = approval_timeout(args)?;
                    let site = import::login_db::site_of(&url);
                    let reason = if site.is_empty() {
                        format!("{} wants to fill protected {desc}", who.name)
                    } else {
                        format!("{} wants to fill protected {desc} on {site}", who.name)
                    };
                    let tx = answer.clone();
                    let who_owned = who.clone();
                    self.request_approval_then(who, reason, seconds, move |app, ans| {
                        if ans != approval::Answer::Allowed {
                            let _ = tx.send(Ok(ans.reply(seconds)));
                            return;
                        }
                        if let Err(e) = app.start_agent_fill(
                            &who_owned,
                            tab_id,
                            &id,
                            kind,
                            tier,
                            wait_ms,
                            tx.clone(),
                        ) {
                            let _ = tx.send(Err(e));
                        }
                    })?;
                    return Ok(None);
                }
                self.start_agent_fill(who, tab_id, &id, kind, tier, wait_ms, answer.clone())?;
                Ok(None)
            }
            "save" => {
                let kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .and_then(parse_kind)
                    .ok_or("save requires kind: password, card, or address")?;
                let requested_tier = args
                    .get("tier")
                    .and_then(Value::as_str)
                    .map(|s| Tier::parse(s).ok_or("tier must be agent or protected"))
                    .transpose()?;
                let edit_id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                if let Some(id) = edit_id.as_deref() {
                    if let Some((_, Tier::Protected, desc)) =
                        self.autofill.store.as_ref().unwrap().describe(id)
                    {
                        if protected_guardrail_on {
                            let seconds = approval_timeout(args)?;
                            let reason = format!("{} wants to update protected {desc}", who.name);
                            let tx = answer.clone();
                            let args_owned = args.clone();
                            let edit_id_owned = edit_id.clone();
                            self.request_approval_then(who, reason, seconds, move |app, ans| {
                                if ans != approval::Answer::Allowed {
                                    let _ = tx.send(Ok(ans.reply(seconds)));
                                    return;
                                }
                                let res = app.apply_agent_save(
                                    kind,
                                    requested_tier,
                                    edit_id_owned.as_deref(),
                                    &args_owned,
                                );
                                let _ = tx.send(res);
                            })?;
                            return Ok(None);
                        }
                    }
                }
                Ok(Some(self.apply_agent_save(
                    kind,
                    requested_tier,
                    edit_id.as_deref(),
                    args,
                )?))
            }
            "delete" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                if let Some(id) = id {
                    let (kind, tier, desc) = self
                        .autofill
                        .store
                        .as_ref()
                        .unwrap()
                        .describe(&id)
                        .ok_or_else(|| format!("No autofill entry with id {id}"))?;
                    if tier == Tier::Protected && protected_guardrail_on {
                        let seconds = approval_timeout(args)?;
                        let reason = format!("{} wants to delete protected {desc}", who.name);
                        let tx = answer.clone();
                        let who_name = who.name.clone();
                        self.request_approval_then(who, reason, seconds, move |app, ans| {
                            if ans != approval::Answer::Allowed {
                                let _ = tx.send(Ok(ans.reply(seconds)));
                                return;
                            }
                            let res = app.apply_agent_delete(&who_name, &id, kind, &desc);
                            let _ = tx.send(res);
                        })?;
                        return Ok(None);
                    }
                    return Ok(Some(self.apply_agent_delete(&who.name, &id, kind, &desc)?));
                }
                if let Some(site) = args
                    .get("site")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    let removed = self
                        .autofill
                        .store
                        .as_mut()
                        .unwrap()
                        .remove_never_save_site(site);
                    if removed {
                        self.save_autofill_store();
                        if self.page() == Page::Passwords {
                            self.refresh_autofill_page();
                        }
                    }
                    return Ok(Some(json!({
                        "removed_never_save_site": removed,
                        "site": autofill::normalize_host(site),
                    })));
                }
                Err("delete requires an entry id or a never-save site".into())
            }
            other => Err(format!(
                "Unknown autofill action \"{other}\": use list, get, fill, save, or delete"
            )),
        }
    }

    fn apply_agent_save(
        &mut self,
        kind: EntryKind,
        requested_tier: Option<Tier>,
        edit_id: Option<&str>,
        args: &Value,
    ) -> Result<Value, String> {
        let store = self
            .autofill
            .store
            .as_mut()
            .ok_or("Autofill store unavailable")?;
        let str_arg = |k: &str| {
            args.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let id = match kind {
            EntryKind::Password => {
                let input = PasswordInput {
                    site: str_arg("site"),
                    username: str_arg("username"),
                    password: str_arg("password"),
                    note: str_arg("note"),
                    tier: requested_tier.unwrap_or(Tier::Agent),
                };
                match edit_id {
                    Some(id) => {
                        store.update_password(id, input)?;
                        id.to_string()
                    }
                    None => store.add_password(input)?,
                }
            }
            EntryKind::Card => {
                let input = CardInput {
                    label: str_arg("label"),
                    holder: str_arg("holder"),
                    number: str_arg("number"),
                    exp_month: args.get("exp_month").and_then(Value::as_u64).unwrap_or(0) as u8,
                    exp_year: args.get("exp_year").and_then(Value::as_u64).unwrap_or(0) as u16,
                    cvc: str_arg("cvc"),
                    billing_zip: str_arg("billing_zip"),
                    // Payment methods default to Protected unless the user changes them.
                    tier: requested_tier.unwrap_or(Tier::Protected),
                };
                match edit_id {
                    Some(id) => {
                        store.update_card(id, input)?;
                        id.to_string()
                    }
                    None => store.add_card(input)?,
                }
            }
            EntryKind::Address => {
                let input = AddressInput {
                    label: str_arg("label"),
                    full_name: str_arg("full_name"),
                    email: str_arg("email"),
                    phone: str_arg("phone"),
                    organization: str_arg("organization"),
                    street: str_arg("street"),
                    street2: str_arg("street2"),
                    city: str_arg("city"),
                    state: str_arg("state"),
                    postal_code: str_arg("postal_code"),
                    country: str_arg("country"),
                    tier: requested_tier.unwrap_or(Tier::Agent),
                };
                match edit_id {
                    Some(id) => {
                        store.update_address(id, input)?;
                        id.to_string()
                    }
                    None => store.add_address(input)?,
                }
            }
        };
        self.save_autofill_store();
        if self.page() == Page::Passwords {
            self.refresh_autofill_page();
        }
        Ok(json!({ "saved": true, "id": id, "kind": kind.as_str() }))
    }

    fn apply_agent_delete(
        &mut self,
        who_name: &str,
        id: &str,
        kind: EntryKind,
        desc: &str,
    ) -> Result<Value, String> {
        let deleted = self
            .autofill
            .store
            .as_mut()
            .ok_or("Autofill store unavailable")?
            .delete(id);
        if !deleted {
            return Err(format!("No autofill entry with id {id}"));
        }
        log!("{who_name} deleted autofill {desc} ({id})");
        self.autofill.revealed.remove(id);
        self.save_autofill_store();
        if self.page() == Page::Passwords {
            self.refresh_autofill_page();
        }
        Ok(json!({ "deleted": true, "id": id, "kind": kind.as_str() }))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_agent_fill(
        &mut self,
        who: &Identity,
        tab_id: TabId,
        entry_id: &str,
        kind: EntryKind,
        tier: Tier,
        wait_ms: u64,
        answer: McpAnswer,
    ) -> Result<(), String> {
        let idx = self.mcp_tab_index(Some(tab_id))?;
        self.tabs[idx].check_session(Some(who))?;
        let entry = self
            .autofill
            .store
            .as_ref()
            .ok_or("Autofill store unavailable")?
            .decrypt(entry_id)?;
        let payload = entry.fill_payload().to_string();
        let to = entry
            .password_site()
            .map_or(FillFrames::All, FillFrames::Site);
        self.autofill.fill_seq += 1;
        let req_id = self.autofill.fill_seq;
        let sent = {
            let view = self.mcp_live_view(idx)?;
            view.send_autofill_fill(&payload, to, Some(req_id))
        };
        if sent == 0 {
            let _ = answer.send(Ok(json!({
                "entry_id": entry_id,
                "kind": kind.as_str(),
                "tier": tier,
                "filled": [],
                "frames_total": 0,
                "frames_responded": 0,
                "note": "No matching frame received the fill",
            })));
            return Ok(());
        }
        let timeout = Timer::default();
        timeout.start(
            TimerMode::SingleShot,
            Duration::from_millis(wait_ms),
            move || {
                post(Event::Ui(ANY_WINDOW, UiEvent::AutofillFillTimeout(req_id)));
            },
        );
        self.autofill.pending_fills.insert(
            req_id,
            PendingAgentFill {
                entry_id: entry_id.to_string(),
                kind: kind.as_str(),
                tier,
                wait_ms,
                expected: sent,
                received: 0,
                filled: BTreeSet::new(),
                answer,
                _timeout: timeout,
            },
        );
        Ok(())
    }

    pub(super) fn on_autofill_fill_done(&mut self, req_id: u64, payload: &str) {
        if let Some((_, left)) = self.autofill.menu_fill.filter(|(id, _)| *id == req_id) {
            let filled = serde_json::from_str::<Value>(payload)
                .ok()
                .and_then(|v| v["filled"].as_array().map(|f| !f.is_empty()))
                .unwrap_or(false);
            self.autofill.menu_fill = (!filled && left > 1).then_some((req_id, left - 1));
            if !filled && left <= 1 {
                self.show_notice(
                    notices::Topic::Password,
                    "This page has no login fields to fill.",
                    None,
                );
            }
            return;
        }
        let done = {
            let Some(pending) = self.autofill.pending_fills.get_mut(&req_id) else {
                return;
            };
            pending.received += 1;
            if let Ok(v) = serde_json::from_str::<Value>(payload) {
                if let Some(arr) = v.get("filled").and_then(Value::as_array) {
                    for f in arr.iter().filter_map(Value::as_str) {
                        pending.filled.insert(f.to_string());
                    }
                }
            }
            pending.received >= pending.expected
        };
        if done {
            self.finish_agent_fill(req_id);
        }
    }

    pub(super) fn finish_agent_fill(&mut self, req_id: u64) {
        let Some(pending) = self.autofill.pending_fills.remove(&req_id) else {
            return;
        };
        let filled: Vec<String> = pending.filled.into_iter().collect();
        let mut out = json!({
            "entry_id": pending.entry_id,
            "kind": pending.kind,
            "tier": pending.tier,
            "filled": filled,
            "frames_total": pending.expected,
            "frames_responded": pending.received,
        });
        if pending.received < pending.expected {
            let missed = pending.expected - pending.received;
            out["timed_out_frames"] = json!(missed);
            out["note"] = json!(format!(
                "{missed} of {} frames did not answer within {} ms; pass a higher wait_ms to wait longer.",
                pending.expected, pending.wait_ms
            ));
        }
        let _ = pending.answer.send(Ok(out));
    }
}
