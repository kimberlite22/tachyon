//! CEF's AuthCallback wraps a non-Send RefGuard. Only the IO thread owns, answers
//! and releases it. The window sees the challenge and a one-use request ID.
use super::*;
use std::collections::VecDeque;

thread_local! {
    static CALLBACKS: RefCell<HashMap<i32, AuthCallback>> = RefCell::default();
}

static NEXT_ID: AtomicI32 = AtomicI32::new(1);

#[derive(Clone)]
pub(crate) struct Challenge {
    pub id: i32,
    pub title: String,
    pub realm: String,
}

impl Challenge {
    pub(super) fn new(proxy: bool, host: &str, port: i32, origin: &str, realm: &str) -> Self {
        let mut authority = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        // A proxy's port is independent of the destination's scheme.
        let standard = !proxy
            && ((port == 80 && origin.starts_with("http://"))
                || (port == 443 && origin.starts_with("https://")));
        if port > 0 && !standard {
            authority.push_str(&format!(":{port}"));
        }
        let target = if proxy { "proxy " } else { "" };
        // A server controls the realm. Keep it separate from the trusted authority,
        // and prevent line breaks and directional overrides from rearranging the bar.
        let realm = realm
            .chars()
            .filter(|c| {
                !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .collect();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            id: if id == 0 {
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            } else {
                id
            },
            title: format!("Sign in to {target}{authority}"),
            realm,
        }
    }
}

// Each browser has its own queue. None closes it to late requests, including
// requests racing with tab destruction while the event loop is stopping.
pub(super) struct Queue(Mutex<Option<VecDeque<Challenge>>>);

impl Queue {
    pub(super) fn new() -> Self {
        Self(Mutex::new(Some(VecDeque::new())))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<VecDeque<Challenge>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn request(&self, tab: TabId, challenge: Challenge, callback: &AuthCallback) -> i32 {
        let mut state = self.lock();
        let Some(queue) = state.as_mut() else {
            return 0;
        };
        if queue.is_empty()
            && slint::invoke_from_event_loop(move || {
                post_engine(tab, EngineEvent::AuthChanged);
            })
            .is_err()
        {
            return 0;
        }
        CALLBACKS.with_borrow_mut(|callbacks| callbacks.insert(challenge.id, callback.clone()));
        queue.push_back(challenge);
        1
    }

    pub(super) fn current(&self) -> Option<Challenge> {
        self.lock().as_ref()?.front().cloned()
    }

    fn take(&self, id: i32) -> bool {
        let mut state = self.lock();
        let Some(queue) = state.as_mut() else {
            return false;
        };
        if queue.front().is_none_or(|first| first.id != id) {
            return false;
        }
        queue.pop_front();
        true
    }

    pub(super) fn answer(&self, id: i32, credentials: Option<(String, String)>) {
        if self.take(id) {
            finish(id, credentials);
        }
    }

    pub(super) fn cancel(&self, closing: bool) -> bool {
        let pending = {
            let mut state = self.lock();
            if closing {
                state.take()
            } else {
                state.as_mut().map(std::mem::take)
            }
        };
        let Some(queue) = pending.filter(|q| !q.is_empty()) else {
            return false;
        };
        for request in queue {
            finish(request.id, None);
        }
        true
    }
}

fn finish(id: i32, credentials: Option<(String, String)>) {
    let mut task = AnswerAuth::new(id, credentials);
    if post_task(ThreadId::IO, Some(&mut task)) == 0 {
        log!("CEF could not dispatch the authentication response to its IO thread");
    }
}

wrap_task! {
    struct AnswerAuth {
        id: i32,
        credentials: Option<(String, String)>,
    }
    impl Task {
        fn execute(&self) {
            let Some(callback) = CALLBACKS.with_borrow_mut(|callbacks| callbacks.remove(&self.id))
                else { return };
            if let Some((username, password)) = &self.credentials {
                callback.cont(Some(&CefString::from(username.as_str())), Some(&CefString::from(password.as_str())));
            } else {
                callback.cancel();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_and_closed_views_cannot_start_a_challenge() {
        let disabled = SharedView::default();
        disabled.close_auth();
        assert!(disabled.begin_auth().is_none());
        let view = SharedView::default();
        assert!(view.auth().is_none());
        let queue = view.begin_auth().unwrap();
        assert!(queue.lock().is_some());
        view.close_auth();
        assert!(queue.lock().is_none());
    }

    #[test]
    fn destination_and_realm_are_separate() {
        let site = Challenge::new(
            false,
            "router.test",
            80,
            "http://router.test",
            "Admin\r\n\u{202e}",
        );
        assert!(site.title.ends_with("router.test"));
        assert_eq!(site.realm, "Admin");
        let ipv6 = Challenge::new(false, "::1", 443, "http://[::1]:443", "");
        assert!(ipv6.title.ends_with("[::1]:443"));
        let proxy = Challenge::new(true, "proxy.test", 443, "https://site.test", "");
        assert!(proxy.title.ends_with("proxy.test:443"));
        assert!(!proxy.title.contains("site.test"));
    }

    #[test]
    fn only_the_displayed_request_can_be_answered_once() {
        let queue = Queue::new();
        let make = || Challenge::new(false, "router.test", 443, "https://router.test", "");
        let (a, b) = (make(), make());
        queue
            .lock()
            .as_mut()
            .unwrap()
            .extend([a.clone(), b.clone()]);
        assert!(!queue.take(b.id));
        assert!(queue.take(a.id));
        assert!(!queue.take(a.id));
        assert_eq!(queue.current().unwrap().id, b.id);
        assert!(queue.take(b.id));
        assert!(!queue.cancel(true));
        assert!(queue.lock().is_none());
    }
}
