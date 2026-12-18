//! Agents may use the browser for anything Tim would. Before something sensitive, one asks him
//! first: a notice in the corner of the screen with its reason, Allow and a close button, the way
//! Tachyon Desk asks before sharing the PC. It never takes the focus, so Tim answers when he looks
//! up, and it exists only while an agent waits. It grants nothing; it only asks.

use super::*;
use mcp::agent::Identity;
use serde_json::{json, Value};
#[cfg(windows)]
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{Timer, TimerMode};

/// How long a request waits for Tim before the agent hears that he did not answer.
pub(super) const WAIT: Duration = Duration::from_secs(mcp::agent::APPROVAL_SECONDS);
/// Notices on screen at once. More would cover too much of the screen.
const SHOWN: usize = 3;
/// From the edges of the screen, and between notices, logical pixels.
const MARGIN: f32 = 16.0;
const SPACING: f32 = 8.0;

/// What Tim did with a notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allowed,
    Declined,
    Unanswered,
}

impl Answer {
    fn name(self) -> &'static str {
        match self {
            Answer::Allowed => "allowed",
            Answer::Declined => "declined",
            Answer::Unanswered => "no_answer",
        }
    }

    pub(super) fn reply(self) -> Value {
        let message = match self {
            Answer::Allowed => "Tim allowed this. Do only what your reason said.".into(),
            Answer::Declined => "Tim declined. Do not do this, and do not ask again for it.".into(),
            Answer::Unanswered => format!(
                "Tim did not answer within {} seconds. Do not do it now. Ask in chat if it is still needed.",
                WAIT.as_secs()
            ),
        };
        json!({"approved": self == Answer::Allowed, "answer": self.name(), "message": message})
    }
}

struct Request {
    id: u64,
    session: String,
    agent: String,
    window: ApprovalNotice,
    answer: McpAnswer,
    /// Dropping it stops the countdown.
    _expiry: Timer,
}

/// The notices on screen and where they go, shared with their windows so each can be placed
/// again the moment its text has a size, before it is seen.
#[derive(Default)]
struct Stack {
    /// Oldest first, from the corner up.
    notices: Vec<slint::Weak<ApprovalNotice>>,
    area: Bounds,
    scale: f32,
}

impl Stack {
    fn place(&self) {
        let px = |v: f32| (v * self.scale).round() as i32;
        let mut bottom = self.area.bottom - px(MARGIN);
        for notice in self.notices.iter().filter_map(slint::Weak::upgrade) {
            let (x, y) = corner(
                self.area,
                (
                    px(notice.get_natural_width()),
                    px(notice.get_natural_height()),
                ),
                bottom,
                px(MARGIN),
            );
            notice
                .window()
                .set_position(slint::PhysicalPosition::new(x, y));
            bottom = y - px(SPACING);
        }
    }
}

/// Where a notice of `size` goes with its bottom edge at `bottom`: `margin` in from the right
/// of `area`, and never above its top.
pub(super) fn corner(
    area: Bounds,
    (width, height): (i32, i32),
    bottom: i32,
    margin: i32,
) -> (i32, i32) {
    (
        area.right - margin - width,
        (bottom - height).max(area.top + margin),
    )
}

#[derive(Default)]
pub(super) struct Approvals {
    open: Vec<Request>,
    stack: Rc<RefCell<Stack>>,
    next: u64,
}

