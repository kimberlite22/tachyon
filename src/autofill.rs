//! Tachyon's encrypted autofill store: saved passwords, payment methods, and addresses.
//!
//! Replaces Chromium's Alloy autofill UI (which has no Chrome toolbar/bubbles and locks its
//! SQLite databases while running) with a live, editable, encrypted local store:
//! - Secrets (passwords, card numbers, CVCs, detailed address fields) are encrypted with
//!   AES-256-GCM using a random 32-byte key wrapped via Windows DPAPI (or 0600 key file on Unix).
//! - Each entry has an access tier: `Agent` (agents may read and fill directly) or `Protected`
//!   (requires the user's approval on Tachyon's approval notice before an agent can read or fill it).
//! - Migrates existing entries once from CEF's `Login Data` and `Web Data`, and supports live
//!   CSV password imports without restarting Tachyon.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::import;
use crate::logging::log;
use crate::paths::{write_atomic, Paths};
use crate::platform;

/// The page-side field detector, filler, and form-capture script.
pub const PAGE_SCRIPT: &str = include_str!("autofill/page.js");

/// Access tier for an autofill entry, matching the Automatoes vault model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Any agent session can read and fill this entry directly.
    #[default]
    Agent,
    /// Requires the user's approval before an agent can read or fill this entry.
    Protected,
}

impl Tier {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "agent" => Some(Tier::Agent),
            "protected" => Some(Tier::Protected),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Password,
    Card,
    Address,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Password => "password",
            EntryKind::Card => "card",
            EntryKind::Address => "address",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PasswordEntry {
    pub id: String,
    pub site: String,
    pub username: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tier: Tier,
    #[serde(default)]
    pub updated_at: u64,
    pub secret_enc: String,
}

impl PasswordEntry {
    pub fn display_site(&self) -> &str {
        import::login_db::site_of(&self.site)
    }

