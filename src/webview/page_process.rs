//! What Tachyon runs inside Chromium's page processes, which start as this same program:
//! 1. The notification API for tab pages ([`crate::notifications::page_script`]).
//! 2. Tachyon's cross-frame autofill script ([`crate::autofill::PAGE_SCRIPT`]), running inside a
//!    private V8 closure per frame (main frame and cross-origin payment iframes) with nothing
//!    exposed on `window`.
//!
//! It goes in as each page's JavaScript starts, before the page's own scripts, including a new
//! tab's first page. The DevTools route cannot reach that page: Chromium holds DevTools messages
//! while a page loads, and a new tab has no page process before its first load.
//!
//! A page process learns the user's answers from its command line when it starts
//! ([`ANSWERS_SWITCH`]) and from a message when they change ([`ANSWERS_MESSAGE`]). It knows a tab
//! from the extra information Tachyon gives each tab's browser ([`TAB_KEY`]): DevTools and other
//! views get nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use cef::*;

use crate::{autofill, notifications};

/// The page process switches with the answers for ordinary and for private tabs.
pub(super) const ANSWERS_SWITCH: &str = "tachyon-notify";
pub(super) const PRIVATE_ANSWERS_SWITCH: &str = "tachyon-notify-private";
/// The message with both kinds' new answers, ordinary first.
pub(super) const ANSWERS_MESSAGE: &str = "tachyon-notify-answers";
/// In a tab's extra information: whether the tab is private.
pub(super) const TAB_KEY: &str = "tachyon-tab-private";

/// Autofill IPC message names between renderer frames and the browser process.
pub(super) const AUTOFILL_EVENT_MSG: &str = "tachyon-autofill-event";
pub(super) const AUTOFILL_FILL_MSG: &str = "tachyon-autofill-fill";
pub(super) const AUTOFILL_FILL_DONE_MSG: &str = "tachyon-autofill-fill-done";
pub(super) const AUTOFILL_POPUP_MSG: &str = "tachyon-autofill-popup";
pub(super) const AUTOFILL_RECT_REQ_MSG: &str = "tachyon-autofill-rect-req";
pub(super) const AUTOFILL_RECT_RES_MSG: &str = "tachyon-autofill-rect-res";

struct FrameApi {
    browser_id: i32,
    context: V8Context,
    api: V8Value,
}

#[derive(Default)]
struct State {
    /// Tabs in this process, by browser id: whether each is private.
    tabs: HashMap<i32, bool>,
    /// The notification page script for ordinary and private tabs, built when first needed.
    scripts: [Option<Rc<str>>; 2],
    /// Answers from a message, which replace the command line's.
    answers: Option<[String; 2]>,
    /// Live autofill closures keyed by frame identifier; released in `on_context_released`.
    frames: HashMap<String, FrameApi>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn launch_answers(switch: &str) -> String {
    command_line_get_global()
        .map(|line| CefString::from(&line.switch_value(Some(&CefString::from(switch)))).to_string())
        .unwrap_or_default()
}

fn script(private: bool) -> Rc<str> {
    STATE.with_borrow_mut(|state| {
        let kind = usize::from(private);
        if let Some(script) = &state.scripts[kind] {
            return script.clone();
        }
        let answers = match &state.answers {
            Some(answers) => answers[kind].clone(),
            None => launch_answers(if private {
                PRIVATE_ANSWERS_SWITCH
            } else {
                ANSWERS_SWITCH
            }),
        };
        let script: Rc<str> = notifications::page_script(&answers).into();
        state.scripts[kind] = Some(script.clone());
        script
    })
}

wrap_v8_handler! {
    struct AutofillSendHandler {
        frame_id: String,
    }

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> i32 {
            let Some(payload) = arguments
                .and_then(|a| a.first())
                .and_then(|v| v.as_ref())
                .filter(|v| v.is_string() != 0)
                .map(|v| CefString::from(&v.string_value()).to_string())
            else {
                return 1;
            };
            let Some(ctx) = v8_context_get_current_context() else {
                return 1;
            };
            let Some(frame) = ctx.frame() else {
                return 1;
            };
            if let Some(mut msg) = process_message_create(Some(&CefString::from(AUTOFILL_EVENT_MSG)))
            {
                if let Some(args) = msg.argument_list() {
                    args.set_string(0, Some(&CefString::from(self.frame_id.as_str())));
                    args.set_string(1, Some(&CefString::from(payload.as_str())));
                }
                frame.send_process_message(ProcessId::BROWSER, Some(&mut msg));
            }
            1
        }
    }
}

