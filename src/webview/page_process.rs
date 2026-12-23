//! What Tachyon runs inside Chromium's page processes, which start as this same program: the
//! notification API for tab pages ([`crate::notifications::page_script`]).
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

use crate::notifications;

/// The page process switches with the answers for ordinary and for private tabs.
pub(super) const ANSWERS_SWITCH: &str = "tachyon-notify";
pub(super) const PRIVATE_ANSWERS_SWITCH: &str = "tachyon-notify-private";
/// The message with both kinds' new answers, ordinary first.
pub(super) const ANSWERS_MESSAGE: &str = "tachyon-notify-answers";
/// In a tab's extra information: whether the tab is private.
pub(super) const TAB_KEY: &str = "tachyon-tab-private";

#[derive(Default)]
struct State {
    /// Tabs in this process, by browser id: whether each is private.
    tabs: HashMap<i32, bool>,
    /// The page script for ordinary and private tabs, built when first needed.
    scripts: [Option<Rc<str>>; 2],
    /// Answers from a message, which replace the command line's.
    answers: Option<[String; 2]>,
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
                STATE.with_borrow_mut(|state| state.tabs.remove(&browser.identifier()));
            }
        }

        fn on_context_created(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let (Some(browser), Some(context)) = (browser, context) else { return };
            let tab = STATE.with_borrow(|state| state.tabs.get(&browser.identifier()).copied());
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
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            let Some(message) = message else { return 0 };
            if CefString::from(&message.name()).to_string() != ANSWERS_MESSAGE {
                return 0;
            }
            let Some(args) = message.argument_list() else { return 1 };
            let answers = [0, 1].map(|i| CefString::from(&args.string(i)).to_string());
            STATE.with_borrow_mut(|state| {
                state.answers = Some(answers);
                state.scripts = Default::default();
            });
            1
        }
    }
}
