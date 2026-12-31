//! One blank CEF browser per PDF operation. No tab, history, page hooks or
//! persistent profile. Only the owning view can feed bytes to this browser.
use super::*;
use serde_json::{json, Value};

const URL: &str = "data:text/html,<title>Tachyon%20PDF%20decoder</title>";
type Reply = Result<Value, String>;
type Pending = Box<dyn FnOnce(Reply)>;

pub(super) struct Decoder {
    session: String,
    /// The PDF tab's state, whose frame request this decoder's stop must end.
    source: Weak<RefCell<CdpState>>,
    view: RefCell<Option<Rc<WebView>>>,
    tasks: TaskManager,
    task: Cell<Option<i64>>,
    timer: slint::Timer,
    pending: RefCell<Option<Pending>>,
    error: RefCell<Option<String>>,
}

fn finish_reply(
    error: &RefCell<Option<String>>,
    pending: &RefCell<Option<Pending>>,
    result: Reply,
) -> bool {
    if error.borrow().is_some() {
        return false;
    }
    if let Some(done) = pending.take() {
        done(result);
        return true;
    }
    false
}

impl Decoder {
    fn reply(&self, result: Reply) {
        if let Some(done) = self.pending.take() {
            done(result);
        }
    }

    fn reply_if_active(&self, result: Reply) -> bool {
        finish_reply(&self.error, &self.pending, result)
    }

    fn stop(&self, reason: &str, kill: bool) {
        if self.error.borrow().is_some() {
            return;
        }
        self.error.replace(Some(reason.to_owned()));
        self.timer.stop();
        let task = self.task.take();
        if let (true, Some(id)) = (kill, task) {
            // CEF task IDs are unique for the application lifetime. Never
            // signal an OS PID which might have been recycled after a crash.
            if self.tasks.kill_task(id) == 0 {
                log!("PDF decoder task {id} could not be terminated or already exited");
            } else {
                log!("Stopped PDF decoder task {id}: {reason}");
            }
        }
        // Answer before dropping the helper view so Drop for WebView cannot
        // deliver a generic close error ahead of the stored stop reason.
        // The byte relay waits on the PDF frame, whose renderer may never
        // answer. End it with the decoder, not at the dispatch timeout.
        if let Some(source) = self.source.upgrade() {
            fail_frame_call(&source, reason);
        }
        self.reply(Err(reason.into()));
        self.view.take();
    }

    /// Frame requests for this session run only while the decoder can still end them.
    pub(super) fn accepts(&self, session: &str) -> bool {
        self.session == session && self.error.borrow().is_none() && self.task.get().is_some()
    }

    fn ready(&self, browser: &Browser, expected: &RequestContext) {
        if self.error.borrow().is_some() || self.task.get().is_some() {
            return;
        }
        // cef_request_context.h guarantees that distinct contexts cannot
        // share renderers. Check the actual context, including the case
        // where single-process Chromium ignores the requested context.
        let actual = browser.host().and_then(|host| host.request_context());
        if !actual.is_some_and(|mut ctx| expected.is_same(Some(&mut ctx)) != 0) {
            return self.stop("Could not isolate PDF decoder", false);
        }
        let id = self.tasks.task_id_for_browser_id(browser.identifier());
        if !WebView::task_info(&self.tasks, id)
            .is_some_and(|info| info.type_ == TaskType::RENDERER && info.is_killable != 0)
        {
            return self.stop("No killable PDF decoder renderer", false);
        }
        self.task.set(Some(id));
        self.reply(Ok(Value::Null));
    }
}

wrap_load_handler! {
    struct PdfLoad {
        decoder: Weak<Decoder>,
        context: RequestContext,
    }
    impl LoadHandler {
        fn on_load_end(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, _status: i32) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                if let (Some(decoder), Some(browser)) = (self.decoder.upgrade(), browser) {
                    decoder.ready(browser, &self.context);
                }
            }
        }
    }
}

wrap_request_handler! {
    struct PdfRequest { decoder: Weak<Decoder>, }
    impl RequestHandler {
        fn on_render_process_terminated(&self, _browser: Option<&mut Browser>,
            _status: TerminationStatus, _code: i32, _text: Option<&CefString>) {
            if let Some(decoder) = self.decoder.upgrade() {
                decoder.stop("PDF decoding failed: decoder renderer exited", false);
            }
        }
    }
}

wrap_client! {
    struct PdfClient {
        life: LifeSpanHandler,
        load: LoadHandler,
        request: RequestHandler,
    }
    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(self.life.clone()) }
        fn load_handler(&self) -> Option<LoadHandler> { Some(self.load.clone()) }
        fn request_handler(&self) -> Option<RequestHandler> { Some(self.request.clone()) }
    }
}