fn install_autofill(browser_id: i32, frame: &Frame, context: &mut V8Context) {
    let frame_id = CefString::from(&frame.identifier()).to_string();
    if frame_id.is_empty() {
        return;
    }
    let (mut factory, mut exception) = (None, None);
    let ok = context.eval(
        Some(&CefString::from(autofill::PAGE_SCRIPT)),
        Some(&CefString::from("tachyon://autofill")),
        1,
        Some(&mut factory),
        Some(&mut exception),
    );
    let Some(factory) = factory.filter(|f| ok != 0 && f.is_function() != 0) else {
        return;
    };
    if context.enter() == 0 {
        return;
    }
    let mut handler = AutofillSendHandler::new(frame_id.clone());
    let send_fn = v8_value_create_function(Some(&CefString::from("send")), Some(&mut handler));
    let api = send_fn.and_then(|fn_val| {
        factory.execute_function_with_context(Some(context), None, Some(&[Some(fn_val)]))
    });
    context.exit();
    if let Some(api) = api.filter(|v| v.is_object() != 0) {
        STATE.with_borrow_mut(|state| {
            state.frames.insert(
                frame_id,
                FrameApi {
                    browser_id,
                    context: context.clone(),
                    api,
                },
            );
        });
    }
}

fn call_frame_fill(frame_id: &str, payload_json: &str) -> String {
    STATE.with_borrow(|state| {
        let Some(entry) = state.frames.get(frame_id) else {
            return r#"{"filled":[]}"#.into();
        };
        let mut ctx = entry.context.clone();
        if ctx.enter() == 0 {
            return r#"{"filled":[]}"#.into();
        }
        let result = (|| -> Option<String> {
            let fill_fn = entry.api.value_bykey(Some(&CefString::from("fill")))?;
            if fill_fn.is_function() == 0 {
                return None;
            }
            let global = ctx.global()?;
            let json_obj = global.value_bykey(Some(&CefString::from("JSON")))?;
            let parse_fn = json_obj.value_bykey(Some(&CefString::from("parse")))?;
            let stringify_fn = json_obj.value_bykey(Some(&CefString::from("stringify")))?;
            let raw = v8_value_create_string(Some(&CefString::from(payload_json)))?;
            let parsed =
                parse_fn.execute_function_with_context(Some(&mut ctx), None, Some(&[Some(raw)]))?;
            let out = fill_fn.execute_function_with_context(
                Some(&mut ctx),
                None,
                Some(&[Some(parsed)]),
            )?;
            let str_val = stringify_fn.execute_function_with_context(
                Some(&mut ctx),
                None,
                Some(&[Some(out)]),
            )?;
            Some(CefString::from(&str_val.string_value()).to_string())
        })()
        .unwrap_or_else(|| r#"{"filled":[]}"#.into());
        ctx.exit();
        result
    })
}

fn call_frame_set_popup(frame_id: &str, open: bool) {
    STATE.with_borrow(|state| {
        let Some(entry) = state.frames.get(frame_id) else {
            return;
        };
        let mut ctx = entry.context.clone();
        if ctx.enter() == 0 {
            return;
        }
        if let Some(set_fn) = entry.api.value_bykey(Some(&CefString::from("setPopup"))) {
            if set_fn.is_function() != 0 {
                if let Some(arg) = v8_value_create_bool(i32::from(open)) {
                    let _ = set_fn.execute_function_with_context(
                        Some(&mut ctx),
                        None,
                        Some(&[Some(arg)]),
                    );
                }
            }
        }
        ctx.exit();
    });
}

fn call_frame_active_rect(frame_id: &str) -> String {
    STATE.with_borrow(|state| {
        let Some(entry) = state.frames.get(frame_id) else {
            return "null".into();
        };
        let mut ctx = entry.context.clone();
        if ctx.enter() == 0 {
            return "null".into();
        }
        let result = (|| -> Option<String> {
            let rect_fn = entry
                .api
                .value_bykey(Some(&CefString::from("activeRect")))?;
            if rect_fn.is_function() == 0 {
                return None;
            }
            let out = rect_fn.execute_function_with_context(Some(&mut ctx), None, Some(&[]))?;
            if out.is_null() != 0 || out.is_undefined() != 0 {
                return None;
            }
            let global = ctx.global()?;
            let json_obj = global.value_bykey(Some(&CefString::from("JSON")))?;
            let stringify_fn = json_obj.value_bykey(Some(&CefString::from("stringify")))?;
            let str_val = stringify_fn.execute_function_with_context(
                Some(&mut ctx),
                None,
                Some(&[Some(out)]),
            )?;
            Some(CefString::from(&str_val.string_value()).to_string())
        })()
        .unwrap_or_else(|| "null".into());
        ctx.exit();
        result
    })
}

wrap_app! {
    pub(super) struct PageProcessApp {}

    impl App {
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(PageProcessHandler::new())
        }
    }
}

