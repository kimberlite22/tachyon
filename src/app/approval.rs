//! Agents may use the browser for anything the user would. Before something sensitive, one asks them
//! first: a notice in the corner of the screen with its reason, Allow and a close button, the way
//! Tachyon Desk asks before sharing the PC. It never takes the focus, so the user answers when they look
//! up. Several requests share one window, stacked behind each other until they spread them out.
//! The window exists only while an agent waits. It grants nothing; it only asks.

use super::*;
use mcp::agent::Identity;
use serde_json::{json, Value};
#[cfg(windows)]
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{Timer, TimerMode};

/// Requests waiting at once, one per agent. The list scrolls past three.
const WAITING: usize = 8;
/// From the edges of the screen, and from Tachyon Desk's notice, logical pixels.
const MARGIN: f32 = 16.0;
const SPACING: f32 = 8.0;

/// What the user did with a request.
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

    /// What the agent hears. Without an Allow it skips only this step and keeps working.
    pub(super) fn reply(self, seconds: u64) -> Value {
        let message = match self {
            Answer::Allowed => "The user allowed this. Do only what your reason said.".into(),
            Answer::Declined => "The user declined. Do not do this or anything with the same effect, \
                and do not ask again. Continue with the rest of your task and mention it in your \
                final reply."
                .into(),
            Answer::Unanswered => format!(
                "The user did not answer within {seconds} seconds. Do not do this now. Continue with the rest \
                of your task or a way that does not need it, and ask the user in your final reply. If \
                it is urgent, reach the user another way, such as a push notification."
            ),
        };
        json!({"approved": self == Answer::Allowed, "answer": self.name(), "timed_out":self == Answer::Unanswered, "timeout_seconds":seconds, "message": message})
    }
}

type ApprovalCallback = Box<dyn FnOnce(&mut App, Answer)>;

struct Request {
    id: u64,
    session: String,
    agent: String,
    reason: SharedString,
    answer: Option<McpAnswer>,
    callback: Option<ApprovalCallback>,
    seconds: u64,
    /// Dropping it stops the countdown.
    _expiry: Timer,
}

/// Where the notice goes: the screen's work area and scale, in screen pixels.
#[derive(Clone, Copy, Default)]
struct Spot {
    area: Bounds,
    scale: f32,
}

/// The notice's outline in window pixels: the card in front and those peeking out above it, or
/// one card for the spread-out list.
pub(super) fn cards(size: (f32, f32), behind: usize, peek: f32, inset: f32) -> Vec<[f32; 4]> {
    let (width, height) = size;
    (0..=behind)
        .map(|level| {
            let x = level as f32 * inset;
            let y = (behind - level) as f32 * peek;
            [x, y, width - 2.0 * x, height - y]
        })
        .collect()
}