impl WebView {
    pub fn start_pdf_decoder(
        &self,
        session: String,
        deadline: Instant,
        done: impl FnOnce(Reply) + 'static,
    ) -> Result<(), String> {
        if self.decoder.borrow().is_some() {
            return Err("A PDF request is already running on this tab".into());
        }
        let mut context = Profile::Private
            .context()?
            .ok_or("Missing private PDF profile")?;
        let mut source = self
            .host()
            .and_then(|h| h.request_context())
            .ok_or("PDF frame closed")?;
        if context.is_sharing_with(Some(&mut source)) != 0
            || command_line_get_global()
                .is_none_or(|cmd| cmd.has_switch(Some(&CefString::from("single-process"))) != 0)
        {
            return Err("Could not isolate PDF decoder".into());
        }
        let decoder = Rc::new(Decoder {
            session,
            source: Rc::downgrade(&self.cdp),
            view: RefCell::default(),
            tasks: task_manager_get().ok_or("PDF task manager unavailable")?,
            task: Cell::default(),
            timer: slint::Timer::default(),
            pending: RefCell::new(Some(Box::new(done))),
            error: RefCell::default(),
        });
        let parent = self.cdp.borrow().parent;
        let cdp = Rc::new(RefCell::new(CdpState::new(0, parent)));
        let weak = Rc::downgrade(&decoder);
        let created: CreatedCb = Rc::new(RefCell::new(Some(Box::new(move |result| {
            let Some(d) = weak.upgrade() else { return };
            if d.error.borrow().is_some() {
                return;
            }
            match result {
                Ok(view) => {
                    view.set_visibility(PageVisibility::Background);
                    d.view.replace(Some(Rc::new(view)));
                }
                Err(error) => d.stop(&error, false),
            }
        }))));
        let mut client = PdfClient::new(
            TachyonLifeSpanHandler::new(0, cdp.clone(), created),
            PdfLoad::new(Rc::downgrade(&decoder), context.clone()),
            PdfRequest::new(Rc::downgrade(&decoder)),
        );
        let window = WindowInfo {
            runtime_style: RuntimeStyle::ALLOY,
            ..Default::default()
        }
        .set_as_child(
            parent.as_cef_handle(),
            &Rect {
                x: -2,
                y: -2,
                width: 1,
                height: 1,
            },
        );
        if browser_host_create_browser(
            Some(&window),
            Some(&mut client),
            Some(&CefString::from(URL)),
            Some(&BrowserSettings::default()),
            None,
            Some(&mut context),
        ) == 0
        {
            return Err("Could not create isolated PDF decoder".into());
        }
        BROWSERS.with_borrow_mut(|views| views.push(cdp));
        let weak = Rc::downgrade(&decoder);
        decoder.timer.start(
            slint::TimerMode::SingleShot,
            deadline.saturating_duration_since(Instant::now()),
            move || {
                if let Some(d) = weak.upgrade() {
                    d.stop("PDF decoding timed out", true);
                }
            },
        );
        self.decoder.replace(Some(decoder));
        schedule_pump(0);
        Ok(())
    }

    pub fn eval_pdf(
        &self,
        session: &str,
        script: String,
        done: impl FnOnce(Reply) + 'static,
    ) -> Result<(), String> {
        let decoder = self
            .decoder
            .borrow()
            .clone()
            .filter(|d| d.session == session)
            .ok_or("PDF decoder closed")?;
        if let Some(error) = decoder.error.borrow().as_ref() {
            return Err(error.clone());
        }
        let view = decoder
            .view
            .borrow()
            .clone()
            .ok_or("PDF decoder unavailable")?;
        if decoder.task.get().is_none() || decoder.pending.borrow().is_some() {
            return Err("PDF decoder is not ready".into());
        }
        decoder.pending.replace(Some(Box::new(done)));
        let weak = Rc::downgrade(&decoder);
        let mut params = json!({"awaitPromise":true, "returnByValue":true});
        params["expression"] = Value::String(script);
        view.agent_cdp("Runtime.evaluate", params, move |result| {
            if let Some(d) = weak.upgrade() {
                d.reply_if_active(result);
            }
        });
        Ok(())
    }

    pub fn close_pdf_decoder(&self, session: Option<&str>) {
        // Stopping runs callbacks, so let go of the slot first.
        let decoder = self
            .decoder
            .borrow_mut()
            .take_if(|d| session.is_none_or(|s| s == d.session));
        if let Some(d) = decoder {
            d.stop("PDF request cancelled", session.is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_reply_ignores_late_callbacks_after_stop_reason_is_stored() {
        let error = RefCell::new(None);
        let received = Rc::new(RefCell::new(None));
        let slot = received.clone();
        let pending: RefCell<Option<Pending>> = RefCell::new(Some(Box::new(move |reply| {
            *slot.borrow_mut() = Some(reply);
        })));

        error.replace(Some("PDF decoding timed out".into()));
        assert!(!finish_reply(
            &error,
            &pending,
            Err("Browser view closed before responding".into()),
        ));
        assert!(received.borrow().is_none());
        assert!(pending.borrow().is_some());

        error.replace(None);
        assert!(finish_reply(&error, &pending, Ok(json!({"ok": true}))));
        assert_eq!(*received.borrow(), Some(Ok(json!({"ok": true}))));
        assert!(!finish_reply(
            &error,
            &pending,
            Err("Browser view closed before responding".into()),
        ));
    }
}