    /// Whether a search for `q` (trimmed, lowercase) finds this. The dropdown has a search of its
    /// own, which leaves out the note.
    pub fn matches(&self, q: &str) -> bool {
        any_contains(&[self.display_site(), &self.username, &self.note], q)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PasswordSecret {
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CardEntry {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub holder: String,
    #[serde(default)]
    pub brand: String,
    #[serde(default)]
    pub last4: String,
    #[serde(default)]
    pub exp_month: u8,
    #[serde(default)]
    pub exp_year: u16,
    #[serde(default)]
    pub billing_zip: String,
    #[serde(default = "default_card_tier")]
    pub tier: Tier,
    #[serde(default)]
    pub updated_at: u64,
    pub secret_enc: String,
}

fn default_card_tier() -> Tier {
    Tier::Protected
}

/// Whether `q` (lowercase) is empty or in one of `fields`, in any case.
fn any_contains(fields: &[&str], q: &str) -> bool {
    q.is_empty() || fields.iter().any(|f| f.to_ascii_lowercase().contains(q))
}

impl CardEntry {
    /// Whether a search for `q` (trimmed, lowercase) finds this.
    pub fn matches(&self, q: &str) -> bool {
        any_contains(&[&self.label, &self.holder, &self.brand, &self.last4], q)
    }

    pub fn display_name(&self) -> String {
        if !self.label.trim().is_empty() {
            if self.last4.is_empty() {
                self.label.trim().to_string()
            } else {
                format!("{} ending {}", self.label.trim(), self.last4)
            }
        } else {
            mask_card(&self.brand, &self.last4)
        }
    }

    pub fn expiry_text(&self) -> String {
        if self.exp_month == 0 || self.exp_year == 0 {
            String::new()
        } else {
            format!("{:02}/{:02}", self.exp_month, self.exp_year % 100)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CardSecret {
    pub number: String,
    #[serde(default)]
    pub cvc: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AddressEntry {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub tier: Tier,
    #[serde(default)]
    pub updated_at: u64,
    pub secret_enc: String,
}

impl AddressEntry {
    /// Whether a search for `q` (trimmed, lowercase) finds this.
    pub fn matches(&self, q: &str) -> bool {
        any_contains(
            &[&self.label, &self.full_name, &self.city, &self.country],
            q,
        )
    }

    pub fn display_title(&self) -> String {
        if !self.label.trim().is_empty() {
            self.label.trim().to_string()
        } else if !self.full_name.trim().is_empty() {
            self.full_name.trim().to_string()
        } else {
            "Saved address".into()
        }
    }

    pub fn display_summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.full_name.trim().is_empty() && self.label.trim() != self.full_name.trim() {
            parts.push(self.full_name.trim());
        }
        if !self.city.trim().is_empty() {
            parts.push(self.city.trim());
        }
        if !self.country.trim().is_empty() {
            parts.push(self.country.trim());
        }
        parts.join(", ")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AddressSecret {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub organization: String,
    #[serde(default)]
    pub street: String,
    #[serde(default)]
    pub street2: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub postal_code: String,
}

#[derive(Clone, Debug, Default)]
pub struct PasswordInput {
    pub site: String,
    pub username: String,
    pub password: String,
    pub note: String,
    pub tier: Tier,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardInput {
    pub label: String,
    pub holder: String,
    pub number: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub cvc: String,
    pub billing_zip: String,
    pub tier: Tier,
}

impl Default for CardInput {
    fn default() -> Self {
        Self {
            label: String::new(),
            holder: String::new(),
            number: String::new(),
            exp_month: 0,
            exp_year: 0,
            cvc: String::new(),
            billing_zip: String::new(),
            tier: Tier::Protected,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AddressInput {
    pub label: String,
    pub full_name: String,
    pub email: String,
    pub phone: String,
    pub organization: String,
    pub street: String,
    pub street2: String,
    pub city: String,
    pub state: String,
    pub postal_code: String,
    pub country: String,
    pub tier: Tier,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DecryptedEntry {
    Password {
        entry: PasswordEntry,
        secret: PasswordSecret,
    },
    Card {
        entry: CardEntry,
        secret: CardSecret,
    },
    Address {
        entry: AddressEntry,
        secret: AddressSecret,
    },
}

impl DecryptedEntry {
    /// The site a password is saved for; `None` for a card or an address.
    pub fn password_site(&self) -> Option<&str> {
        match self {
            DecryptedEntry::Password { entry, .. } => Some(&entry.site),
            _ => None,
        }
    }

    pub fn fill_payload(&self) -> Value {
        match self {
            DecryptedEntry::Password { entry, secret } => json!({
                "kind": "password",
                "username": entry.username,
                "password": secret.password,
            }),
            DecryptedEntry::Card { entry, secret } => json!({
                "kind": "card",
                "holder": entry.holder,
                "number": secret.number,
                "exp_month": entry.exp_month,
                "exp_year": entry.exp_year,
                "cvc": secret.cvc,
                "billing_zip": entry.billing_zip,
            }),
            DecryptedEntry::Address { entry, secret } => json!({
                "kind": "address",
                "full_name": entry.full_name,
                "email": secret.email,
                "phone": secret.phone,
                "organization": secret.organization,
                "street": secret.street,
                "street2": secret.street2,
                "city": entry.city,
                "state": secret.state,
                "postal_code": secret.postal_code,
                "country": entry.country,
            }),
        }
    }

    pub fn agent_json(&self) -> Value {
        match self {
            DecryptedEntry::Password { entry, secret } => json!({
                "id": entry.id,
                "kind": "password",
                "tier": entry.tier,
                "site": entry.display_site(),
                "origin": entry.site,
                "username": entry.username,
                "password": secret.password,
                "note": entry.note,
            }),
            DecryptedEntry::Card { entry, secret } => json!({
                "id": entry.id,
                "kind": "card",
                "tier": entry.tier,
                "label": entry.label,
                "holder": entry.holder,
                "brand": entry.brand,
                "last4": entry.last4,
                "number": secret.number,
                "exp_month": entry.exp_month,
                "exp_year": entry.exp_year,
                "cvc": secret.cvc,
                "billing_zip": entry.billing_zip,
            }),
            DecryptedEntry::Address { entry, secret } => json!({
                "id": entry.id,
                "kind": "address",
                "tier": entry.tier,
                "label": entry.label,
                "full_name": entry.full_name,
                "email": secret.email,
                "phone": secret.phone,
                "organization": secret.organization,
                "street": secret.street,
                "street2": secret.street2,
                "city": entry.city,
                "state": secret.state,
                "postal_code": secret.postal_code,
                "country": entry.country,
            }),
        }
    }
}

/// One candidate shown in Tachyon's autofill dropdown popup.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub id: String,
    pub kind: EntryKind,
    pub title: String,
    pub subtitle: String,
}

/// What Tachyon offers to save or update in its bar under the toolbar.
#[derive(Clone, Debug, PartialEq)]
pub enum SavePrompt {
    NewPassword {
        site: String,
        username: String,
        password: String,
    },
    UpdatePassword {
        id: String,
        site: String,
        username: String,
        password: String,
    },
    NewCard(CardInput),
    UpdateCard {
        id: String,
        card: CardInput,
    },
    NewAddress(AddressInput),
}

impl SavePrompt {
    pub fn headline(&self) -> String {
        let verb = self.primary_label();
        match self {
            // The bar shows the username beside this, in a field.
            SavePrompt::NewPassword { site, .. } | SavePrompt::UpdatePassword { site, .. } => {
                format!("{verb} password for {}?", import::login_db::site_of(site))
            }
            SavePrompt::NewCard(card) | SavePrompt::UpdateCard { card, .. } => {
                let digits = digits_only(&card.number);
                let brand = detect_card_brand(&digits);
                format!("{verb} {}?", mask_card(brand, &last4_of(&digits)))
            }
            SavePrompt::NewAddress(addr) => {
                let summary = if addr.city.is_empty() {
                    addr.street.clone()
                } else {
                    format!("{}, {}", addr.street, addr.city)
                };
                format!("{verb} address {summary}?")
            }
        }
    }

    pub fn primary_label(&self) -> &'static str {
        match self {
            SavePrompt::UpdatePassword { .. } | SavePrompt::UpdateCard { .. } => "Update",
            _ => "Save",
        }
    }

    /// The username and password this would save; `None` for a card or an address.
    pub fn login(&self) -> Option<(&str, &str)> {
        match self {
            SavePrompt::NewPassword {
                username, password, ..
            }
            | SavePrompt::UpdatePassword {
                username, password, ..
            } => Some((username, password)),
            _ => None,
        }
    }

    pub fn never_site(&self) -> Option<&str> {
        match self {
            SavePrompt::NewPassword { site, .. } => Some(import::login_db::site_of(site)),
            _ => None,
        }
    }
}

/// The newest store format this Tachyon reads. A newer store does not open, since saving it here
/// would drop what this version does not know.
const STORE_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default = "store_version")]
    version: u32,
    #[serde(default)]
    migrated_cef: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    migrated_cef_dbs: BTreeSet<String>,
    #[serde(default)]
    passwords: Vec<PasswordEntry>,
    #[serde(default)]
    cards: Vec<CardEntry>,
    #[serde(default)]
    addresses: Vec<AddressEntry>,
    #[serde(default)]
    never_save_sites: BTreeSet<String>,
}

fn store_version() -> u32 {
    STORE_VERSION
}

#[derive(Clone, Debug, Default)]
pub struct MigrationReport {
    pub passwords: usize,
    pub passwords_failed: usize,
    pub cards: usize,
    pub cards_failed: usize,
    /// Cards that came over without their security code.
    pub cvcs_failed: usize,
    /// Errors that kept a database from finishing migration. Unfinished databases run again at the
    /// next start.
    pub errors: Vec<String>,
}

impl MigrationReport {
    pub fn total(&self) -> usize {
        self.passwords + self.cards
    }

    pub fn failed(&self) -> usize {
        self.passwords_failed + self.cards_failed
    }

    fn merge(&mut self, other: Self) {
        let Self {
            passwords,
            passwords_failed,
            cards,
            cards_failed,
            cvcs_failed,
            errors,
        } = other;
        self.passwords += passwords;
        self.passwords_failed += passwords_failed;
        self.cards += cards;
        self.cards_failed += cards_failed;
        self.cvcs_failed += cvcs_failed;
        self.errors.extend(errors);
    }
}

/// What became of the rows of a CSV import.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CsvImport {
    pub added: usize,
    /// Already saved, or twice in the file.
    pub skipped: usize,
    /// Rows without a site or password Tachyon can use.
    pub unusable: usize,
    /// Rows that could not be encrypted. Importing again may work.
    pub failed: usize,
}

impl CsvImport {
    /// The outcome in one line, without a period.
    pub fn summary(&self) -> String {
        let rest = [
            (self.skipped, "already saved"),
            (self.unusable, "without a usable site or password"),
            (self.failed, "could not be encrypted"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect::<Vec<_>>()
        .join(", ");
        if rest.is_empty() {
            format!("Imported {} passwords", self.added)
        } else {
            format!("Imported {} passwords ({rest})", self.added)
        }
    }
}

/// Reads one of CEF's databases into the store.
type CefImport = fn(
    &mut AutofillStore,
    &rusqlite::Connection,
    Option<&import::crypto::Key>,
    &mut MigrationReport,
) -> Result<(), String>;

pub struct AutofillStore {
    key: [u8; 32],
    file: StoreFile,
    dirty: bool,
}

impl AutofillStore {
    /// Opens (or creates) Tachyon's autofill store in `paths`.
    pub fn open(paths: &Paths) -> Result<Self, String> {
        Self::open_with(
            &paths.autofill(),
            &paths.autofill_key(),
            &platform::dpapi_protect,
            &platform::dpapi_unprotect,
        )
    }

    pub fn open_with(
        data_path: &Path,
        key_path: &Path,
        protect: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
        unprotect: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    ) -> Result<Self, String> {
        let key = load_or_create_key(key_path, protect, unprotect)?;
        let file = if data_path.is_file() {
            let bytes = std::fs::read(data_path)
                .map_err(|e| format!("Could not read {}: {e}", data_path.display()))?;
            serde_json::from_slice::<StoreFile>(&bytes)
                .map_err(|e| format!("Could not parse {}: {e}", data_path.display()))?
        } else {
            StoreFile {
                version: STORE_VERSION,
                ..Default::default()
            }
        };
        if file.version > STORE_VERSION {
            return Err(format!(
                "{} was saved by a newer Tachyon (format {}, this one reads up to {STORE_VERSION}). Update Tachyon to use it.",
                data_path.display(),
                file.version
            ));
        }
        Ok(Self {
            key,
            file,
            dirty: false,
        })
    }

    pub fn save_if_dirty(&mut self, paths: &Paths) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        self.save_to(&paths.autofill())
    }

    pub fn save_to(&mut self, data_path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.file)
            .map_err(|e| format!("Could not encode autofill store: {e}"))?;
        write_atomic(data_path, &bytes)
            .map_err(|e| format!("Could not save {}: {e}", data_path.display()))?;
        self.dirty = false;
        Ok(())
    }

    pub fn passwords(&self) -> &[PasswordEntry] {
        &self.file.passwords
    }

    pub fn cards(&self) -> &[CardEntry] {
        &self.file.cards
    }

    pub fn addresses(&self) -> &[AddressEntry] {
        &self.file.addresses
    }

    pub fn migrated_cef(&self) -> bool {
        self.file.migrated_cef
    }

    pub fn never_save_sites(&self) -> impl Iterator<Item = &str> {
        self.file.never_save_sites.iter().map(String::as_str)
    }

    pub fn never_save_site(&mut self, site: &str) {
        let host = normalize_host(site);
        if !host.is_empty() && self.file.never_save_sites.insert(host) {
            self.dirty = true;
        }
    }

    pub fn remove_never_save_site(&mut self, site: &str) -> bool {
        let host = normalize_host(site);
        if !host.is_empty() && self.file.never_save_sites.remove(&host) {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn is_never_save(&self, site: &str) -> bool {
        let host = normalize_host(site);
        !host.is_empty() && self.file.never_save_sites.contains(&host)
    }

    /// `input` as the entry `id`, checked and encrypted.
    fn password_entry(&self, id: String, input: PasswordInput) -> Result<PasswordEntry, String> {
        let site = normalize_site(&input.site);
        if site.is_empty() {
            return Err("Enter a site for the password".into());
        }
        if input.password.is_empty() {
            return Err("Enter a password".into());
        }
        let secret = PasswordSecret {
            password: input.password,
        };
        Ok(PasswordEntry {
            secret_enc: seal(&self.key, EntryKind::Password, &id, &secret)?,
            id,
            site,
            username: input.username.trim().to_string(),
            note: input.note.trim().to_string(),
            tier: input.tier,
            updated_at: now_secs(),
        })
    }

    pub fn add_password(&mut self, input: PasswordInput) -> Result<String, String> {
        let entry = self.password_entry(new_id("pw")?, input)?;
        let id = entry.id.clone();
        self.file
            .never_save_sites
            .remove(&normalize_host(&entry.site));
        self.file.passwords.push(entry);
        self.sort_passwords();
        self.dirty = true;
        Ok(id)
    }

    pub fn update_password(&mut self, id: &str, input: PasswordInput) -> Result<(), String> {
        let entry = self.password_entry(id.to_string(), input)?;
        *self
            .file
            .passwords
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("No saved password with id {id}"))? = entry;
        self.sort_passwords();
        self.dirty = true;
        Ok(())
    }

    /// `input` as the entry `id`, checked and encrypted.
    fn card_entry(&self, id: String, input: CardInput) -> Result<CardEntry, String> {
        let digits = digits_only(&input.number);
        if digits.is_empty() {
            return Err("Enter a card number".into());
        }
        if input.exp_month > 12 {
            return Err("Expiration month must be 1 to 12".into());
        }
        let brand = detect_card_brand(&digits).to_string();
        let last4 = last4_of(&digits);
        let secret = CardSecret {
            number: digits,
            cvc: digits_only(&input.cvc),
        };
        Ok(CardEntry {
            secret_enc: seal(&self.key, EntryKind::Card, &id, &secret)?,
            id,
            label: input.label.trim().to_string(),
            holder: input.holder.trim().to_string(),
            brand,
            last4,
            exp_month: input.exp_month,
            exp_year: normalize_year(input.exp_year),
            billing_zip: input.billing_zip.trim().to_string(),
            tier: input.tier,
            updated_at: now_secs(),
        })
    }

    pub fn add_card(&mut self, input: CardInput) -> Result<String, String> {
        let entry = self.card_entry(new_id("card")?, input)?;
        let id = entry.id.clone();
        self.file.cards.push(entry);
        self.dirty = true;
        Ok(id)
    }

    pub fn update_card(&mut self, id: &str, input: CardInput) -> Result<(), String> {
        let entry = self.card_entry(id.to_string(), input)?;
        *self
            .file
            .cards
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| format!("No saved card with id {id}"))? = entry;
        self.dirty = true;
        Ok(())
    }

    /// `input` as the entry `id`, checked and encrypted.
    fn address_entry(&self, id: String, input: AddressInput) -> Result<AddressEntry, String> {
        if input.full_name.trim().is_empty()
            && input.street.trim().is_empty()
            && input.email.trim().is_empty()
        {
            return Err("Enter at least a name, email, or street address".into());
        }
        let secret = AddressSecret {
            email: input.email.trim().to_string(),
            phone: input.phone.trim().to_string(),
            organization: input.organization.trim().to_string(),
            street: input.street.trim().to_string(),
            street2: input.street2.trim().to_string(),
            state: input.state.trim().to_string(),
            postal_code: input.postal_code.trim().to_string(),
        };
        Ok(AddressEntry {
            secret_enc: seal(&self.key, EntryKind::Address, &id, &secret)?,
            id,
            label: input.label.trim().to_string(),
            full_name: input.full_name.trim().to_string(),
            city: input.city.trim().to_string(),
            country: input.country.trim().to_string(),
            tier: input.tier,
            updated_at: now_secs(),
        })
    }

    pub fn add_address(&mut self, input: AddressInput) -> Result<String, String> {
        let entry = self.address_entry(new_id("addr")?, input)?;
        let id = entry.id.clone();
        self.file.addresses.push(entry);
        self.dirty = true;
        Ok(id)
    }

    pub fn update_address(&mut self, id: &str, input: AddressInput) -> Result<(), String> {
        let entry = self.address_entry(id.to_string(), input)?;
        *self
            .file
            .addresses
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or_else(|| format!("No saved address with id {id}"))? = entry;
        self.dirty = true;
        Ok(())
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.file.passwords.len() + self.file.cards.len() + self.file.addresses.len();
        self.file.passwords.retain(|p| p.id != id);
        self.file.cards.retain(|c| c.id != id);
        self.file.addresses.retain(|a| a.id != id);
        let after = self.file.passwords.len() + self.file.cards.len() + self.file.addresses.len();
        if after < before {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn set_tier(&mut self, id: &str, tier: Tier) -> bool {
        if let Some(p) = self.file.passwords.iter_mut().find(|p| p.id == id) {
            if p.tier != tier {
                p.tier = tier;
                self.dirty = true;
            }
            return true;
        }
        if let Some(c) = self.file.cards.iter_mut().find(|c| c.id == id) {
            if c.tier != tier {
                c.tier = tier;
                self.dirty = true;
            }
            return true;
        }
        if let Some(a) = self.file.addresses.iter_mut().find(|a| a.id == id) {
            if a.tier != tier {
                a.tier = tier;
                self.dirty = true;
            }
            return true;
        }
        false
    }

    /// Metadata lookup for tier enforcement and approval prompt text.
    pub fn describe(&self, id: &str) -> Option<(EntryKind, Tier, String)> {
        if let Some(p) = self.file.passwords.iter().find(|p| p.id == id) {
            let label = if p.username.is_empty() {
                format!("password for {}", p.display_site())
            } else {
                format!("password for {} on {}", p.username, p.display_site())
            };
            return Some((EntryKind::Password, p.tier, label));
        }
        if let Some(c) = self.file.cards.iter().find(|c| c.id == id) {
            return Some((
                EntryKind::Card,
                c.tier,
                format!("card {}", c.display_name()),
            ));
        }
        if let Some(a) = self.file.addresses.iter().find(|a| a.id == id) {
            return Some((
                EntryKind::Address,
                a.tier,
                format!("address {}", a.display_title()),
            ));
        }
        None
    }

    pub fn decrypt_password(&self, id: &str) -> Option<PasswordSecret> {
        let entry = self.file.passwords.iter().find(|p| p.id == id)?;
        open(&self.key, EntryKind::Password, &entry.id, &entry.secret_enc).ok()
    }

    pub fn decrypt_card(&self, id: &str) -> Option<CardSecret> {
        let entry = self.file.cards.iter().find(|c| c.id == id)?;
        open(&self.key, EntryKind::Card, &entry.id, &entry.secret_enc).ok()
    }

    pub fn decrypt_address(&self, id: &str) -> Option<AddressSecret> {
        let entry = self.file.addresses.iter().find(|a| a.id == id)?;
        open(&self.key, EntryKind::Address, &entry.id, &entry.secret_enc).ok()
    }

    pub fn decrypt(&self, id: &str) -> Result<DecryptedEntry, String> {
        if let Some(entry) = self.file.passwords.iter().find(|p| p.id == id) {
            let secret = open(&self.key, EntryKind::Password, &entry.id, &entry.secret_enc)?;
            return Ok(DecryptedEntry::Password {
                entry: entry.clone(),
                secret,
            });
        }
        if let Some(entry) = self.file.cards.iter().find(|c| c.id == id) {
            let secret = open(&self.key, EntryKind::Card, &entry.id, &entry.secret_enc)?;
            return Ok(DecryptedEntry::Card {
                entry: entry.clone(),
                secret,
            });
        }
        if let Some(entry) = self.file.addresses.iter().find(|a| a.id == id) {
            let secret = open(&self.key, EntryKind::Address, &entry.id, &entry.secret_enc)?;
            return Ok(DecryptedEntry::Address {
                entry: entry.clone(),
                secret,
            });
        }
        Err(format!("No autofill entry with id {id}"))
    }

    /// Suggestions for a focused page input on `page_url`.
    pub fn suggestions(&self, page_url: &str, category: EntryKind, query: &str) -> Vec<Suggestion> {
        let q = query.trim().to_ascii_lowercase();
        match category {
            EntryKind::Password => {
                let page_host = normalize_host(page_url);
                let mut matched: Vec<(u8, &PasswordEntry)> = self
                    .file
                    .passwords
                    .iter()
                    .filter_map(|p| {
                        let score = host_match_score(&page_host, &p.site);
                        let found = score > 0 && any_contains(&[&p.username, p.display_site()], &q);
                        found.then_some((score, p))
                    })
                    .collect();
                matched.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
                        .then_with(|| a.1.username.cmp(&b.1.username))
                });
                matched
                    .into_iter()
                    .map(|(_, p)| Suggestion {
                        id: p.id.clone(),
                        kind: EntryKind::Password,
                        title: if p.username.is_empty() {
                            p.display_site().to_string()
                        } else {
                            p.username.clone()
                        },
                        subtitle: p.display_site().to_string(),
                    })
                    .collect()
            }
            EntryKind::Card => self
                .file
                .cards
                .iter()
                .filter(|c| c.matches(&q))
                .map(|c| {
                    let exp = c.expiry_text();
                    let subtitle = match (c.holder.is_empty(), exp.is_empty()) {
                        (false, false) => format!("{}, {}", c.holder, exp),
                        (false, true) => c.holder.clone(),
                        (true, false) => exp,
                        (true, true) => c.brand.clone(),
                    };
                    Suggestion {
                        id: c.id.clone(),
                        kind: EntryKind::Card,
                        title: c.display_name(),
                        subtitle,
                    }
                })
                .collect(),
            EntryKind::Address => self
                .file
                .addresses
                .iter()
                .filter(|a| a.matches(&q))
                .map(|a| Suggestion {
                    id: a.id.clone(),
                    kind: EntryKind::Address,
                    title: a.display_title(),
                    subtitle: a.display_summary(),
                })
                .collect(),
        }
    }

    /// Whether a login is saved for the site of `page_url`.
    pub fn has_password_for(&self, page_url: &str) -> bool {
        let page_host = normalize_host(page_url);
        self.file
            .passwords
            .iter()
            .any(|p| host_match_score(&page_host, &p.site) > 0)
    }

    /// Best matching entry ID for an agent `autofill` fill call when `id` is omitted.
    pub fn best_match(&self, page_url: &str, kind: EntryKind) -> Option<String> {
        self.suggestions(page_url, kind, "")
            .into_iter()
            .next()
            .map(|s| s.id)
    }

    /// Lists entries as metadata JSON for the MCP `autofill` tool (never includes raw secrets).
    pub fn list_for_agent(
        &self,
        kind: Option<EntryKind>,
        site: Option<&str>,
        query: Option<&str>,
    ) -> Value {
        let q = query.unwrap_or("").trim().to_ascii_lowercase();
        let mut items = Vec::new();
        if kind.is_none() || kind == Some(EntryKind::Password) {
            let site_host = site.filter(|s| !s.trim().is_empty()).map(normalize_host);
            let mut matched: Vec<(u8, &PasswordEntry)> = self
                .file
                .passwords
                .iter()
                .filter_map(|p| {
                    let score = site_host
                        .as_deref()
                        .map_or(1, |host| host_match_score(host, &p.site));
                    (score > 0 && p.matches(&q)).then_some((score, p))
                })
                .collect();
            matched.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.display_site().cmp(b.1.display_site()))
                    .then_with(|| a.1.username.cmp(&b.1.username))
            });
            for (_, p) in matched {
                items.push(json!({
                    "id": p.id,
                    "kind": "password",
                    "tier": p.tier,
                    "site": p.display_site(),
                    "origin": p.site,
                    "username": p.username,
                    "note": p.note,
                }));
            }
        }
        if kind.is_none() || kind == Some(EntryKind::Card) {
            for c in self.file.cards.iter().filter(|c| c.matches(&q)) {
                items.push(json!({
                    "id": c.id,
                    "kind": "card",
                    "tier": c.tier,
                    "label": c.label,
                    "holder": c.holder,
                    "brand": c.brand,
                    "last4": c.last4,
                    "exp_month": c.exp_month,
                    "exp_year": c.exp_year,
                    "billing_zip": c.billing_zip,
                }));
            }
        }
        if kind.is_none() || kind == Some(EntryKind::Address) {
            for a in self.file.addresses.iter().filter(|a| a.matches(&q)) {
                items.push(json!({
                    "id": a.id,
                    "kind": "address",
                    "tier": a.tier,
                    "label": a.label,
                    "full_name": a.full_name,
                    "city": a.city,
                    "country": a.country,
                }));
            }
        }
        let mut out = json!({
            "count": items.len(),
            "entries": items,
        });
        if (kind.is_none() || kind == Some(EntryKind::Password))
            && !self.file.never_save_sites.is_empty()
        {
            out["never_save_sites"] = json!(self.file.never_save_sites);
        }
        out
    }

    /// Evaluates a login captured from a web page and returns a Save/Update prompt if warranted.
    pub fn check_captured_password(
        &self,
        origin: &str,
        username: &str,
        password: &str,
    ) -> Option<SavePrompt> {
        let site = normalize_site(origin);
        let username = username.trim();
        if site.is_empty() || password.trim().is_empty() || self.is_never_save(&site) {
            return None;
        }
        let is_saved = |p: &PasswordEntry| {
            self.decrypt_password(&p.id)
                .is_some_and(|s| s.password == password)
        };
        // A form without a username, such as a password change, is about the login saved here
        // when there is only one.
        let mut username = username;
        if username.is_empty() {
            let here: Vec<_> = self.logins_of(&site).collect();
            if here.iter().any(|p| is_saved(p)) {
                return None;
            }
            if let [only] = here[..] {
                username = &only.username;
            }
        }
        if self
            .logins_of(&site)
            .any(|p| p.username.eq_ignore_ascii_case(username) && is_saved(p))
        {
            return None;
        }
        Some(self.password_prompt(site, username, password))
    }

    /// Logins saved for exactly this host, give or take a leading `www.`.
    fn logins_of<'a>(&'a self, site: &str) -> impl Iterator<Item = &'a PasswordEntry> + use<'a> {
        let host = normalize_host(site);
        self.file
            .passwords
            .iter()
            .filter(move |p| host_match_score(&host, &p.site) >= 2)
    }

    /// Updates the login this username already has on `site`, or the one saved with the same
    /// password before its username was known; anything else is a new login.
    fn password_prompt(&self, site: String, username: &str, password: &str) -> SavePrompt {
        let username = username.trim();
        let existing = self
            .logins_of(&site)
            .find(|p| p.username.eq_ignore_ascii_case(username))
            .or_else(|| {
                self.logins_of(&site).find(|p| {
                    p.username.is_empty()
                        && self
                            .decrypt_password(&p.id)
                            .is_some_and(|s| s.password == password)
                })
            });
        let (username, password) = (username.to_string(), password.to_string());
        match existing.map(|p| (p.id.clone(), p.site.clone())) {
            Some((id, saved_site)) => SavePrompt::UpdatePassword {
                id,
                site: if normalize_host(&saved_site) == normalize_host(&site) {
                    site
                } else {
                    saved_site
                },
                username,
                password,
            },
            None => SavePrompt::NewPassword {
                site,
                username,
                password,
            },
        }
    }

    /// The same offer after the user corrected its username.
    pub fn with_username(&self, prompt: &SavePrompt, username: &str) -> Option<SavePrompt> {
        match prompt {
            SavePrompt::NewPassword { site, password, .. }
            | SavePrompt::UpdatePassword { site, password, .. } => {
                Some(self.password_prompt(site.clone(), username, password))
            }
            _ => None,
        }
    }

    /// Evaluates a payment card captured from a checkout form.
    pub fn check_captured_card(&self, mut card: CardInput) -> Option<SavePrompt> {
        let digits = digits_only(&card.number);
        if digits.len() < 13 || digits.len() > 19 || !luhn_valid(&digits) {
            return None;
        }
        card.number = digits.clone();
        card.exp_year = normalize_year(card.exp_year);
        card.tier = Tier::Protected;
        for existing in &self.file.cards {
            if let Some(secret) = self.decrypt_card(&existing.id) {
                if secret.number == digits {
                    let same = (card.exp_month == 0 || existing.exp_month == card.exp_month)
                        && (card.exp_year == 0 || existing.exp_year == card.exp_year)
                        && (card.holder.is_empty() || existing.holder == card.holder)
                        && (card.cvc.is_empty() || secret.cvc == digits_only(&card.cvc));
                    if same {
                        return None;
                    }
                    if card.label.is_empty() {
                        card.label = existing.label.clone();
                    }
                    if card.holder.is_empty() {
                        card.holder = existing.holder.clone();
                    }
                    if card.exp_month == 0 {
                        card.exp_month = existing.exp_month;
                    }
                    if card.exp_year == 0 {
                        card.exp_year = existing.exp_year;
                    }
                    if card.cvc.is_empty() {
                        card.cvc = secret.cvc;
                    }
                    if card.billing_zip.is_empty() {
                        card.billing_zip = existing.billing_zip.clone();
                    }
                    card.tier = existing.tier;
                    return Some(SavePrompt::UpdateCard {
                        id: existing.id.clone(),
                        card,
                    });
                }
            }
        }
        Some(SavePrompt::NewCard(card))
    }

    /// Evaluates a shipping/billing address captured from a form.
    pub fn check_captured_address(&self, addr: AddressInput) -> Option<SavePrompt> {
        if addr.street.trim().is_empty()
            || (addr.city.trim().is_empty() && addr.postal_code.trim().is_empty())
        {
            return None;
        }
        let street = addr.street.trim().to_ascii_lowercase();
        let city = addr.city.trim().to_ascii_lowercase();
        for existing in &self.file.addresses {
            if let Some(secret) = self.decrypt_address(&existing.id) {
                if secret.street.trim().to_ascii_lowercase() == street
                    && existing.city.trim().to_ascii_lowercase() == city
                {
                    return None;
                }
            }
        }
        Some(SavePrompt::NewAddress(addr))
    }

    /// Applies an accepted [`SavePrompt`] into the store.
    pub fn apply_prompt(&mut self, prompt: SavePrompt) -> Result<String, String> {
        match prompt {
            SavePrompt::NewPassword {
                site,
                username,
                password,
            } => self.add_password(PasswordInput {
                site,
                username,
                password,
                note: String::new(),
                tier: Tier::Agent,
            }),
            SavePrompt::UpdatePassword {
                id,
                site,
                username,
                password,
            } => {
                let (note, tier) = self
                    .file
                    .passwords
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| (p.note.clone(), p.tier))
                    .ok_or_else(|| format!("No saved password with id {id}"))?;
                self.update_password(
                    &id,
                    PasswordInput {
                        site,
                        username,
                        password,
                        note,
                        tier,
                    },
                )?;
                Ok(id)
            }
            SavePrompt::NewCard(card) => self.add_card(card),
            SavePrompt::UpdateCard { id, card } => {
                self.update_card(&id, card)?;
                Ok(id)
            }
            SavePrompt::NewAddress(addr) => self.add_address(addr),
        }
    }

    /// Imports user-exported CSV logins directly into Tachyon's live store (no restart required).
    pub fn import_csv_logins(&mut self, logins: &[import::ImportedLogin]) -> CsvImport {
        let mut out = CsvImport::default();
        let mut seen: BTreeSet<(String, String)> = self
            .file
            .passwords
            .iter()
            .map(|p| (normalize_host(&p.site), p.username.to_ascii_lowercase()))
            .collect();
        for login in logins {
            let site = normalize_site(&login.origin);
            let host = normalize_host(&site);
            if host.is_empty() || login.password.is_empty() {
                out.unusable += 1;
                continue;
            }
            let key = (host, login.username.trim().to_ascii_lowercase());
            if seen.contains(&key) {
                out.skipped += 1;
                continue;
            }
            match self.add_password(PasswordInput {
                site,
                username: login.username.clone(),
                password: login.password.clone(),
                note: String::new(),
                tier: Tier::Agent,
            }) {
                Ok(_) => {
                    seen.insert(key);
                    out.added += 1;
                }
                Err(e) => {
                    log!("could not import a CSV password: {e}");
                    out.failed += 1;
                }
            }
        }
        out
    }

    /// One-time non-destructive migration of saved logins and cards from CEF's `Login Data` and
    /// `Web Data`. Uses copies so it works even while CEF holds locks. A database that could not
    /// finish migrating is tried again at the next start without re-importing one that already
    /// finished; single entries that could not be decoded are not retried.
    pub fn migrate_cef(&mut self, paths: &Paths) -> MigrationReport {
        self.migrate_cef_from(
            &paths.webview_data(),
            &paths.root.join("autofill-migrate-tmp"),
            &platform::dpapi_unprotect,
        )
    }

    fn migrate_cef_from(
        &mut self,
        data: &Path,
        scratch: &Path,
        unprotect: import::Unprotect,
    ) -> MigrationReport {
        let mut report = MigrationReport::default();
        if self.file.migrated_cef {
            return report;
        }
        let key = import::crypto::key_from_local_state(&data.join("Local State"), unprotect);
        let databases: [(&str, CefImport); 2] = [
            ("Login Data", Self::import_cef_logins),
            ("Web Data", Self::import_cef_cards),
        ];
        for (name, read) in databases {
            if self.file.migrated_cef_dbs.contains(name) {
                continue;
            }
            let db = data.join("Default").join(name);
            match db_file_state(std::fs::metadata(&db)) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    report.errors.push(format!("{name}: {e}"));
                    continue;
                }
            }
            let mut staged = Self {
                key: self.key,
                file: self.file.clone(),
                dirty: self.dirty,
            };
            let mut db_report = MigrationReport::default();
            let result = import::copy_db(&db, scratch, name)
                .and_then(|copy| import::open_db(&copy))
                .and_then(|conn| read(&mut staged, &conn, key.as_ref(), &mut db_report));
            match result {
                Ok(()) => {
                    if staged.file.migrated_cef_dbs.insert(name.to_string()) {
                        staged.dirty = true;
                    }
                    self.file = staged.file;
                    self.dirty = staged.dirty;
                    report.merge(db_report);
                }
                Err(e) => report.errors.push(format!("{name}: {e}")),
            }
        }
        let _ = std::fs::remove_dir_all(scratch);
        if report.errors.is_empty() {
            self.file.migrated_cef = true;
            self.file.migrated_cef_dbs.clear();
            self.dirty = true;
        }
        report
    }