/// The bottom edge for notices `width` wide at the right of `area`: `margin` above its bottom,
/// and `gap` above Tachyon Desk's notice when that is in the way. Desk stops sharing the PC when
/// its Stop button is covered.
pub(super) fn bottom(area: Bounds, width: i32, margin: i32, gap: i32, desk: Option<Bounds>) -> i32 {
    let (left, right, bottom) = (
        area.right - margin - width,
        area.right - margin,
        area.bottom - margin,
    );
    match desk {
        Some(d) if d.left < right && d.right > left && d.top < bottom => bottom.min(d.top - gap),
        _ => bottom,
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

/// Puts `notice` in the corner of `spot`, clear of Tachyon Desk's notice, cut to its cards.
fn place(notice: &ApprovalNotice, spot: Spot) {
    let px = |v: f32| (v * spot.scale).round() as i32;
    let size = (notice.get_natural_width(), notice.get_natural_height());
    let desk = win::desk_notice();
    let edge = bottom(
        spot.area,
        px(size.0),
        px(MARGIN),
        px(SPACING),
        desk.map(|(_, b)| b),
    );
    let (x, y) = corner(spot.area, (px(size.0), px(size.1)), edge, px(MARGIN));
    notice
        .window()
        .set_position(slint::PhysicalPosition::new(x, y));
    let Some(hwnd) = win::window_of(notice.window()) else {
        return;
    };
    let behind = usize::try_from(notice.get_behind()).unwrap_or(0);
    let shapes: Vec<Bounds> = cards(size, behind, notice.get_peek(), notice.get_inset())
        .into_iter()
        .map(|[x, y, w, h]| Bounds {
            left: px(x),
            top: px(y),
            right: px(x + w),
            bottom: px(y + h),
        })
        .collect();
    win::shape_notice(hwnd, &shapes, px(notice.get_radius()));
    if let Some((desk, _)) = desk {
        win::keep_below(hwnd, desk);
    }
}

#[derive(Default)]
pub(super) struct Approvals {
    /// Oldest first.
    open: Vec<Request>,
    notice: Option<ApprovalNotice>,
    model: Rc<VecModel<ApprovalRequest>>,
    spot: Rc<Cell<Spot>>,
    next: u64,
}

impl App {
    /// Shows `who` asking the user with `reason`. `answer` hears what they did, or that they did not.
    pub(super) fn request_approval(
        &mut self,
        who: &Identity,
        reason: String,
        seconds: u64,
        answer: McpAnswer,
    ) -> Result<(), String> {
        self.enqueue_approval(who, reason, seconds, Some(answer), None)
    }

    /// Shows `who` asking the user with `reason`, then runs `callback` with their answer on the UI thread.
    pub(super) fn request_approval_then(
        &mut self,
        who: &Identity,
        reason: String,
        seconds: u64,
        callback: impl FnOnce(&mut App, Answer) + 'static,
    ) -> Result<(), String> {
        self.enqueue_approval(who, reason, seconds, None, Some(Box::new(callback)))
    }

    fn enqueue_approval(
        &mut self,
        who: &Identity,
        reason: String,
        seconds: u64,
        answer: Option<McpAnswer>,
        callback: Option<ApprovalCallback>,
    ) -> Result<(), String> {
        if self.approvals.open.iter().any(|r| r.session == who.session) {
            return Err("Wait for the user's answer to your earlier request".into());
        }
        if self.approvals.open.len() >= WAITING {
            return Err("The user has other requests to answer. Try again in a minute".into());
        }
        let notice = match &self.approvals.notice {
            Some(notice) => notice.clone_strong(),
            None => match self.make_approval_notice() {
                Ok(notice) => notice,
                Err(e) => return Err(self.could_not_ask(who, &reason, e)),
            },
        };
        let id = self.approvals.next;
        self.approvals.next += 1;
        let expiry = Timer::default();
        expiry.start(
            TimerMode::SingleShot,
            Duration::from_secs(seconds),
            move || {
                post(Event::Ui(
                    ANY_WINDOW,
                    UiEvent::Approval(id, Answer::Unanswered),
                ))
            },
        );
        self.approvals.open.push(Request {
            id,
            session: who.session.clone(),
            agent: who.name.clone(),
            reason: reason.into(),
            answer,
            callback,
            seconds,
            _expiry: expiry,
        });
        self.show_approvals();
        self.approvals.spot.set({
            let (area, scale) = win::notice_area(self.ui.window().scale_factor());
            Spot { area, scale }
        });
        place(&notice, self.approvals.spot.get());
        if let Err(e) = notice.show() {
            let reason = self
                .approvals
                .open
                .pop()
                .expect("the request just pushed")
                .reason;
            self.show_approvals();
            return Err(self.could_not_ask(who, &reason, format!("Cannot show it: {e}")));
        }
        win::watch_desk_notice(true);
        log!("{} asks the user before a browser task", who.name);
        Ok(())
    }

    /// The request window could not come up: the user hears that an agent asked, the agent that they
    /// did not see it.
    fn could_not_ask(&mut self, who: &Identity, reason: &str, error: String) -> String {
        self.report(Problem::new(
            notices::Topic::Approval,
            format!(
                "{} asked for your OK, but Tachyon could not show the request.",
                who.name
            ),
            format!("Request: {reason}\n{error}"),
        ));
        "Could not show the request to the user; they see a notice that you asked".into()
    }

    fn make_approval_notice(&mut self) -> Result<ApprovalNotice, String> {
        let notice = win::make_notice(ApprovalNotice::new)
            .map_err(|e| format!("Cannot create the request window: {e}"))?;
        theme_globals(&self.theme, &notice.global::<Theme>());
        notice.set_requests(ModelRc::from(self.approvals.model.clone()));
        notice.on_answer(|id, allowed| {
            let answer = if allowed {
                Answer::Allowed
            } else {
                Answer::Declined
            };
            post(Event::Ui(
                ANY_WINDOW,
                UiEvent::Approval(u64::try_from(id).unwrap_or(u64::MAX), answer),
            ));
        });
        // Nothing closes it but its answers.
        notice
            .window()
            .on_close_requested(|| slint::CloseRequestResponse::KeepWindowShown);
        let spot = self.approvals.spot.clone();
        notice.on_size_changed({
            let (notice, spot) = (notice.as_weak(), spot.clone());
            move || {
                if let Some(notice) = notice.upgrade() {
                    place(&notice, spot.get());
                }
            }
        });
        #[cfg(windows)]
        {
            let (weak, quiet) = (notice.as_weak(), Cell::new(false));
            notice.window().on_winit_window_event(move |window, _| {
                if !quiet.get() {
                    if let Some(hwnd) = win::window_of(window) {
                        win::quiet_notice(hwnd);
                        quiet.set(true);
                        // Now that it exists it can be cut to its cards.
                        if let Some(notice) = weak.upgrade() {
                            place(&notice, spot.get());
                        }
                    }
                }
                EventResult::Propagate
            });
        }
        self.approvals.notice = Some(notice.clone_strong());
        Ok(notice)
    }

    /// The waiting requests, oldest first as the notice shows them.
    fn show_approvals(&self) {
        let rows: Vec<_> = self
            .approvals
            .open
            .iter()
            .map(|r| ApprovalRequest {
                id: i32::try_from(r.id).unwrap_or(i32::MAX),
                reason: r.reason.clone(),
            })
            .collect();
        self.approvals.model.set_vec(rows);
    }

    /// Tachyon Desk's notice came or went: move clear of it.
    pub(super) fn place_approvals(&self) {
        if let Some(notice) = &self.approvals.notice {
            place(notice, self.approvals.spot.get());
        }
    }

    /// The user answered request `id`, or it expired: tell its agent, and close the notice once
    /// nobody waits.
    pub(super) fn approval_answered(&mut self, id: u64, answer: Answer) {
        let Some(i) = self.approvals.open.iter().position(|r| r.id == id) else {
            return;
        };
        let request = self.approvals.open.remove(i);
        log!("{} browser request {}", request.agent, answer.name());
        self.show_approvals();
        if self.approvals.open.is_empty() {
            win::watch_desk_notice(false);
            if let Some(notice) = self.approvals.notice.take() {
                let _ = notice.hide();
            }
        } else {
            self.place_approvals();
        }
        if let Some(callback) = request.callback {
            callback(self, answer);
        } else if let Some(tx) = request.answer {
            let _ = tx.send(Ok(answer.reply(request.seconds)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Bounds = Bounds {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    #[test]
    fn notices_sit_in_the_corner_and_stay_on_screen() {
        assert_eq!(corner(SCREEN, (750, 100), 1016, 24), (1146, 916));
        // A list taller than the screen stops at its top margin instead of leaving it.
        assert_eq!(corner(SCREEN, (750, 100), 50, 24), (1146, 24));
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
    fn notices_move_above_tachyon_desk_only_when_it_is_in_the_way() {
        assert_eq!(bottom(SCREEN, 500, 16, 8, None), 1024);
        let desk = Bounds {
            left: 1404,
            top: 950,
            right: 1904,
            bottom: 1024,
        };
        assert_eq!(bottom(SCREEN, 500, 16, 8, Some(desk)), 942);
        // Desk moved its notice to the left edge, out of the way.
        let aside = Bounds {
            left: 16,
            right: 516,
            ..desk
        };
        assert_eq!(bottom(SCREEN, 500, 16, 8, Some(aside)), 1024);
    }

    #[test]
    fn only_allow_approves_and_otherwise_the_agent_keeps_working() {
        let seconds = 67;
        assert_eq!(Answer::Allowed.reply(seconds)["approved"], true);
        for answer in [Answer::Declined, Answer::Unanswered] {
            let reply = answer.reply(seconds);
            assert_eq!(reply["approved"], false);
        }
        let silent = Answer::Unanswered.reply(seconds);
        assert_eq!(silent["timed_out"], true);
        assert_eq!(silent["timeout_seconds"], seconds);
        assert_eq!(silent["answer"], "no_answer");
    }
}
