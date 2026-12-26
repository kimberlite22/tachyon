//! CEF owns the document. Keep callbacks with its view and only post a wakeup to the app.
use super::*;
use crate::notifications::{origin_of, Decision};
use cef::{
    ContentSettingTypes as Setting, MediaAccessPermissionTypes as Media,
    PermissionRequestTypes as Web,
};
use std::collections::BTreeMap;

pub type Decisions = BTreeMap<String, BTreeMap<Permission, Decision>>;

// The serialized names and the menu IDs are independent of Chromium's bit assignments.
// A missing setting means the request is one-shot and has no saved switch.
macro_rules! permissions {
    ($($kind:ident => ($label:literal, $($setting:ident),*)),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Permission { $($kind),* }

        impl Permission {
            pub const ALL: &'static [Self] = &[$(Self::$kind),*];
            pub fn label(self) -> &'static str {
                match self { $(Self::$kind => $label),* }
            }
            fn settings(self) -> &'static [Setting] {
                match self { $(Self::$kind => &[$(Setting::$setting),*]),* }
            }
        }
    };
}

permissions! {
    Camera => ("Camera", MEDIASTREAM_CAMERA),
    Microphone => ("Microphone", MEDIASTREAM_MIC),
    Screen => ("Sharing your entire screen",),
    SystemAudio => ("System audio",),
    Clipboard => ("Clipboard access", CLIPBOARD_READ_WRITE),
    Location => ("Location", GEOLOCATION, GEOLOCATION_WITH_OPTIONS),
    Downloads => ("Multiple automatic downloads", AUTOMATIC_DOWNLOADS),
    Network => ("Local network access", LOCAL_NETWORK),
    Loopback => ("Connections to this computer", LOOPBACK_NETWORK),
    LegacyNetwork => ("Local network and loopback access", LOCAL_NETWORK_ACCESS),
    Midi => ("MIDI system messages", MIDI_SYSEX),
    Windows => ("Window management", WINDOW_MANAGEMENT),
    Files => ("File system access",),
    Pointer => ("Pointer lock", POINTER_LOCK),
    Keyboard => ("Keyboard lock", KEYBOARD_LOCK),
    Storage => ("Storage access",),
    Fonts => ("Local fonts", LOCAL_FONTS),
    Idle => ("Idle detection", IDLE_DETECTION),
    Sensors => ("Motion sensors", SENSORS),
    Protocol => ("Protocol handler registration",),
}

impl Permission {
    pub fn once(self) -> bool {
        self.settings().is_empty()
    }

    // Chromium can remember a web prompt itself. When a switch changes, remove the
    // old exception so the next request reaches the handler and sees the new answer.
    pub fn clear(self, context: &RequestContext, origin: &str) {
        let url = CefString::from(origin);
        for &setting in self.settings() {
            context.set_website_setting(Some(&url), Some(&url), setting, None);
        }
    }
}

fn decode(mut mask: u32, media: bool) -> Option<Vec<Permission>> {
    use Permission::*;
    let mut kinds = Vec::new();
    // CEF generates signed flags on Windows and unsigned flags on Unix.
    let mut take = |bit, kind| {
        let bit = bit as u32;
        if mask & bit != 0 {
            mask &= !bit;
            kinds.push(kind);
        }
    };
    if media {
        take(Media::DEVICE_VIDEO_CAPTURE.get_raw(), Camera);
        take(Media::DEVICE_AUDIO_CAPTURE.get_raw(), Microphone);
        take(Media::DESKTOP_VIDEO_CAPTURE.get_raw(), Screen);
        take(Media::DESKTOP_AUDIO_CAPTURE.get_raw(), SystemAudio);
    } else {
        take(Web::CAMERA_STREAM.get_raw(), Camera);
        take(Web::MIC_STREAM.get_raw(), Microphone);
        take(Web::CLIPBOARD.get_raw(), Clipboard);
        take(Web::GEOLOCATION.get_raw(), Location);
        take(Web::MULTIPLE_DOWNLOADS.get_raw(), Downloads);
        take(Web::LOCAL_NETWORK.get_raw(), Network);
        take(Web::LOOPBACK_NETWORK.get_raw(), Loopback);
        take(
            Web::LOCAL_NETWORK_ACCESS_DEPRECATED.get_raw(),
            LegacyNetwork,
        );
        take(Web::MIDI_SYSEX.get_raw(), Midi);
        take(Web::WINDOW_MANAGEMENT.get_raw(), Windows);
        take(Web::FILE_SYSTEM_ACCESS.get_raw(), Files);
        take(Web::POINTER_LOCK.get_raw(), Pointer);
        take(Web::KEYBOARD_LOCK.get_raw(), Keyboard);
        take(Web::STORAGE_ACCESS.get_raw(), Storage);
        take(Web::LOCAL_FONTS.get_raw(), Fonts);
        take(Web::IDLE_DETECTION.get_raw(), Idle);
        take(Web::SENSORS.get_raw(), Sensors);
        take(Web::REGISTER_PROTOCOL_HANDLER.get_raw(), Protocol);
    }
    // Never approve only the recognized portion of an all-or-nothing request.
    (mask == 0 && !kinds.is_empty()).then_some(kinds)
}

