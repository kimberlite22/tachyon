//! CEF request contexts for private tabs and the browser's account picker.

use std::fs;
use std::io;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use cef::{
    request_context_create_context, request_context_get_global_context, value_create, CefString,
    ImplBrowserHost, ImplPreferenceManager, ImplRequestContext, ImplValue, RequestContext,
    RequestContextSettings,
};

use super::WebView;
use crate::logging::log;

pub enum Profile {
    Default,
    Private,
    Account(NonZeroU64, PathBuf),
}

impl Profile {
    pub fn for_tab(private: bool, account: u64, paths: &crate::paths::Paths) -> Self {
        if private {
            Self::Private
        } else if let Some(id) = NonZeroU64::new(account) {
            Self::Account(id, paths.webview_data())
        } else {
            Self::Default
        }
    }

    pub(super) fn context(self) -> Result<Option<RequestContext>, String> {
        let path = match self {
            Self::Default => return Ok(None),
            Self::Private => PathBuf::new(),
            Self::Account(id, root) => {
                let root = profile_root(&root)?;
                if marker(&root, id).try_exists().map_err(|e| e.to_string())? {
                    return Err("This account was removed.".into());
                }
                let path = root.join(name(id));
                check_directory(&path).map_err(|e| e.to_string())?;
                path
            }
        };
        // An empty cache path is an in-memory context. Equal nonempty paths
        // share storage even when two tabs create separate RequestContext objects.
        let settings = RequestContextSettings {
            cache_path: CefString::from(path.to_str().ok_or("Invalid profile path")?),
            persist_session_cookies: i32::from(!path.as_os_str().is_empty()),
            ..Default::default()
        };
        let context = request_context_create_context(Some(&settings), None)
            .ok_or("Could not create an isolated browser profile")?;
        let mut global = request_context_get_global_context().ok_or("No default profile")?;
        if context.is_global() != 0
            || context.is_sharing_with(Some(&mut global)) != 0
            || cache_path(&context) != path
        {
            return Err("Chromium could not isolate the requested profile.".into());
        }
        disable_chromium_autofill(&context);
        Ok(Some(context))
    }
}

/// Turns off Chromium's built-in autofill and password manager UI (which misbehaves in Alloy
/// windows and locks its SQLite databases) so Tachyon's own autofill handles forms cleanly.
pub(super) fn disable_chromium_autofill(context: &RequestContext) {
    for pref in [
        "credentials_enable_service",
        "credentials_enable_autosignin",
        "autofill.profile_enabled",
        "autofill.credit_card_enabled",
        "autofill.iban_enabled",
    ] {
        let Some(mut val) = value_create() else {
            continue;
        };
        val.set_bool(0);
        let mut err = CefString::default();
        if context.set_preference(Some(&CefString::from(pref)), Some(&mut val), Some(&mut err)) == 0
        {
            let msg = err.to_string();
            if !msg.is_empty() {
                log!("Could not disable Chromium autofill pref {pref}: {msg}");
            }
        }
    }
}

// Use identical absolute paths for CEF settings and all account contexts.
// macOS resolves /var to /private/var. Windows expects ordinary DOS paths.
pub(super) fn profile_root(path: &Path) -> Result<PathBuf, String> {
    #[cfg(unix)]
    let path = path.canonicalize();
    #[cfg(windows)]
    let path = std::path::absolute(path);
    path.map_err(|e| e.to_string())
}

fn name(id: NonZeroU64) -> String {
    format!("TachyonRoblox{id:016x}")
}

fn cache_path(context: &RequestContext) -> PathBuf {
    PathBuf::from(CefString::from(&context.cache_path()).to_string())
}

const REMOVE: &str = ".remove-TachyonRoblox";

fn marker(root: &Path, id: NonZeroU64) -> PathBuf {
    root.join(format!("{REMOVE}{id:016x}"))
}

fn check_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(io::Error::other("Profile is a reparse point"));
                }
            }
            if !meta.is_dir() {
                return Err(io::Error::other("Unexpected profile directory"));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

impl WebView {
    // Chromium can still be writing to a profile after the last tab closes.
    // Block reopening it immediately and remove its files after cef_shutdown.
    pub fn remove_account_profile(&self, root: &Path, id: u64) -> Result<(), String> {
        let id = NonZeroU64::new(id).ok_or("Cannot remove the default profile")?;
        let context = self
            .host()
            .and_then(|host| host.request_context())
            .ok_or("Profile unavailable")?;
        let root = profile_root(root)?;
        if context.is_global() != 0 || cache_path(&context) != root.join(name(id)) {
            return Err("The active profile does not match this account".into());
        }
        fs::File::create_new(marker(&root, id))
            .map(|_| ())
            .map_err(|e| format!("Could not schedule account removal. {e}"))
    }
}

fn purge(root: &Path, path: &Path) -> io::Result<()> {
    let Some(suffix) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(REMOVE))
    else {
        return Ok(());
    };
    let Some(id) = u64::from_str_radix(suffix, 16)
        .ok()
        .and_then(NonZeroU64::new)
    else {
        return Ok(());
    };
    if path != marker(root, id) || !fs::symlink_metadata(path)?.is_file() {
        return Ok(());
    }
    // Only the exact, generated account directory is eligible. Never accept
    // a path from the marker or follow an account directory symlink.
    let directory = root.join(name(id));
    check_directory(&directory)?;
    match fs::remove_dir_all(&directory) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::remove_file(path)
}

/// Run only before CEF starts or after it stops. Keep a failed marker for retry. Returns what
/// could not be removed, for the user.
pub fn purge_removed_profiles(root: &Path) -> Vec<String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            log!("Cannot check for pending profile removals: {e}");
            return vec![format!("{}: {e}", root.display())];
        }
    };
    let mut failed = Vec::new();
    for entry in entries {
        if let Err(e) = entry.and_then(|entry| purge(root, &entry.path())) {
            log!("Cannot remove account data, will retry on next launch: {e}");
            failed.push(e.to_string());
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_marked_account_is_removed_after_shutdown() {
        let dir = std::env::temp_dir().join(format!("tachyon-profiles-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let id = NonZeroU64::new(7).unwrap();
        let old = dir.join(name(id));
        let other = dir.join(name(NonZeroU64::new(8).unwrap()));
        let default = dir.join("Default");
        for folder in [&old, &other, &default] {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("fixture"), b"keep").unwrap();
        }
        for suffix in ["0000000000000000", "8", "Default", "0000000000000007.bad"] {
            fs::File::create(dir.join(format!("{REMOVE}{suffix}"))).unwrap();
        }
        purge_removed_profiles(&dir);
        assert!(old.is_dir());
        fs::File::create(marker(&dir, id)).unwrap();
        assert!(purge_removed_profiles(&dir).is_empty());
        assert!(!old.exists() && !marker(&dir, id).exists());
        assert!(other.join("fixture").exists() && default.join("fixture").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
