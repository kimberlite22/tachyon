//! Windows notifications (toasts) for the sites the user allowed.
//!
//! Nothing loads until the first one. Windows shows a toast under an app ID that has a name: the
//! first time, Tachyon writes its name and icon under
//! `HKCU\Software\Classes\AppUserModelId\Tachyon.Browser` (one key, no Start menu shortcut), and
//! the icon to `notification-icon.png` in its data folder. A click reaches Tachyon while it runs,
//! so Tachyon takes a tab's notifications back when the tab closes, and all of them when it quits,
//! as Chrome closes a page's notifications with the page.

// Only Windows shows them; elsewhere the helpers serve the tests.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};

use crate::tabs::TabId;

/// A notification to show.
pub struct Note<'a> {
    pub tab: TabId,
    /// The page's own number for it.
    pub page_id: u64,
    pub origin: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub tag: &'a str,
    pub silent: bool,
    pub sticky: bool,
    /// The site's icon, a PNG on disk.
    pub icon: Option<PathBuf>,
}

/// What the user did with a toast, by the tab and the page's number for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    Clicked(TabId, u64),
    /// Closed by the user; one that timed out waits in the notification center.
    Closed(TabId, u64),
}

/// The toast's XML: title, body, the site it came from and its icon.
pub fn xml(note: &Note) -> String {
    let site = super::site_label(note.origin);
    let title = if note.title.trim().is_empty() {
        site
    } else {
        note.title
    };
    let mut xml =
        format!(
        "<toast launch=\"tachyon\"{}><visual><binding template=\"ToastGeneric\"><text>{}</text>",
        if note.sticky { " duration=\"long\"" } else { "" },
        escape(title)
    );
    if !note.body.trim().is_empty() {
        xml += &format!("<text>{}</text>", escape(note.body));
    }
    xml += &format!("<text placement=\"attribution\">{}</text>", escape(site));
    if let Some(src) = note
        .icon
        .as_deref()
        .and_then(|path| url::Url::from_file_path(path).ok())
    {
        xml += &format!(
            "<image placement=\"appLogoOverride\" src=\"{}\"/>",
            escape(src.as_str())
        );
    }
    xml += "</binding></visual>";
    if note.silent {
        xml += "<audio silent=\"true\"/>";
    }
    xml + "</toast>"
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // XML 1.0 has no place for the other control characters.
            c if c < ' ' && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

/// A short stable name for `text`: Windows keeps a toast's tag and group under 64 characters.
fn short(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(windows)]
pub use imp::{clear, forget_tab, hide, show};

#[cfg(windows)]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use windows::core::{IInspectable, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{
        NotificationSetting, ToastDismissalReason, ToastDismissedEventArgs, ToastNotification,
        ToastNotificationManager, ToastNotifier,
    };

    const APP_ID: &str = "Tachyon.Browser";
    /// Toasts kept to take back or to match a click; the oldest are let go first.
    const KEEP: usize = 64;

    struct Shown {
        tab: TabId,
        page_id: u64,
        /// The site's tag and group names, as Windows has them.
        tag: String,
        group: String,
        toast: ToastNotification,
    }

    struct State {
        notifier: ToastNotifier,
        shown: Vec<Shown>,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    fn register(data_dir: &Path) -> Result<(), String> {
        let icon = data_dir.join("notification-icon.png");
        let bytes: &[u8] = include_bytes!("../../assets/icon.png");
        if std::fs::metadata(&icon).map(|m| m.len()).ok() != Some(bytes.len() as u64) {
            crate::paths::write_atomic(&icon, bytes).map_err(|e| e.to_string())?;
        }
        let key = format!(r"Software\Classes\AppUserModelId\{APP_ID}");
        set_string(&key, "DisplayName", "Tachyon")?;
        set_string(&key, "IconUri", &icon.to_string_lossy())
    }

    fn set_string(subkey: &str, name: &str, value: &str) -> Result<(), String> {
        use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
        let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let err = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(subkey),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        };
        err.ok()
            .map_err(|e| format!(r"HKCU\{subkey}: {}", e.message()))
    }

    fn start(data_dir: &Path) -> Result<State, String> {
        register(data_dir)?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
            .map_err(|e| e.message())?;
        Ok(State {
            notifier,
            shown: Vec::new(),
        })
    }

    /// Why Windows would not show it, when Windows says.
    fn refused(notifier: &ToastNotifier) -> Option<&'static str> {
        match notifier.Setting().ok()? {
            NotificationSetting::DisabledForApplication => {
                Some("Windows has notifications from Tachyon turned off")
            }
            NotificationSetting::DisabledForUser => {
                Some("Windows has notifications turned off for this account")
            }
            NotificationSetting::DisabledByGroupPolicy => {
                Some("A Windows policy turns notifications off")
            }
            NotificationSetting::DisabledByManifest => {
                Some("Windows does not allow notifications from Tachyon")
            }
            _ => None,
        }
    }

    fn feedback(event: Feedback) {
        let _ = slint::invoke_from_event_loop(move || {
            crate::app::post(crate::app::Event::Toast(event));
        });
    }

    /// Shows `note`, in place of the site's earlier one with the same tag.
    pub fn show(note: &Note, data_dir: &Path) -> Result<(), String> {
        STATE.with_borrow_mut(|state| {
            if state.is_none() {
                *state = Some(start(data_dir)?);
            }
            let state = state.as_mut().expect("started above");
            if let Some(reason) = refused(&state.notifier) {
                return Err(reason.into());
            }
            let doc = XmlDocument::new().map_err(|e| e.message())?;
            doc.LoadXml(&HSTRING::from(xml(note)))
                .map_err(|e| e.message())?;
            let toast =
                ToastNotification::CreateToastNotification(&doc).map_err(|e| e.message())?;
            let tag = short(&if note.tag.is_empty() {
                format!("{}-{}", note.tab, note.page_id)
            } else {
                note.tag.to_string()
            });
            let group = short(note.origin);
            let _ = toast.SetTag(&HSTRING::from(tag.as_str()));
            let _ = toast.SetGroup(&HSTRING::from(group.as_str()));
            // Gone after a restart of Windows too, should Tachyon end without taking it back.
            let _ = toast.SetExpiresOnReboot(true);
            let (tab, page_id) = (note.tab, note.page_id);
            toast
                .Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                    move |_, _| {
                        feedback(Feedback::Clicked(tab, page_id));
                        Ok(())
                    },
                ))
                .map_err(|e| e.message())?;
            toast
                .Dismissed(&TypedEventHandler::<
                    ToastNotification,
                    ToastDismissedEventArgs,
                >::new(move |_, args| {
                    let reason = args.as_ref().and_then(|a| a.Reason().ok());
                    if reason == Some(ToastDismissalReason::UserCanceled) {
                        feedback(Feedback::Closed(tab, page_id));
                    }
                    Ok(())
                }))
                .map_err(|e| e.message())?;
            state.notifier.Show(&toast).map_err(|e| e.message())?;
            // Windows replaced the site's toast with the same tag in its notification center.
            state.shown.retain(|s| s.group != group || s.tag != tag);
            state.shown.push(Shown {
                tab,
                page_id,
                tag,
                group,
                toast,
            });
            if state.shown.len() > KEEP {
                state.shown.remove(0);
            }
            Ok(())
        })
    }

    fn take_back(state: &mut State, keep: impl Fn(&Shown) -> bool) {
        state.shown.retain(|s| {
            if keep(s) {
                return true;
            }
            // Out of the notification center too, not only off the screen.
            let _ = state.notifier.Hide(&s.toast);
            false
        });
    }

    /// Takes back the page's notification `page_id` of `tab`.
    pub fn hide(tab: TabId, page_id: u64) {
        STATE.with_borrow_mut(|state| {
            if let Some(state) = state {
                take_back(state, |s| s.tab != tab || s.page_id != page_id);
            }
        });
    }

    /// Takes back every notification of `tab`, which closed.
    pub fn forget_tab(tab: TabId) {
        STATE.with_borrow_mut(|state| {
            if let Some(state) = state {
                take_back(state, |s| s.tab != tab);
            }
        });
    }

    /// Takes back every notification: Tachyon is quitting, and a click could no longer reach it.
    pub fn clear() {
        STATE.with_borrow_mut(|state| {
            if let Some(mut state) = state.take() {
                take_back(&mut state, |_| false);
                if let Ok(history) = ToastNotificationManager::History() {
                    let _ = history.ClearWithId(&HSTRING::from(APP_ID));
                }
            }
        });
    }
}