wrap_render_process_handler! {
    struct PageProcessHandler {}

    impl RenderProcessHandler {
        fn on_browser_created(
            &self,
            browser: Option<&mut Browser>,
            extra_info: Option<&mut DictionaryValue>,
        ) {
            let (Some(browser), Some(info)) = (browser, extra_info) else { return };
            let key = CefString::from(TAB_KEY);
            if info.has_key(Some(&key)) != 0 {
                let private = info.bool(Some(&key)) != 0;
                STATE.with_borrow_mut(|state| state.tabs.insert(browser.identifier(), private));
            }
        }

        fn on_browser_destroyed(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                let id = browser.identifier();
                STATE.with_borrow_mut(|state| {
                    state.tabs.remove(&id);
                    state.frames.retain(|_, f| f.browser_id != id);
                });
            }
        }

        fn on_context_created(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let (Some(browser), Some(context)) = (browser, context) else { return };
            let browser_id = browser.identifier();
            let tab = STATE.with_borrow(|state| state.tabs.get(&browser_id).copied());
            let Some(private) = tab else { return };
            let script = script(private);
            let (mut value, mut exception) = (None, None);
            // A failure stays in `exception`: the page goes on without the API.
            context.eval(
                Some(&CefString::from(&*script)),
                Some(&CefString::from("tachyon://notifications")),
                1,
                Some(&mut value),
                Some(&mut exception),
            );
            if let Some(frame) = frame {
                install_autofill(browser_id, frame, context);
            }
        }

        fn on_context_released(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _context: Option<&mut V8Context>,
        ) {
            if let Some(frame) = frame {
                let id = CefString::from(&frame.identifier()).to_string();
                STATE.with_borrow_mut(|state| {
                    state.frames.remove(&id);
                });
            }
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            let Some(message) = message else { return 0 };
            let name = CefString::from(&message.name()).to_string();
            if name == ANSWERS_MESSAGE {
                let Some(args) = message.argument_list() else { return 1 };
                let answers = [0, 1].map(|i| CefString::from(&args.string(i)).to_string());
                STATE.with_borrow_mut(|state| {
                    state.answers = Some(answers);
                    state.scripts = Default::default();
                });
                return 1;
            }
            let Some(frame) = frame else { return 0 };
            let frame_id = CefString::from(&frame.identifier()).to_string();
            match name.as_str() {
                AUTOFILL_FILL_MSG => {
                    let Some(args) = message.argument_list() else { return 1 };
                    let payload = CefString::from(&args.string(0)).to_string();
                    let req_id = CefString::from(&args.string(1)).to_string();
                    let result = call_frame_fill(&frame_id, &payload);
                    if !req_id.is_empty() {
                        if let Some(mut reply) =
                            process_message_create(Some(&CefString::from(AUTOFILL_FILL_DONE_MSG)))
                        {
                            if let Some(out) = reply.argument_list() {
                                out.set_string(0, Some(&CefString::from(req_id.as_str())));
                                out.set_string(1, Some(&CefString::from(result.as_str())));
                            }
                            frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
                        }
                    }
                    1
                }
                AUTOFILL_POPUP_MSG => {
                    let Some(args) = message.argument_list() else { return 1 };
                    let open = CefString::from(&args.string(0)).to_string() == "1";
                    call_frame_set_popup(&frame_id, open);
                    1
                }
                AUTOFILL_RECT_REQ_MSG => {
                    let Some(args) = message.argument_list() else { return 1 };
                    let seq = CefString::from(&args.string(0)).to_string();
                    let rect = call_frame_active_rect(&frame_id);
                    if let Some(mut reply) =
                        process_message_create(Some(&CefString::from(AUTOFILL_RECT_RES_MSG)))
                    {
                        if let Some(out) = reply.argument_list() {
                            out.set_string(0, Some(&CefString::from(seq.as_str())));
                            out.set_string(1, Some(&CefString::from(rect.as_str())));
                        }
                        frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
                    }
                    1
                }
                _ => 0,
            }
        }
    }
}
