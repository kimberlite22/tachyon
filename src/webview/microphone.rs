//! A media callback belongs to one CEF document. Only the UI thread touches it.
use super::*;
use crate::notifications::origin_of;

pub(super) struct Request {
    origin: String,
    callbacks: Vec<MediaAccessCallback>,
}

impl Request {
    fn finish(self, allow: bool) {
        for callback in self.callbacks {
            if allow {
                callback.cont(MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32);
            } else {
                callback.cancel();
            }
        }
    }
}

pub(super) fn cancel(cdp: &RefCell<CdpState>) {
    let pending = cdp.borrow_mut().microphone.take();
    if let Some(request) = pending {
        request.finish(false);
    }
}

impl WebView {
    pub fn microphone_origin(&self) -> Option<String> {
        self.cdp
            .borrow()
            .microphone
            .as_ref()
            .map(|r| r.origin.clone())
    }

    pub fn answer_microphone(&self, origin: &str, allow: bool) {
        let pending = self
            .cdp
            .borrow_mut()
            .microphone
            .take_if(|r| r.origin == origin);
        if let Some(request) = pending {
            let current = self.browser.main_frame().is_some_and(|frame| {
                frame.is_valid() != 0
                    && origin_of(&CefString::from(&frame.url()).to_string()).as_deref()
                        == Some(origin)
            });
            request.finish(allow && current);
        }
    }
}

pub(super) fn handler(cdp: Rc<RefCell<CdpState>>) -> PermissionHandler {
    Microphone::new(cdp)
}

fn eligible(request: &str, page: &str, permissions: u32) -> bool {
    permissions == MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32
        && origin_of(request).is_some_and(|origin| origin_of(page).as_ref() == Some(&origin))
}

wrap_permission_handler! {
    struct Microphone { cdp: Rc<RefCell<CdpState>>, }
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
            if !eligible(&request, &page, requested_permissions) { return 0; }
            let Some(origin) = origin_of(&request) else { return 0 };
            let mut state = self.cdp.borrow_mut();
            if state.closing { return 0; }
            if let Some(pending) = &mut state.microphone {
                if pending.origin != origin { return 0; }
                pending.callbacks.push(callback.clone());
                return 1;
            }
            state.microphone = Some(Box::new(Request {origin, callbacks: vec![callback.clone()]}));
            let tab = state.tab;
            drop(state);
            post_engine(tab, EngineEvent::MicrophoneRequested);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_same_origin_audio_can_ask() {
        let site = "http://127.0.0.1:8000";
        let page = format!("{site}/chat");
        let audio = MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw() as u32;
        assert!(eligible(&format!("{site}/"), &page, audio));
        for other in [
            "http://127.0.0.1:8001",
            "https://127.0.0.1:8000",
            "http://localhost:8000",
            "data:,",
            "http://127.0.0.1:8000@example.org",
        ] {
            assert!(!eligible(other, &page, audio));
            assert!(!eligible(site, other, audio));
        }
        for other in [
            MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE,
            MediaAccessPermissionTypes::DESKTOP_AUDIO_CAPTURE,
            MediaAccessPermissionTypes::DESKTOP_VIDEO_CAPTURE,
        ] {
            let mask = other.get_raw() as u32;
            assert!(!eligible(site, &page, mask));
            assert!(!eligible(site, &page, audio | mask));
        }
    }
}