#[derive(Clone, Debug)]
pub struct Question {
    pub id: i32,
    pub origin: String,
    pub page: String,
    pub kinds: Vec<Permission>,
}

impl Question {
    fn new(request: &str, page: &str, mask: u32, media: bool) -> Option<Self> {
        static NEXT: AtomicI32 = AtomicI32::new(1);
        let origin = origin_of(request)?;
        let page = origin_of(page)?;
        let kinds = decode(mask, media)?;
        // Storage access is explicitly about a third party embedded on this page.
        if origin != page && kinds != [Permission::Storage] {
            return None;
        }
        Some(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            origin,
            page,
            kinds,
        })
    }

    pub fn once(&self) -> bool {
        self.kinds.iter().any(|kind| kind.once())
    }

    pub fn prompt(&self) -> String {
        let mut names = self
            .kinds
            .iter()
            .map(|kind| kind.label().to_lowercase())
            .collect::<Vec<_>>();
        let last = names.pop().unwrap_or_default();
        let names = if names.is_empty() {
            last
        } else {
            format!("{} and {last}", names.join(", "))
        };
        let site = if self.origin == self.page {
            self.origin.clone()
        } else {
            format!("{} on {}", self.origin, self.page)
        };
        format!("Allow {names} for {site}?")
    }
}

enum Reply {
    Media(MediaAccessCallback, u32),
    Web(PermissionPromptCallback, u64),
}

impl Reply {
    fn finish(self, decision: Option<Decision>) {
        match self {
            Self::Media(cb, mask) if decision == Some(Decision::Allow) => cb.cont(mask),
            Self::Media(cb, _) => cb.cancel(),
            Self::Web(cb, _) => cb.cont(match decision {
                Some(Decision::Allow) => PermissionRequestResult::ACCEPT,
                Some(Decision::Block) => PermissionRequestResult::DENY,
                None => PermissionRequestResult::DISMISS,
            }),
        }
    }
}

pub(super) struct Pending {
    question: Question,
    reply: Reply,
}

pub(super) fn cancel(cdp: &RefCell<CdpState>) {
    let pending = std::mem::take(&mut cdp.borrow_mut().permissions);
    if !pending.is_empty() {
        let tab = cdp.borrow().tab;
        for request in pending {
            request.reply.finish(None);
        }
        post_engine(tab, EngineEvent::PermissionChanged);
    }
}

fn page_url(browser: &Browser) -> Option<String> {
    let frame = browser.main_frame()?;
    (frame.is_valid() != 0).then(|| CefString::from(&frame.url()).to_string())
}

// Chromium stores exceptions under primary,secondary content setting patterns.
// Use only concrete HTTP(S) origins. Never turn a wildcard into a site grant.
fn exception_origin(pattern: &str) -> Option<String> {
    let (primary, _) = pattern.split_once(',')?;
    if primary.contains('*') {
        return None;
    }
    origin_of(primary)
}

fn keys(dict: &DictionaryValue) -> Result<CefStringList, String> {
    let mut list = CefStringList::new();
    if dict.keys(Some(&mut list)) == 0 {
        return Err("Could not read the account's site permissions.".into());
    }
    Ok(list)
}

