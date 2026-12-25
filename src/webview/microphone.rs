//! Alloy denies media requests unless the client handles them explicitly.
use super::*;
use crate::notifications::origin_of;

thread_local! {
    static ORIGINS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn set_microphone_origins(origins: &[String]) {
    ORIGINS.with_borrow_mut(|sites| *sites = origins.to_vec());
}

pub(super) fn handler() -> Option<PermissionHandler> {
    ORIGINS.with_borrow(|sites| (!sites.is_empty()).then(Microphone::new))
}

fn allows(sites: &[String], request: &str, page: &str, permissions: u32) -> bool {
    if permissions != MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32 {
        return false;
    }
    let Some(origin) = origin_of(request) else {
        return false;
    };
    sites.contains(&origin) && origin_of(page).as_ref() == Some(&origin)
}

wrap_permission_handler! {
    struct Microphone;
    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            let (Some(frame), Some(origin), Some(callback)) = (frame, requesting_origin, callback)
            else { return 0 };
            if frame.is_main() == 0 || frame.is_valid() == 0 {
                return 0;
            }
            let request = origin.to_string();
            let page = CefString::from(&frame.url()).to_string();
            if !ORIGINS.with_borrow(|sites| allows(sites, &request, &page, requested_permissions)) {
                return 0;
            }
            callback.cont(requested_permissions);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_configured_origin_on_its_own_page_can_use_audio() {
        let site = "http://127.0.0.1:8000";
        let page = format!("{site}/chat");
        let audio = MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32;
        let sites = vec![site.to_owned()];
        assert!(allows(&sites, &format!("{site}/"), &page, audio));
        assert!(!allows(&[], site, &page, audio));
        for other in [
            "http://127.0.0.1:8001",
            "https://127.0.0.1:8000",
            "http://localhost:8000",
            "data:,",
            "http://127.0.0.1:8000@example.org",
        ] {
            assert!(!allows(&sites, other, &page, audio));
            assert!(!allows(&sites, site, other, audio));
        }
        for other in [
            MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE,
            MediaAccessPermissionTypes::DESKTOP_AUDIO_CAPTURE,
            MediaAccessPermissionTypes::DESKTOP_VIDEO_CAPTURE,
        ] {
            let mask = other.get_raw() as u32;
            assert!(!allows(&sites, site, &page, mask));
            assert!(!allows(&sites, site, &page, audio | mask));
        }
    }
}