    fn import_cef_logins(
        &mut self,
        conn: &rusqlite::Connection,
        key: Option<&import::crypto::Key>,
        report: &mut MigrationReport,
    ) -> Result<(), String> {
        if !has_table(conn, "logins")? {
            return Ok(());
        }
        let mut stmt = conn
            .prepare(
                "SELECT signon_realm, username_value, password_value, blacklisted_by_user FROM logins",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, Option<Vec<u8>>>(2)?.unwrap_or_default(),
                    row.get::<_, i64>(3).unwrap_or(0),
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut seen: BTreeSet<(String, String)> = self
            .file
            .passwords
            .iter()
            .map(|p| (normalize_host(&p.site), p.username.to_ascii_lowercase()))
            .collect();
        let mut locked = 0;
        for row in rows {
            let Some((realm, username, blob, blacklisted)) = readable(row)? else {
                report.passwords_failed += 1;
                continue;
            };
            if blacklisted != 0 {
                self.never_save_site(&realm);
                continue;
            }
            if blob.is_empty() {
                continue;
            }
            let Some(key) = key else {
                locked += 1;
                continue;
            };
            let Some(password) = decrypt_cef(key, &blob) else {
                report.passwords_failed += 1;
                continue;
            };
            if password.is_empty() {
                continue;
            }
            let site = normalize_site(&realm);
            let k = (normalize_host(&site), username.trim().to_ascii_lowercase());
            if k.0.is_empty() || seen.contains(&k) {
                continue;
            }
            match self.add_password(PasswordInput {
                site,
                username,
                password,
                note: String::new(),
                tier: Tier::Agent,
            }) {
                Ok(_) => {
                    seen.insert(k);
                    report.passwords += 1;
                }
                Err(e) => {
                    log!("could not migrate a CEF password: {e}");
                    report.passwords_failed += 1;
                    return Err(e);
                }
            }
        }
        without_key(locked, &mut report.passwords_failed)
    }

    fn import_cef_cards(
        &mut self,
        conn: &rusqlite::Connection,
        key: Option<&import::crypto::Key>,
        report: &mut MigrationReport,
    ) -> Result<(), String> {
        if !has_table(conn, "credit_cards")? {
            return Ok(());
        }
        let mut cvcs = std::collections::HashMap::<String, String>::new();
        if let Some(key) = key {
            if has_table(conn, "local_stored_cvc")? {
                let mut stmt = conn
                    .prepare("SELECT guid, value_encrypted FROM local_stored_cvc")
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default(),
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let cvc = readable(row)?
                        .and_then(|(guid, blob)| Some((guid, decrypt_cef(key, &blob)?)));
                    match cvc {
                        Some((guid, cvc)) => {
                            cvcs.insert(guid, digits_only(&cvc));
                        }
                        None => report.cvcs_failed += 1,
                    }
                }
            }
        }
        let mut stmt = conn
            .prepare(
                "SELECT guid, name_on_card, expiration_month, expiration_year, card_number_encrypted, nickname FROM credit_cards",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, i64>(2).unwrap_or(0),
                    row.get::<_, i64>(3).unwrap_or(0),
                    row.get::<_, Option<Vec<u8>>>(4)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                ))
            })
            .map_err(|e| e.to_string())?;
        // Skip cards already in the store.
        let mut saved: BTreeSet<(String, u8, u16)> = self
            .file
            .cards
            .iter()
            .filter_map(|c| {
                let number = self.decrypt_card(&c.id)?.number;
                Some((number, c.exp_month, c.exp_year))
            })
            .collect();
        let mut locked = 0;
        for row in rows {
            let Some((guid, holder, month, year, blob, nickname)) = readable(row)? else {
                report.cards_failed += 1;
                continue;
            };
            if blob.is_empty() {
                continue;
            }
            let Some(key) = key else {
                locked += 1;
                continue;
            };
            let Some(number) = decrypt_cef(key, &blob) else {
                report.cards_failed += 1;
                continue;
            };
            let number = digits_only(&number);
            let exp_month = u8::try_from(month.clamp(0, 12)).unwrap_or(0);
            let exp_year = normalize_year(u16::try_from(year.clamp(0, 9999)).unwrap_or(0));
            let card_key = (number.clone(), exp_month, exp_year);
            if number.is_empty() || saved.contains(&card_key) {
                continue;
            }
            match self.add_card(CardInput {
                label: nickname,
                holder,
                number,
                exp_month,
                exp_year,
                cvc: cvcs.remove(&guid).unwrap_or_default(),
                billing_zip: String::new(),
                tier: Tier::Protected,
            }) {
                Ok(_) => {
                    saved.insert(card_key);
                    report.cards += 1;
                }
                Err(e) => {
                    log!("could not migrate a CEF card: {e}");
                    report.cards_failed += 1;
                    return Err(e);
                }
            }
        }
        without_key(locked, &mut report.cards_failed)
    }

    fn sort_passwords(&mut self) {
        self.file.passwords.sort_by(|a, b| {
            a.display_site()
                .to_ascii_lowercase()
                .cmp(&b.display_site().to_ascii_lowercase())
                .then_with(|| {
                    a.username
                        .to_ascii_lowercase()
                        .cmp(&b.username.to_ascii_lowercase())
                })
        });
    }
}

