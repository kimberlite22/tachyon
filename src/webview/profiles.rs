//! CEF request contexts for ordinary and private tabs.

use std::path::{Path, PathBuf};

use cef::rc::Rc as _;
use cef::{
    request_context_create_context, request_context_get_global_context, value_create,
    wrap_request_context_handler, CefString, ImplPreferenceManager, ImplRequestContext,
    ImplRequestContextHandler, ImplValue, RequestContext, RequestContextHandler,
    RequestContextSettings, WrapRequestContextHandler,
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
        let mut handler = PrivateProfileHandler::new();
        let context = request_context_create_context(Some(&settings), Some(&mut handler))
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
        Ok(Some(context))
    }
}

// Private contexts can still be initializing when CreateContext returns.
wrap_request_context_handler! {
    struct PrivateProfileHandler;
    impl RequestContextHandler {
        fn on_request_context_initialized(&self, context: Option<&mut RequestContext>) {
            if let Some(context) = context {
                disable_chromium_autofill(context);
            } else {
                log!("No private browser context for autofill preferences");
            }
        }
    }
}

/// Turns off Chromium's built-in autofill and password manager UI (which misbehaves in Alloy
/// windows and locks its SQLite databases) so Tachyon's own autofill handles forms cleanly.
pub(super) fn disable_chromium_autofill(context: &RequestContext) {
    let Some(mut disabled) = value_create() else {
        log!("Could not allocate Chromium autofill preference value");
        return;
    };
    if disabled.set_bool(0) == 0 {
        log!("Could not initialize Chromium autofill preference value");
        return;
    }
    for pref in [
        "credentials_enable_service",
        "credentials_enable_autosignin",
        "autofill.profile_enabled",
        // This gates IBAN imports too. Alloy has no Chrome window for the save prompt.
        "autofill.credit_card_enabled",
    ] {
        // CEF requires a writable error string even on success. The Rust default
        // passes a null pointer, which CEF rejects before it applies the value.
        let mut error = CefString::from("");
        let name = CefString::from(pref);
        if context.set_preference(Some(&name), Some(&mut disabled), Some(&mut error)) == 0 {
            let reason = error.to_string();
            let reason = if reason.is_empty() {
                "no error returned"
            } else {
                &reason
            };
            log!("Could not disable Chromium autofill pref {pref}: {reason}");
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