fn matches_answer(value: impl Into<i64>, answer: Option<Decision>) -> bool {
    let value = value.into();
    match answer {
        Some(Decision::Allow) => value == i64::from(ContentSettingValues::ALLOW.get_raw()),
        Some(Decision::Block) => value == i64::from(ContentSettingValues::BLOCK.get_raw()),
        None => false,
    }
}

impl WebView {
    // When the last view closed, this account stopped receiving edits. Include
    // exceptions absent from config: Reset removes the origin entirely. Leave
    // unrelated Chromium settings alone and let the next request use app policy.
    pub fn reconcile_permissions(&self, saved: &Decisions) -> Result<(), String> {
        let context = self
            .host()
            .and_then(|host| host.request_context())
            .ok_or("Account profile unavailable")?;
        let mut exceptions = context
            .all_preferences(0)
            .ok_or("Could not read account preferences")?;
        for key in ["profile", "content_settings", "exceptions"] {
            let Some(child) = exceptions.dictionary(Some(&CefString::from(key))) else {
                return Ok(());
            };
            exceptions = child;
        }
        let mut origins = std::collections::BTreeSet::new();
        for group in keys(&exceptions)? {
            if let Some(sites) = exceptions.dictionary(Some(&CefString::from(group.as_str()))) {
                origins.extend(
                    keys(&sites)?
                        .into_iter()
                        .filter_map(|key| exception_origin(&key)),
                );
            }
        }
        if origins.is_empty() {
            return Ok(());
        }
        for &kind in Permission::ALL {
            for &setting in kind.settings() {
                let mut default = context.website_setting(None, None, setting);
                for origin in &origins {
                    let url = CefString::from(origin.as_str());
                    let Some(value) = context.website_setting(Some(&url), Some(&url), setting)
                    else {
                        continue;
                    };
                    let answer = saved.get(origin).and_then(|site| site.get(&kind)).copied();
                    if value.get_type() == ValueType::INT && matches_answer(value.int(), answer) {
                        continue;
                    }
                    if default
                        .as_mut()
                        .is_none_or(|d| value.is_equal(Some(d)) == 0)
                    {
                        context.set_website_setting(Some(&url), Some(&url), setting, None);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn permission(&self) -> Option<Question> {
        self.cdp
            .borrow()
            .permissions
            .first()
            .map(|p| p.question.clone())
    }

    /// Take before calling CEF: Continue can synchronously dismiss a prompt.
    pub fn answer_permission(&self, id: i32, decision: Option<Decision>) -> bool {
        let pending = {
            let mut state = self.cdp.borrow_mut();
            if state
                .permissions
                .first()
                .is_none_or(|p| p.question.id != id)
            {
                return false;
            }
            state.permissions.remove(0)
        };
        let valid = page_url(&self.browser)
            .and_then(|url| origin_of(&url))
            .as_ref()
            == Some(&pending.question.page);
        pending.reply.finish(if valid { decision } else { None });
        valid
    }
}

fn enqueue(
    cdp: &RefCell<CdpState>,
    browser: Option<&mut Browser>,
    origin: Option<&CefString>,
    mask: u32,
    reply: Reply,
) -> i32 {
    let question = browser.and_then(|b| page_url(b)).and_then(|page| {
        Question::new(
            &origin?.to_string(),
            &page,
            mask,
            matches!(reply, Reply::Media(..)),
        )
    });
    let mut state = cdp.borrow_mut();
    let Some(question) = question.filter(|_| !state.closing) else {
        drop(state);
        reply.finish(None);
        return 1;
    };
    state.permissions.push(Pending { question, reply });
    let tab = state.tab;
    drop(state);
    post_engine(tab, EngineEvent::PermissionChanged);
    1
}

pub(super) fn handler(cdp: Rc<RefCell<CdpState>>) -> PermissionHandler {
    SitePermissions::new(cdp)
}

wrap_permission_handler! {
    struct SitePermissions { cdp: Rc<RefCell<CdpState>>, }
    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self, browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            origin: Option<&CefString>, mask: u32, callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            let Some(callback) = callback else { return 0 };
            if !frame.is_some_and(|f| f.is_main() != 0 && f.is_valid() != 0) {
                callback.cancel();
                return 1;
            }
            enqueue(&self.cdp, browser, origin, mask, Reply::Media(callback.clone(), mask))
        }

        fn on_show_permission_prompt(
            &self, browser: Option<&mut Browser>, prompt_id: u64,
            origin: Option<&CefString>, mask: u32, callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            let Some(callback) = callback else { return 0 };
            enqueue(&self.cdp, browser, origin, mask, Reply::Web(callback.clone(), prompt_id))
        }

        fn on_dismiss_permission_prompt(&self, _browser: Option<&mut Browser>, prompt_id: u64, _result: PermissionRequestResult) {
            let mut state = self.cdp.borrow_mut();
            if let Some(i) = state.permissions.iter().position(|p| matches!(p.reply, Reply::Web(_, id) if id == prompt_id)) {
                let pending = state.permissions.remove(i);
                let tab = state.tab;
                drop(state);
                drop(pending);
                post_engine(tab, EngineEvent::PermissionChanged);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Permission::*;

    #[test]
    fn dormant_account_exceptions_include_reset_sites_and_nonstandard_ports() {
        assert_eq!(
            exception_origin("https://a.test:443,*").as_deref(),
            Some("https://a.test")
        );
        assert_eq!(
            exception_origin("https://a.test:8443,https://a.test:8443").as_deref(),
            Some("https://a.test:8443")
        );
        for pattern in ["*,*", "https://[*.]a.test,*", "chrome://settings,*"] {
            assert!(exception_origin(pattern).is_none());
        }
        let allow = i64::from(ContentSettingValues::ALLOW.get_raw());
        let block = i64::from(ContentSettingValues::BLOCK.get_raw());
        assert!(matches_answer(allow, Some(Decision::Allow)));
        assert!(matches_answer(block, Some(Decision::Block)));
        assert!(!matches_answer(allow, Some(Decision::Block)));
        assert!(!matches_answer(block, Some(Decision::Allow)));
        assert!(!matches_answer(allow, None));
        assert!(!matches_answer(block, None));
    }

    #[test]
    fn exact_origin_and_full_mask_are_required() {
        let site = "http://127.0.0.1:8000";
        let page = format!("{site}/chat");
        let audio = Media::DEVICE_AUDIO_CAPTURE.get_raw() as u32;
        let video = Media::DEVICE_VIDEO_CAPTURE.get_raw() as u32;
        assert_eq!(
            Question::new(site, &page, audio | video, true)
                .unwrap()
                .kinds,
            [Camera, Microphone]
        );
        for other in [
            "http://127.0.0.1:8001",
            "https://127.0.0.1:8000",
            "http://localhost:8000",
            "data:,",
            "http://127.0.0.1:8000@example.org",
        ] {
            assert!(Question::new(other, &page, audio, true).is_none());
            assert!(Question::new(site, other, audio, true).is_none());
            assert!(Question::new(other, &page, Web::CLIPBOARD.get_raw() as u32, false).is_none());
        }
        assert!(decode(audio | 0x80000000, true).is_none());
        assert!(decode(0, false).is_none());
        assert!(decode(
            (Web::CLIPBOARD.get_raw() | Web::NOTIFICATIONS.get_raw()) as u32,
            false
        )
        .is_none());
    }

    #[test]
    fn desktop_audio_never_inherits_a_device_grant() {
        let mask = Media::DESKTOP_AUDIO_CAPTURE.get_raw() | Media::DESKTOP_VIDEO_CAPTURE.get_raw();
        let q = Question::new("https://a.test", "https://a.test/", mask as u32, true).unwrap();
        assert_eq!(q.kinds, [Screen, SystemAudio]);
        assert!(q.once());
        let storage = Question::new(
            "https://b.test",
            "https://a.test",
            Web::STORAGE_ACCESS.get_raw() as u32,
            false,
        )
        .unwrap();
        assert!(storage.once());
        assert!(
            storage.prompt().contains(&storage.origin) && storage.prompt().contains(&storage.page)
        );
    }

    #[test]
    fn local_and_loopback_permissions_stay_distinct() {
        let mask = Web::LOCAL_NETWORK.get_raw() | Web::LOOPBACK_NETWORK.get_raw();
        assert_eq!(decode(mask as u32, false).unwrap(), [Network, Loopback]);
        assert_eq!(
            decode(Web::LOCAL_NETWORK_ACCESS_DEPRECATED.get_raw() as u32, false).unwrap(),
            [LegacyNetwork]
        );
    }
}