// Reading CEF's databases

/// Distinguishes a present database file (`Ok(true)`), a missing or non-file path (`Ok(false)`),
/// and metadata errors that must keep migration from marking complete (`Err`).
fn db_file_state(meta: std::io::Result<std::fs::Metadata>) -> Result<bool, String> {
    match meta {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

fn has_table(conn: &rusqlite::Connection, name: &str) -> Result<bool, String> {
    conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")
        .and_then(|mut stmt| stmt.exists([name]))
        .map_err(|e| e.to_string())
}

/// One row, or None when its own values make no sense. An error is the database's, and ends the
/// read.
fn readable<T>(row: rusqlite::Result<T>) -> Result<Option<T>, String> {
    match row {
        Ok(row) => Ok(Some(row)),
        Err(e @ rusqlite::Error::SqliteFailure(..)) => Err(e.to_string()),
        Err(e) => {
            log!("could not read a CEF autofill entry: {e}");
            Ok(None)
        }
    }
}

fn decrypt_cef(key: &import::crypto::Key, blob: &[u8]) -> Option<String> {
    String::from_utf8(import::crypto::decrypt_v10(key, blob)?).ok()
}

/// Accounts for the `locked` entries read without CEF's key. Windows may hand the key out at the
/// next start; elsewhere Tachyon has no way to get it, so trying again is no use.
fn without_key(locked: usize, failed: &mut usize) -> Result<(), String> {
    if locked > 0 && cfg!(windows) {
        return Err(format!(
            "The key that unlocks {locked} entries could not be read"
        ));
    }
    *failed += locked;
    Ok(())
}

// Key management & authenticated encryption

fn load_or_create_key(
    key_path: &Path,
    protect: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    unprotect: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
) -> Result<[u8; 32], String> {
    if key_path.is_file() {
        let bytes =
            std::fs::read(key_path).map_err(|e| format!("Could not read autofill key: {e}"))?;
        let raw = if let Some(rest) = bytes.strip_prefix(b"DPAPI") {
            unprotect(rest).ok_or("Could not unlock autofill key with Windows DPAPI")?
        } else if let Some(rest) = bytes.strip_prefix(b"RAW") {
            rest.to_vec()
        } else {
            return Err("Unrecognized autofill key format".into());
        };
        return raw
            .try_into()
            .map_err(|_| "Invalid autofill key length".to_string());
    }
    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key).map_err(|e| format!("Could not generate autofill key: {e}"))?;
    let wrapped = if let Some(dpapi) = protect(&key) {
        let mut out = b"DPAPI".to_vec();
        out.extend_from_slice(&dpapi);
        out
    } else if cfg!(windows) {
        return Err("Windows DPAPI could not protect the autofill key".into());
    } else {
        let mut out = b"RAW".to_vec();
        out.extend_from_slice(&key);
        out
    };
    if let Some(parent) = key_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    write_atomic(key_path, &wrapped).map_err(|e| format!("Could not save autofill key: {e}"))?;
    Ok(key)
}

fn aad(kind: EntryKind, id: &str) -> Vec<u8> {
    format!("tachyon-autofill-v1\0{}\0{id}", kind.as_str()).into_bytes()
}

fn seal<T: Serialize>(
    key: &[u8; 32],
    kind: EntryKind,
    id: &str,
    secret: &T,
) -> Result<String, String> {
    let plaintext =
        serde_json::to_vec(secret).map_err(|e| format!("Could not encode autofill secret: {e}"))?;
    let mut nonce = [0u8; 12];
    getrandom::getrandom(&mut nonce).map_err(|e| format!("Could not generate nonce: {e}"))?;
    let cipher = Aes256Gcm::new(key.into());
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad(kind, id),
            },
        )
        .map_err(|_| "Could not encrypt autofill secret")?;
    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

