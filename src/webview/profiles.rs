//! CEF request contexts for ordinary and private tabs.

use std::path::{Path, PathBuf};

use cef::{
    request_context_create_context, request_context_get_global_context, value_create, CefString,
    ImplPreferenceManager, ImplRequestContext, ImplValue, RequestContext, RequestContextSettings,
};

use crate::logging::log;

pub enum Profile {
    Default,
    Private,
}

impl Profile {
    pub fn for_tab(private: bool) -> Self {
        if private {
            Self::Private
        } else {
            Self::Default
        }
    }

    pub(super) fn context(self) -> Result<Option<RequestContext>, String> {
        if matches!(self, Self::Default) {
            return Ok(None);
        }
        // An empty cache path keeps private tabs in memory.
        let settings = RequestContextSettings::default();
        let context = request_context_create_context(Some(&settings), None)
            .ok_or("Could not create an isolated browser profile")?;
        let mut global = request_context_get_global_context().ok_or("No default profile")?;
        if context.is_global() != 0
            || context.is_sharing_with(Some(&mut global)) != 0
            || !CefString::from(&context.cache_path())
                .to_string()
                .is_empty()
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

// macOS resolves /var to /private/var. Windows expects ordinary DOS paths.
pub(super) fn profile_root(path: &Path) -> Result<PathBuf, String> {
    #[cfg(unix)]
    let path = path.canonicalize();
    #[cfg(windows)]
    let path = std::path::absolute(path);
    path.map_err(|e| e.to_string())
}