impl App {
    /// Shows `who` asking Tim with `reason`. `answer` hears what he did, or that he did not.
    pub(super) fn request_approval(
        &mut self,
        who: &Identity,
        reason: String,
        answer: McpAnswer,
    ) -> Result<(), String> {
        if self.approvals.open.iter().any(|r| r.session == who.session) {
            return Err("Wait for Tim's answer to your earlier request".into());
        }
        if self.approvals.open.len() >= SHOWN {
            return Err("Tim has other requests to answer. Try again in a minute".into());
        }
        let border = menu::rgb(self.ui.global::<Theme>().get_popup_border());
        let window = win::make_notice(border, ApprovalNotice::new).map_err(|e| {
            log!("cannot create an approval notice: {e}");
            "Could not show the request to Tim".to_string()
        })?;
        theme_globals(&self.theme, &window.global::<Theme>());
        window.set_reason(reason.into());
        window.set_outline(!win::draws_menu_frame());
        let id = self.approvals.next;
        self.approvals.next += 1;
        let answered = move |answer| post(Event::Ui(ANY_WINDOW, UiEvent::Approval(id, answer)));
        window.on_answer(move |allowed| {
            answered(if allowed {
                Answer::Allowed
            } else {
                Answer::Declined
            })
        });
        window.window().on_close_requested(move || {
            answered(Answer::Declined);
            slint::CloseRequestResponse::KeepWindowShown
        });
        let stack = self.approvals.stack.clone();
        window.on_size_changed({
            let stack = stack.clone();
            move || stack.borrow().place()
        });
        #[cfg(windows)]
        {
            let quiet = Cell::new(false);
            window.window().on_winit_window_event(move |window, _| {
                if !quiet.get() {
                    if let Some(hwnd) = win::window_of(window) {
                        win::quiet_notice(hwnd);
                        quiet.set(true);
                    }
                }
                EventResult::Propagate
            });
        }
        {
            let mut stack = stack.borrow_mut();
            (stack.area, stack.scale) = win::notice_area(self.ui.window().scale_factor());
            stack.notices.push(window.as_weak());
        }
        // Placing reads every notice's size, which may call back into the stack.
        stack.borrow().place();
        if let Err(e) = window.show() {
            stack.borrow_mut().notices.pop();
            log!("cannot show an approval notice: {e}");
            return Err("Could not show the request to Tim".into());
        }
        let expiry = Timer::default();
        expiry.start(TimerMode::SingleShot, WAIT, move || {
            answered(Answer::Unanswered)
        });
        log!("{} asks Tim before a browser task", who.name);
        self.approvals.open.push(Request {
            id,
            session: who.session.clone(),
            agent: who.name.clone(),
            window,
            answer,
            _expiry: expiry,
        });
        Ok(())
    }

    /// Tim answered notice `id`, or it expired: tell its agent and close it.
    pub(super) fn approval_answered(&mut self, id: u64, answer: Answer) {
        let approvals = &mut self.approvals;
        let Some(i) = approvals.open.iter().position(|r| r.id == id) else {
            return;
        };
        let request = approvals.open.remove(i);
        let _ = request.window.hide();
        log!("{} browser request {}", request.agent, answer.name());
        let _ = request.answer.send(Ok(answer.reply()));
        approvals.stack.borrow_mut().notices =
            approvals.open.iter().map(|r| r.window.as_weak()).collect();
        approvals.stack.borrow().place();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_stack_up_from_the_corner_and_stay_on_screen() {
        let area = Bounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(corner(area, (750, 100), 1016, 24), (1146, 916));
        // A stack taller than the screen stops at its top margin instead of leaving it.
        assert_eq!(corner(area, (750, 100), 50, 24), (1146, 24));
        // A second monitor left of the primary one has negative coordinates.
        let left = Bounds {
            left: -1280,
            top: 0,
            right: 0,
            bottom: 1000,
        };
        assert_eq!(corner(left, (500, 70), 984, 16), (-516, 914));
    }

    #[test]
    fn only_allow_approves_and_the_agent_hears_how_long_tim_had() {
        assert_eq!(Answer::Allowed.reply()["approved"], true);
        for answer in [Answer::Declined, Answer::Unanswered] {
            assert_eq!(answer.reply()["approved"], false);
        }
        let silent = Answer::Unanswered.reply();
        assert_eq!(silent["answer"], "no_answer");
        assert!(silent["message"]
            .as_str()
            .unwrap()
            .contains(&format!("{} seconds", WAIT.as_secs())));
    }
}