#[cfg(not(windows))]
pub use other::{clear, forget_tab, hide, show};

#[cfg(not(windows))]
mod other {
    use super::*;

    pub fn show(_note: &Note, _data_dir: &Path) -> Result<(), String> {
        Err("Site notifications show only on Windows so far".into())
    }

    pub fn hide(_tab: TabId, _page_id: u64) {}

    pub fn forget_tab(_tab: TabId) {}

    pub fn clear() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Note<'static> {
        Note {
            tab: 4,
            page_id: 2,
            origin: "https://mail.google.com",
            title: "Ada <ada@example.com>",
            body: "Lunch & \"plans\"\u{7}?",
            tag: "",
            silent: false,
            sticky: false,
            icon: None,
        }
    }

    #[test]
    fn a_toast_says_what_the_site_said_and_names_the_site() {
        assert_eq!(
            xml(&note()),
            "<toast launch=\"tachyon\"><visual><binding template=\"ToastGeneric\">\
             <text>Ada &lt;ada@example.com&gt;</text><text>Lunch &amp; &quot;plans&quot;?</text>\
             <text placement=\"attribution\">mail.google.com</text></binding></visual></toast>"
        );
        let quiet = Note {
            title: " ",
            body: "",
            silent: true,
            sticky: true,
            ..note()
        };
        let xml = xml(&quiet);
        assert!(xml.starts_with("<toast launch=\"tachyon\" duration=\"long\">"));
        assert!(
            xml.contains("<text>mail.google.com</text><text placement"),
            "{xml}"
        );
        assert!(xml.ends_with("<audio silent=\"true\"/></toast>"));
    }

    #[test]
    fn the_site_icon_is_a_file_url() {
        let dir = std::env::temp_dir().join("tachyon icons");
        let with_icon = Note {
            icon: Some(dir.join("a.png")),
            ..note()
        };
        let xml = xml(&with_icon);
        let src = url::Url::from_file_path(dir.join("a.png")).unwrap();
        assert!(src.as_str().contains("%20"));
        assert!(
            xml.contains(&format!(
                "<image placement=\"appLogoOverride\" src=\"{}\"/>",
                src.as_str()
            )),
            "{xml}"
        );
    }

    #[test]
    fn tags_and_groups_stay_short_and_stable() {
        let long = "x".repeat(500);
        assert_eq!(short(&long).len(), 16);
        assert_eq!(short("inbox"), short("inbox"));
        assert_ne!(short("inbox"), short("inbox2"));
    }
}