fn open<T: for<'de> Deserialize<'de>>(
    key: &[u8; 32],
    kind: EntryKind,
    id: &str,
    encoded: &str,
) -> Result<T, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "Corrupted autofill secret")?;
    if bytes.len() < 12 + 16 {
        return Err("Corrupted autofill secret".into());
    }
    let (nonce, ciphertext) = bytes.split_at(12);
    let cipher = Aes256Gcm::new(key.into());
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: &aad(kind, id),
            },
        )
        .map_err(|_| "Could not decrypt autofill secret")?;
    serde_json::from_slice(&plaintext).map_err(|_| "Corrupted autofill secret".into())
}

fn new_id(prefix: &str) -> Result<String, String> {
    let mut bytes = [0u8; 8];
    getrandom::getrandom(&mut bytes).map_err(|e| format!("Could not generate an entry id: {e}"))?;
    let mut hex = String::with_capacity(prefix.len() + 1 + 16);
    hex.push_str(prefix);
    hex.push('_');
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// The shortest password a page may limit its field to and still get one suggested.
pub const MIN_GENERATED: usize = 8;

/// A strong random password for a field that takes at most `max_length` characters (0: any).
/// It has each kind of character sites ask for, and none that are easily mistaken when read.
pub fn generate_password(max_length: usize) -> Result<String, String> {
    const KINDS: [&[u8]; 4] = [
        b"abcdefghijkmnpqrstuvwxyz",
        b"ABCDEFGHJKLMNPQRSTUVWXYZ",
        b"23456789",
        b"-_.!",
    ];
    // Evenly spread over 0..n: a byte past the last whole multiple of n is drawn again.
    fn below(n: usize) -> Result<usize, String> {
        loop {
            let mut byte = [0u8; 1];
            getrandom::getrandom(&mut byte).map_err(|e| format!("No random numbers: {e}"))?;
            let byte = usize::from(byte[0]);
            if byte < 256 - 256 % n {
                return Ok(byte % n);
            }
        }
    }
    let length = match max_length {
        0 => 20,
        max => max.clamp(MIN_GENERATED, 20),
    };
    let all = KINDS.concat();
    let mut out = Vec::with_capacity(length);
    for i in 0..length {
        let from = KINDS.get(i).copied().unwrap_or(&all);
        out.push(char::from(from[below(from.len())?]));
    }
    for i in (1..length).rev() {
        out.swap(i, below(i + 1)?);
    }
    Ok(out.into_iter().collect())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// Domain, card, and formatting helpers

pub fn normalize_site(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(origin) = import::origin_of(trimmed) {
        return format!("{origin}/");
    }
    let candidate = format!("https://{trimmed}");
    if let Some(origin) = import::origin_of(&candidate) {
        return format!("{origin}/");
    }
    trimmed.to_string()
}

pub fn normalize_host(url_or_host: &str) -> String {
    let trimmed = url_or_host.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let host = if trimmed.contains("://") {
        url::Url::parse(trimmed)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default()
    } else {
        url::Url::parse(&format!("https://{trimmed}"))
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default()
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// Scores how well a saved login site matches the current page URL:
/// 3 = exact host, 2 = same host ignoring leading `www.`, 1 = same registrable domain, 0 = none.
pub fn site_match_score(page_url: &str, saved_site: &str) -> u8 {
    host_match_score(&normalize_host(page_url), saved_site)
}

/// [`site_match_score`] for a page host that went through [`normalize_host`] once, for checking it
/// against many sites.
fn host_match_score(a: &str, saved_site: &str) -> u8 {
    let b = normalize_host(saved_site);
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    if a == b {
        return 3;
    }
    let aw = a.strip_prefix("www.").unwrap_or(a);
    let bw = b.strip_prefix("www.").unwrap_or(&b);
    if aw == bw {
        return 2;
    }
    match (registrable_domain(a), registrable_domain(&b)) {
        (Some(ra), Some(rb)) if ra == rb => 1,
        _ => 0,
    }
}

fn registrable_domain(host: &str) -> Option<String> {
    if host.is_empty() || host == "localhost" || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    if labels.len() < 2 {
        return None;
    }
    const MULTI_TLD: &[&str] = &[
        "co.uk", "org.uk", "ac.uk", "gov.uk", "com.au", "net.au", "org.au", "co.jp", "ne.jp",
        "or.jp", "com.br", "com.cn", "co.kr", "co.nz", "co.in", "com.mx", "com.tr", "com.tw",
        "com.hk", "com.sg", "co.za", "co.il", "com.ar", "com.pl", "com.ua",
    ];
    let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if labels.len() >= 3 && MULTI_TLD.contains(&last2.as_str()) {
        Some(format!("{}.{last2}", labels[labels.len() - 3]))
    } else {
        Some(last2)
    }
}

pub fn digits_only(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

pub fn last4_of(digits: &str) -> String {
    let n = digits.len();
    digits[n.saturating_sub(4)..].to_string()
}

pub fn normalize_year(year: u16) -> u16 {
    if year > 0 && year < 100 {
        2000 + year
    } else {
        year
    }
}

pub fn detect_card_brand(digits: &str) -> &'static str {
    // The first `len` digits as a number, or 0 when there are fewer.
    let prefix =
        |len: usize| -> u32 { digits.get(..len).and_then(|s| s.parse().ok()).unwrap_or(0) };
    let (p2, p3, p4) = (prefix(2), prefix(3), prefix(4));
    if digits.starts_with('4') {
        "Visa"
    } else if p2 == 34 || p2 == 37 {
        "Amex"
    } else if (51..=55).contains(&p2) || (2221..=2720).contains(&p4) {
        "Mastercard"
    } else if p4 == 6011 || p2 == 65 || (644..=649).contains(&p3) {
        "Discover"
    } else if (3528..=3589).contains(&p4) {
        "JCB"
    } else if p2 == 62 {
        "UnionPay"
    } else if p2 == 36 || p2 == 38 || (300..=305).contains(&p3) {
        "Diners"
    } else {
        "Card"
    }
}

pub fn mask_card(brand: &str, last4: &str) -> String {
    let brand = if brand.is_empty() { "Card" } else { brand };
    if last4.is_empty() {
        brand.to_string()
    } else {
        format!("{brand} ending {last4}")
    }
}

pub fn luhn_valid(digits: &str) -> bool {
    if digits.len() < 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for b in digits.bytes().rev() {
        let mut d = u32::from(b - b'0');
        if double {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        double = !double;
    }
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store(name: &str) -> (std::path::PathBuf, AutofillStore) {
        let dir = std::env::temp_dir().join(format!("tachyon-af-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = dir.join("autofill.json");
        let key = dir.join("autofill.key");
        let id_fn = |b: &[u8]| Some(b.to_vec());
        let store = AutofillStore::open_with(&data, &key, &id_fn, &id_fn).unwrap();
        (dir, store)
    }

    #[test]
    fn roundtrip_encrypted_entries_and_tiers() {
        let (dir, mut store) = test_store("roundtrip");
        let pw_id = store
            .add_password(PasswordInput {
                site: "github.com".into(),
                username: "alice".into(),
                password: "secret-password".into(),
                note: "work".into(),
                tier: Tier::Agent,
            })
            .unwrap();
        let card_id = store
            .add_card(CardInput {
                label: "Personal".into(),
                holder: "Alice Example".into(),
                number: "4111 1111 1111 1111".into(),
                exp_month: 8,
                exp_year: 28,
                cvc: "123".into(),
                billing_zip: "10115".into(),
                tier: Tier::Protected,
            })
            .unwrap();
        let addr_id = store
            .add_address(AddressInput {
                label: "Home".into(),
                full_name: "Alice Example".into(),
                email: "alice@example.com".into(),
                phone: "+49 123 456".into(),
                organization: String::new(),
                street: "Main St 1".into(),
                street2: String::new(),
                city: "Berlin".into(),
                state: "BE".into(),
                postal_code: "10115".into(),
                country: "Germany".into(),
                tier: Tier::Agent,
            })
            .unwrap();

        let data = dir.join("autofill.json");
        let key = dir.join("autofill.key");
        store.save_to(&data).unwrap();

        // Raw file must never contain plaintext secrets.
        let raw = std::fs::read_to_string(&data).unwrap();
        assert!(!raw.contains("secret-password"));
        assert!(!raw.contains("4111111111111111"));
        assert!(!raw.contains("Main St 1"));

        // Reopen and verify decryption.
        let id_fn = |b: &[u8]| Some(b.to_vec());
        let reopened = AutofillStore::open_with(&data, &key, &id_fn, &id_fn).unwrap();
        assert_eq!(
            reopened.decrypt_password(&pw_id).unwrap().password,
            "secret-password"
        );
        let card = reopened.decrypt_card(&card_id).unwrap();
        assert_eq!(card.number, "4111111111111111");
        assert_eq!(card.cvc, "123");
        assert_eq!(reopened.cards()[0].brand, "Visa");
        assert_eq!(reopened.cards()[0].last4, "1111");
        assert_eq!(reopened.cards()[0].exp_year, 2028);
        assert_eq!(reopened.cards()[0].tier, Tier::Protected);
        assert_eq!(
            reopened.decrypt_address(&addr_id).unwrap().street,
            "Main St 1"
        );
    }

    #[test]
    fn site_matching_ranks_exact_www_and_registrable_domain() {
        assert_eq!(
            site_match_score("https://github.com/login", "https://github.com/"),
            3
        );
        assert_eq!(
            site_match_score("https://www.github.com/login", "https://github.com/"),
            2
        );
        assert_eq!(
            site_match_score("https://dashboard.stripe.com/", "https://stripe.com/"),
            1
        );
        assert_eq!(
            site_match_score("https://evil-stripe.com/", "https://stripe.com/"),
            0
        );
        assert_eq!(site_match_score("https://a.co.uk/", "https://b.co.uk/"), 0);
        assert_eq!(
            site_match_score(
                "https://shop.example.co.uk/",
                "https://login.example.co.uk/"
            ),
            1
        );
    }

    #[test]
    fn capture_prompts_dedupe_and_offer_updates() {
        let (_dir, mut store) = test_store("capture");
        let first = store
            .check_captured_password("https://github.com", "alice", "pw1")
            .unwrap();
        assert!(matches!(first, SavePrompt::NewPassword { .. }));
        store.apply_prompt(first).unwrap();

        // Identical password produces no prompt.
        assert!(store
            .check_captured_password("https://github.com", "alice", "pw1")
            .is_none());

        // Changed password produces an Update prompt.
        let update = store
            .check_captured_password("https://github.com", "alice", "pw2")
            .unwrap();
        assert!(matches!(update, SavePrompt::UpdatePassword { .. }));
        store.apply_prompt(update).unwrap();
        assert_eq!(store.passwords().len(), 1);
        assert_eq!(
            store
                .decrypt_password(&store.passwords()[0].id)
                .unwrap()
                .password,
            "pw2"
        );

        // Never-save suppresses prompts for that host.
        store.never_save_site("https://never.example");
        assert!(store
            .check_captured_password("https://never.example", "bob", "pw")
            .is_none());
    }

    #[test]
    fn captures_without_a_username_find_the_saved_login() {
        let (_dir, mut store) = test_store("nameless");
        let site = "https://shop.example";
        let save = |store: &mut AutofillStore, user: &str, password: &str| {
            let prompt = store.check_captured_password(site, user, password).unwrap();
            let new = matches!(prompt, SavePrompt::NewPassword { .. });
            store.apply_prompt(prompt).unwrap();
            new
        };
        // A generated password saved before the form had a username, then sent with one.
        assert!(save(&mut store, "", "generated"));
        assert!(!save(&mut store, "ann", "generated"));
        assert_eq!(store.passwords().len(), 1);
        assert_eq!(store.passwords()[0].username, "ann");
        // A password change names nobody: it is the one login's, also from the www. host.
        let change = store
            .check_captured_password("https://www.shop.example", "", " next ")
            .unwrap();
        assert!(matches!(change, SavePrompt::UpdatePassword { .. }));
        assert_eq!(change.login(), Some(("ann", " next ")));
        store.apply_prompt(change).unwrap();
        assert_eq!(store.passwords()[0].site, "https://shop.example/");
        assert!(store.check_captured_password(site, "", " next ").is_none());
        // With two logins it could be either, so the bar asks.
        assert!(save(&mut store, "bob", "other"));
        let unknown = store.check_captured_password(site, "", "third").unwrap();
        assert_eq!(unknown.login(), Some(("", "third")));
        // The username typed into the bar decides which login changes.
        let bob = store.with_username(&unknown, "Bob ").unwrap();
        assert!(matches!(bob, SavePrompt::UpdatePassword { .. }));
        let carl = store.with_username(&bob, "carl").unwrap();
        assert!(matches!(carl, SavePrompt::NewPassword { .. }));
        assert_eq!(carl.login(), Some(("carl", "third")));
        assert!(store.has_password_for("https://login.shop.example/a"));
        assert!(!store.has_password_for("https://other.example/"));
    }

    #[test]
    fn generated_passwords_fit_the_field_and_mix_characters() {
        for (max, length) in [(0, 20), (12, 12), (64, 20), (4, MIN_GENERATED)] {
            let password = generate_password(max).unwrap();
            assert_eq!(password.len(), length);
            for kind in [
                |c: char| c.is_ascii_lowercase(),
                |c: char| c.is_ascii_uppercase(),
                |c: char| c.is_ascii_digit(),
                |c: char| c.is_ascii_punctuation(),
            ] {
                assert!(password.contains(kind), "{password}");
            }
        }
        assert_ne!(generate_password(0), generate_password(0));
    }

    #[test]
    fn migration_is_done_only_when_every_database_was_read() {
        let no_key = |_: &[u8]| None;
        // Without a CEF profile there is nothing to move.
        let (dir, mut store) = test_store("migrate-none");
        let scratch = dir.join("tmp");
        let report = store.migrate_cef_from(&dir.join("none"), &scratch, &no_key);
        assert!(report.errors.is_empty());
        assert!(store.migrated_cef());

        let (dir, mut store) = test_store("migrate");
        let scratch = dir.join("tmp");
        let db = dir.join("Default/Login Data");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, "this is not a database, but it is long enough").unwrap();
        let report = store.migrate_cef_from(&dir, &scratch, &no_key);
        assert_eq!(report.errors.len(), 1);
        assert!(!store.migrated_cef());

        // The next start reads it. A row with broken values is told, not tried forever.
        std::fs::remove_file(&db).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE logins (signon_realm, username_value, password_value, blacklisted_by_user);
             INSERT INTO logins VALUES ('https://never.example/', '', NULL, 1);
             INSERT INTO logins VALUES (7, 'ann', NULL, 0);",
        )
        .unwrap();
        drop(conn);
        let report = store.migrate_cef_from(&dir, &scratch, &no_key);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.failed(), 1);
        assert!(store.is_never_save("https://never.example"));
        assert!(store.migrated_cef());
    }

    #[test]
    fn db_file_state_skips_missing_and_propagates_metadata_errors() {
        let (dir, _store) = test_store("db-file-state");
        let file = dir.join("Login Data");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(db_file_state(std::fs::metadata(&file)), Ok(true));
        assert_eq!(db_file_state(std::fs::metadata(&dir)), Ok(false));
        assert_eq!(
            db_file_state(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
            Ok(false)
        );
        assert!(db_file_state(Err(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )))
        .is_err());
    }

    #[test]
    fn partial_migration_retry_does_not_restore_deleted_entries() {
        let id_fn = |b: &[u8]| Some(b.to_vec());
        let cef_key = [7u8; 32];
        let write_local_state = |profile: &Path| {
            let mut blob = b"DPAPI".to_vec();
            blob.extend_from_slice(&cef_key);
            let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
            std::fs::create_dir_all(profile.join("Default")).unwrap();
            std::fs::write(
                profile.join("Local State"),
                format!(r#"{{"os_crypt":{{"encrypted_key":"{encoded}"}}}}"#),
            )
            .unwrap();
        };
        let write_logins_db = |path: &Path| {
            let _ = std::fs::remove_file(path);
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(
                "CREATE TABLE logins (signon_realm, username_value, password_value, blacklisted_by_user);",
            )
            .unwrap();
            let pw = import::crypto::encrypt_v10(&cef_key, b"pw1").unwrap();
            conn.execute(
                "INSERT INTO logins VALUES ('https://github.com/', 'alice', ?1, 0)",
                [pw],
            )
            .unwrap();
        };
        let write_cards_db = |path: &Path| {
            let _ = std::fs::remove_file(path);
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(
                "CREATE TABLE credit_cards (guid, name_on_card, expiration_month, expiration_year, card_number_encrypted, nickname);",
            )
            .unwrap();
            let num = import::crypto::encrypt_v10(&cef_key, b"4111111111111111").unwrap();
            conn.execute(
                "INSERT INTO credit_cards VALUES ('g1', 'Alice', 8, 2028, ?1, NULL)",
                [num],
            )
            .unwrap();
        };

        // Case 1: Login Data succeeds while Web Data fails; deleting the migrated password must
        // survive retrying Web Data after a restart.
        let (dir, mut store) = test_store("migrate-partial-pw");
        let data = dir.join("autofill.json");
        let key_path = dir.join("autofill.key");
        let profile = dir.join("cef");
        let scratch = dir.join("tmp");
        write_local_state(&profile);
        write_logins_db(&profile.join("Default/Login Data"));
        std::fs::write(
            profile.join("Default/Web Data"),
            "this is not a database, but it is long enough",
        )
        .unwrap();

        let report = store.migrate_cef_from(&profile, &scratch, &id_fn);
        assert_eq!(
            (report.passwords, report.cards, report.errors.len()),
            (1, 0, 1)
        );
        assert!(!store.migrated_cef());
        store.save_to(&data).unwrap();

        let mut store = AutofillStore::open_with(&data, &key_path, &id_fn, &id_fn).unwrap();
        assert!(!store.migrated_cef());
        let pw_id = store.passwords()[0].id.clone();
        assert!(store.delete(&pw_id));
        store.save_to(&data).unwrap();

        write_cards_db(&profile.join("Default/Web Data"));
        let mut store = AutofillStore::open_with(&data, &key_path, &id_fn, &id_fn).unwrap();
        let report = store.migrate_cef_from(&profile, &scratch, &id_fn);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!((report.passwords, report.cards), (0, 1));
        assert!(store.passwords().is_empty());
        assert_eq!(store.cards().len(), 1);
        assert!(store.migrated_cef());
        store.save_to(&data).unwrap();
        let saved_json = std::fs::read_to_string(&data).unwrap();
        assert!(!saved_json.contains("migrated_cef_dbs"));

        // Case 2: Web Data succeeds while Login Data fails; deleting the migrated card must
        // survive retrying Login Data after a restart.
        let (dir, mut store) = test_store("migrate-partial-card");
        let data = dir.join("autofill.json");
        let key_path = dir.join("autofill.key");
        let profile = dir.join("cef");
        let scratch = dir.join("tmp");
        write_local_state(&profile);
        std::fs::write(
            profile.join("Default/Login Data"),
            "this is not a database, but it is long enough",
        )
        .unwrap();
        write_cards_db(&profile.join("Default/Web Data"));

        let report = store.migrate_cef_from(&profile, &scratch, &id_fn);
        assert_eq!(
            (report.passwords, report.cards, report.errors.len()),
            (0, 1, 1)
        );
        assert!(!store.migrated_cef());
        store.save_to(&data).unwrap();

        let mut store = AutofillStore::open_with(&data, &key_path, &id_fn, &id_fn).unwrap();
        let card_id = store.cards()[0].id.clone();
        assert!(store.delete(&card_id));
        store.save_to(&data).unwrap();

        write_logins_db(&profile.join("Default/Login Data"));
        let mut store = AutofillStore::open_with(&data, &key_path, &id_fn, &id_fn).unwrap();
        let report = store.migrate_cef_from(&profile, &scratch, &id_fn);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!((report.passwords, report.cards), (1, 0));
        assert_eq!(store.passwords().len(), 1);
        assert!(store.cards().is_empty());
        assert!(store.migrated_cef());
    }

    #[test]
    fn failed_database_discards_partial_rows_after_first_success() {
        let id_fn = |b: &[u8]| Some(b.to_vec());
        let cef_key = [9u8; 32];
        let write_local_state = |profile: &Path| {
            let mut blob = b"DPAPI".to_vec();
            blob.extend_from_slice(&cef_key);
            let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
            std::fs::create_dir_all(profile.join("Default")).unwrap();
            std::fs::write(
                profile.join("Local State"),
                format!(r#"{{"os_crypt":{{"encrypted_key":"{encoded}"}}}}"#),
            )
            .unwrap();
        };

        // Login Data: row 0 adds a never-save site, row 1 succeeds with a valid password, and
        // row 2 raises SQLITE_TOOBIG during iteration.
        let (dir, mut store) = test_store("migrate-mid-db-fail-pw");
        let data = dir.join("autofill.json");
        let key_path = dir.join("autofill.key");
        let profile = dir.join("cef");
        let scratch = dir.join("tmp");
        write_local_state(&profile);
        let logins_db = profile.join("Default/Login Data");
        {
            let conn = rusqlite::Connection::open(&logins_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE logins (
                    id INTEGER PRIMARY KEY,
                    signon_realm TEXT,
                    username_value TEXT,
                    raw_pw BLOB,
                    blacklisted_by_user INTEGER
                );",
            )
            .unwrap();
            let pw = import::crypto::encrypt_v10(&cef_key, b"pw1").unwrap();
            conn.execute(
                "INSERT INTO logins VALUES (0, 'https://never.example/', '', NULL, 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO logins VALUES (1, 'https://github.com/', 'alice', ?1, 0)",
                [&pw],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO logins VALUES (2, 'https://gitlab.com/', 'bob', ?1, 0)",
                [&pw],
            )
            .unwrap();
            conn.execute_batch(
                "ALTER TABLE logins ADD COLUMN password_value BLOB GENERATED ALWAYS AS (
                    CASE WHEN id < 2 THEN raw_pw ELSE zeroblob(id * 1000000000) END
                ) VIRTUAL;",
            )
            .unwrap();
            // Verify the fixture actually imports row 1 before failing on row 2.
            let (_tmp_dir, mut probe) = test_store("migrate-mid-db-probe-pw");
            let mut probe_report = MigrationReport::default();
            assert!(probe
                .import_cef_logins(&conn, Some(&cef_key), &mut probe_report)
                .is_err());
            assert_eq!(probe.passwords().len(), 1);
            assert!(probe.is_never_save("https://never.example"));
        }

        let report = store.migrate_cef_from(&profile, &scratch, &id_fn);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.passwords, 0);
        assert!(store.passwords().is_empty());
        assert!(!store.is_never_save("https://never.example"));
        assert!(!store.migrated_cef());
        assert!(!store.dirty);
        store.save_to(&data).unwrap();

        let reopened = AutofillStore::open_with(&data, &key_path, &id_fn, &id_fn).unwrap();
        assert!(reopened.passwords().is_empty());
        assert!(!reopened.is_never_save("https://never.example"));
        assert!(!reopened.migrated_cef());
        assert!(!reopened.file.migrated_cef_dbs.contains("Login Data"));

        // Web Data: row 1 succeeds with a valid card, and row 2 raises SQLITE_TOOBIG.
        let (dir, mut store) = test_store("migrate-mid-db-fail-card");
        let data = dir.join("autofill.json");
        let key_path = dir.join("autofill.key");
        let profile = dir.join("cef");
        let scratch = dir.join("tmp");
        write_local_state(&profile);
        let cards_db = profile.join("Default/Web Data");
        {
            let conn = rusqlite::Connection::open(&cards_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE credit_cards (
                    id INTEGER PRIMARY KEY,
                    guid TEXT,
                    name_on_card TEXT,
                    expiration_month INTEGER,
                    expiration_year INTEGER,
                    raw_num BLOB,
                    nickname TEXT
                );",
            )
            .unwrap();
            let num = import::crypto::encrypt_v10(&cef_key, b"4111111111111111").unwrap();
            conn.execute(
                "INSERT INTO credit_cards VALUES (1, 'g1', 'Alice', 8, 2028, ?1, NULL)",
                [&num],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO credit_cards VALUES (2, 'g2', 'Bob', 9, 2029, ?1, NULL)",
                [&num],
            )
            .unwrap();
            conn.execute_batch(
                "ALTER TABLE credit_cards ADD COLUMN card_number_encrypted BLOB GENERATED ALWAYS AS (
                    CASE WHEN id = 1 THEN raw_num ELSE zeroblob(id * 1000000000) END
                ) VIRTUAL;",
            )
            .unwrap();
            // Verify the fixture actually imports row 1 before failing on row 2.
            let (_tmp_dir, mut probe) = test_store("migrate-mid-db-probe-card");
            let mut probe_report = MigrationReport::default();
            assert!(probe
                .import_cef_cards(&conn, Some(&cef_key), &mut probe_report)
                .is_err());
            assert_eq!(probe.cards().len(), 1);
        }

        let report = store.migrate_cef_from(&profile, &scratch, &id_fn);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.cards, 0);
        assert!(store.cards().is_empty());
        assert!(!store.migrated_cef());
        assert!(!store.dirty);
        store.save_to(&data).unwrap();

        let reopened = AutofillStore::open_with(&data, &key_path, &id_fn, &id_fn).unwrap();
        assert!(reopened.cards().is_empty());
        assert!(!reopened.migrated_cef());
        assert!(!reopened.file.migrated_cef_dbs.contains("Web Data"));
    }

    #[test]
    fn a_retried_migration_adds_no_card_twice() {
        let (_dir, mut store) = test_store("migrate-cards");
        let key = [3u8; 32];
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE credit_cards (guid, name_on_card, expiration_month, expiration_year, card_number_encrypted, nickname);",
        )
        .unwrap();
        let number = import::crypto::encrypt_v10(&key, b"4111111111111111").unwrap();
        conn.execute(
            "INSERT INTO credit_cards VALUES ('g', 'Ann', 8, 2028, ?1, NULL)",
            [number],
        )
        .unwrap();
        let mut report = MigrationReport::default();
        for _ in 0..2 {
            store
                .import_cef_cards(&conn, Some(&key), &mut report)
                .unwrap();
        }
        assert_eq!((report.cards, report.failed()), (1, 0));
        assert_eq!(store.cards().len(), 1);
    }

    #[test]
    fn a_store_from_a_newer_version_stays_closed() {
        let (dir, _store) = test_store("newer");
        let (data, key) = (dir.join("autofill.json"), dir.join("autofill.key"));
        let id_fn = |b: &[u8]| Some(b.to_vec());
        std::fs::write(&data, r#"{"version":1}"#).unwrap();
        assert!(AutofillStore::open_with(&data, &key, &id_fn, &id_fn).is_ok());
        std::fs::write(&data, r#"{"version":2}"#).unwrap();
        assert!(AutofillStore::open_with(&data, &key, &id_fn, &id_fn).is_err());
    }

    #[test]
    fn csv_imports_account_for_every_row() {
        let (_dir, mut store) = test_store("csv");
        let login = |origin: &str, password: &str| import::ImportedLogin {
            origin: origin.into(),
            username: "ann".into(),
            password: password.into(),
        };
        let done = store.import_csv_logins(&[
            login("https://a.example/", "x"),
            login("https://a.example/login", "x"),
            login("https://b.example/", ""),
        ]);
        assert_eq!((done.added, done.skipped, done.unusable), (1, 1, 1));
        assert_eq!(done.failed, 0);
    }

    #[test]
    fn card_brand_and_luhn() {
        assert_eq!(detect_card_brand("6011000990139424"), "Discover");
        assert_eq!(detect_card_brand("3530111333300000"), "JCB");
        assert_eq!(detect_card_brand("30569309025904"), "Diners");
        assert_eq!(detect_card_brand("5"), "Card");
        assert_eq!(detect_card_brand("4111111111111111"), "Visa");
        assert_eq!(detect_card_brand("5500000000000004"), "Mastercard");
        assert_eq!(detect_card_brand("378282246310005"), "Amex");
        assert!(luhn_valid("4111111111111111"));
        assert!(!luhn_valid("4111111111111112"));
    }
}
