//! Memory policy: decides which background tabs get frozen or discarded.
//!
//! Pure logic so it can be unit tested; the app feeds it a snapshot of the tabs and executes
//! the returned actions.
//!
//! ```text
//!   Live ──(background ≥ suspend_after)──▶ Suspended ──(background ≥ unload_after)──▶ Discarded
//!     ▲                                                                                  │
//!     └───────────────────────── user switches back: WebView is recreated ◀──────────────┘
//! ```
//! The unload timer is a setting ("Unload inactive tabs", on by default); without it a tab stays
//! frozen until one of the limits below needs its memory.
//!
//! On top of the timers, at most `max_live` tabs keep a WebView (the least recently used go
//! first), and while the browser uses more than the budget the largest background tab is
//! discarded. The [`GRACE_TABS`] most recently used background tabs are only frozen until they
//! have been in the background for `grace`, so switching back and forth between a few tabs never
//! reloads them — while a run of newly visited sites doesn't keep every one of them resident.
//!
//! How much memory the rest of the machine has left plays no part: Windows pages memory out on
//! its own, and a game or another app filling the RAM used to make every tab the user left
//! reload, music included.

pub type TabId = u64;

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeCause {
    Agent,
    UserInput,
    Navigation,
    Media,
    /// E.g. becoming the active tab when a neighbouring tab closes.
    Activation,
}

#[derive(Clone, Copy, serde::Serialize)]
pub struct Resume {
    pub unix_ms: u64,
    pub cause: ResumeCause,
}

/// How many background tabs the grace period protects. Three tabs in rotation stay loaded; on a
/// VM, ten sites visited in a row kept 800 MB resident for the whole grace period when it
/// protected every tab.
const GRACE_TABS: usize = 2;

/// A tab that went quiet this recently still counts as playing: the gap between two videos, an
/// ad break or a stall while buffering would otherwise be enough to freeze or unload it.
const SOUND_GRACE_MS: u64 = 60 * 1000;

/// Native tools can wake their pages. Allow delayed actions and redirects
/// to finish between commands without keeping scripts running indefinitely.
const AGENT_IDLE_MS: u64 = 5_000;

/// Localhost dev servers (such as Vite HMR) reload the page when their WebSocket
/// freezes on tab suspension. Keep an agent's local dev tab awake during active
/// testing, while still freezing it if left abandoned.
const LOCAL_DEV_IDLE_MS: u64 = 10 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    None,
    /// Keep a live execution context, including for direct CDP clients.
    Running,
    /// Keep the document but let Chromium pause its tasks.
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Residency {
    /// WebView exists and runs (or is being created).
    Live,
    /// WebView exists but is frozen by Chromium.
    Suspended,
    /// No WebView; only URL and title are kept.
    Discarded,
}

#[derive(Clone, Debug)]
pub struct TabSnapshot {
    pub id: TabId,
    pub residency: Residency,
    pub active: bool,
    pub pinned: bool,
    /// The page holds text the user typed and has not sent.
    pub unsaved: bool,
    /// Playing sound that is not muted. Not even frozen: freezing stops the sound.
    pub audible: bool,
    /// When the page last stopped playing sound that was not muted; `None` if it has not since
    /// it loaded.
    pub sound_stopped_ms: Option<u64>,
    pub agent: AgentState,
    /// Untouched agent tab on localhost/loopback; uses a longer idle grace before freezing.
    pub local_dev: bool,
    /// The site may show notifications and `notify_in_background` is on: it keeps running so they
    /// arrive. Like playing sound, this keeps it from being frozen or unloaded.
    pub notifies: bool,
    /// Last active time, including the end of work on an agent page.
    pub last_active_ms: u64,
    /// When an active tab's window became minimized or completely occluded, if currently hidden.
    /// Hidden active tabs can be frozen after `suspend_after_ms` but are never discarded.
    pub window_hidden_since_ms: Option<u64>,
    /// Memory of the renderer processes running this tab; 0 when unknown.
    pub bytes: u64,
}

impl TabSnapshot {
    /// Playing sound now, or a moment ago (see [`SOUND_GRACE_MS`]).
    fn playing(&self, now_ms: u64) -> bool {
        self.audible
            || self
                .sound_stopped_ms
                .is_some_and(|ms| now_ms.saturating_sub(ms) < SOUND_GRACE_MS)
    }

    /// Discarding would lose something the user can't get back by reloading — a half-written
    /// comment, the music, or a live agent session — so these tabs are not auto-discarded.
    fn keep_loaded(&self, now_ms: u64) -> bool {
        self.pinned
            || self.unsaved
            || self.agent != AgentState::None
            || self.playing(now_ms)
            || self.notifies
    }

    /// Freezing would stop the sound, or the notifications the site was allowed to show.
    fn keep_running(&self, now_ms: u64) -> bool {
        self.playing(now_ms) || self.notifies
    }

    fn discardable(&self, now_ms: u64) -> bool {
        !self.active && self.residency != Residency::Discarded && !self.keep_loaded(now_ms)
    }
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub max_live: usize,
    pub suspend_after_ms: u64,
    /// Idle time after which a background tab is discarded; `None` when the user turned it off.
    pub unload_after_ms: Option<u64>,
    pub budget_bytes: u64,
    /// Cap and budget spare the [`GRACE_TABS`] most recently used background tabs for this long.
    pub grace_ms: u64,
}

impl Policy {
    pub fn from_config(cfg: &crate::config::Config) -> Self {
        Self {
            max_live: cfg.max_live_tabs.max(1),
            suspend_after_ms: cfg.suspend_after_secs.saturating_mul(1000),
            unload_after_ms: cfg
                .unload_idle_tabs
                .then_some(cfg.unload_after_mins.saturating_mul(60 * 1000)),
            budget_bytes: cfg.memory_budget_mb.saturating_mul(1024 * 1024),
            grace_ms: cfg.discard_grace_mins.saturating_mul(60 * 1000),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryState {
    /// Everything the browser uses (this process and all CEF processes).
    pub browser_bytes: u64,
}

/// Measuring the whole process tree cannot affect the budget decision while
/// every candidate fits in the grace period. Start one sample early so CEF
/// can rank pages as soon as the first one leaves grace.
pub fn needs_budget(tabs: &[TabSnapshot], now_ms: u64, policy: &Policy, interval_ms: u64) -> bool {
    tabs.iter()
        .filter(|t| t.discardable(now_ms))
        .enumerate()
        .any(|(i, t)| {
            i >= GRACE_TABS
                || now_ms.saturating_sub(t.last_active_ms)
                    >= policy.grace_ms.saturating_sub(interval_ms)
        })
}

/// Only rank individual pages when the browser is approaching its budget
/// and has a choice of pages to discard. Allow time for the first sample.
pub fn needs_task_sizes(
    tabs: &[TabSnapshot],
    now_ms: u64,
    memory: MemoryState,
    policy: &Policy,
) -> bool {
    memory.browser_bytes >= policy.budget_bytes - policy.budget_bytes / 4
        && tabs
            .iter()
            .filter(|t| t.discardable(now_ms))
            .nth(1)
            .is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Suspend(TabId),
    Discard(TabId),
}

pub fn plan(
    tabs: &[TabSnapshot],
    now_ms: u64,
    memory: Option<MemoryState>,
    policy: &Policy,
) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut discarded: Vec<TabId> = Vec::new();

    // Background tabs that hold a WebView, least recently used first.
    let mut background: Vec<&TabSnapshot> = tabs
        .iter()
        .filter(|t| !t.active && t.residency != Residency::Discarded)
        .collect();
    background.sort_by_key(|t| t.last_active_ms);

    let idle = |t: &TabSnapshot| now_ms.saturating_sub(t.last_active_ms);
    let in_grace: Vec<TabId> = background
        .iter()
        .rev()
        .filter(|t| !t.keep_loaded(now_ms))
        .take(GRACE_TABS)
        .filter(|t| idle(t) < policy.grace_ms)
        .map(|t| t.id)
        .collect();

    fn discard(t: &TabSnapshot, actions: &mut Vec<Action>, discarded: &mut Vec<TabId>) {
        actions.retain(|a| *a != Action::Suspend(t.id));
        actions.push(Action::Discard(t.id));
        discarded.push(t.id);
    }

    // 1. Timers.
    for t in &background {
        if !t.keep_loaded(now_ms) && policy.unload_after_ms.is_some_and(|ms| idle(t) >= ms) {
            discard(t, &mut actions, &mut discarded);
        } else if t.residency == Residency::Live
            && !t.keep_running(now_ms)
            && match t.agent {
                AgentState::None => idle(t) >= policy.suspend_after_ms,
                AgentState::Idle => {
                    idle(t)
                        >= if t.local_dev {
                            LOCAL_DEV_IDLE_MS
                        } else {
                            AGENT_IDLE_MS
                        }
                }
                AgentState::Running => false,
            }
        {
            actions.push(Action::Suspend(t.id));
        }
    }
    // Freeze active tabs in minimized or completely covered windows too, without ever discarding them.
    for t in tabs {
        let Some(hidden_since) = t.window_hidden_since_ms else {
            continue;
        };
        let hidden_for = now_ms.saturating_sub(hidden_since);
        if t.active
            && t.residency == Residency::Live
            && !t.keep_running(now_ms)
            && match t.agent {
                AgentState::None => hidden_for >= policy.suspend_after_ms,
                AgentState::Idle => {
                    hidden_for
                        >= if t.local_dev {
                            LOCAL_DEV_IDLE_MS
                        } else {
                            AGENT_IDLE_MS
                        }
                }
                AgentState::Running => false,
            }
        {
            actions.push(Action::Suspend(t.id));
        }
    }

    // 2. Cap on tabs holding a WebView. Tabs still inside the grace period are frozen instead.
    let resident = tabs
        .iter()
        .filter(|t| t.residency != Residency::Discarded)
        .count()
        - discarded.len();
    let mut excess = resident.saturating_sub(policy.max_live);
    for t in &background {
        if excess == 0 {
            break;
        }
        if t.keep_loaded(now_ms) || discarded.contains(&t.id) {
            continue;
        }
        if !in_grace.contains(&t.id) {
            discard(t, &mut actions, &mut discarded);
        } else if t.residency == Residency::Live && !actions.contains(&Action::Suspend(t.id)) {
            actions.push(Action::Suspend(t.id));
        }
        excess -= 1;
    }

    // 3. Budget: one tab per round, so the next measurement can reflect it. The largest goes
    // first: one heavy app frees more than several small pages, which would all have to reload.
    // Equal or unknown sizes fall back to least recently used.
    if memory.is_some_and(|mem| mem.browser_bytes > policy.budget_bytes) {
        let pick = background
            .iter()
            .filter(|t| {
                !t.keep_loaded(now_ms) && !discarded.contains(&t.id) && !in_grace.contains(&t.id)
            })
            .min_by_key(|t| std::cmp::Reverse(t.bytes))
            .copied();
        if let Some(t) = pick {
            discard(t, &mut actions, &mut discarded);
        }
    }

    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use Residency::*;

    const SEC: u64 = 1000;
    const MIN: u64 = 60 * SEC;
    const MB: u64 = 1 << 20;

    fn policy() -> Policy {
        Policy {
            max_live: 2,
            suspend_after_ms: 30 * SEC,
            unload_after_ms: Some(15 * MIN),
            budget_bytes: 500 * MB,
            grace_ms: 5 * MIN,
        }
    }

    fn tab(id: TabId, residency: Residency, active: bool, last_active_ms: u64) -> TabSnapshot {
        TabSnapshot {
            id,
            residency,
            active,
            pinned: false,
            unsaved: false,
            audible: false,
            sound_stopped_ms: None,
            agent: AgentState::None,
            local_dev: false,
            notifies: false,
            last_active_ms,
            window_hidden_since_ms: None,
            bytes: 0,
        }
    }

    fn browser(bytes: u64) -> Option<MemoryState> {
        Some(MemoryState {
            browser_bytes: bytes,
        })
    }

    #[test]
    fn active_tab_is_never_touched() {
        let tabs = [tab(1, Live, true, 0)];
        assert!(plan(&tabs, 100 * MIN, browser(u64::MAX), &policy()).is_empty());
    }

    #[test]
    fn localhost_agent_tab_stays_awake_during_dev_testing_then_freezes_when_abandoned() {
        let mut dev = tab(1, Live, false, 0);
        dev.agent = AgentState::Idle;
        dev.local_dev = true;
        // Normal idle agent tabs freeze at 5 s; a localhost dev tab stays awake through 5 min.
        assert!(plan(&[dev.clone()], 30 * SEC, None, &policy()).is_empty());
        assert!(plan(&[dev.clone()], 5 * MIN, None, &policy()).is_empty());
        // Left abandoned for 10 min it still freezes to save idle CPU.
        assert_eq!(
            plan(&[dev], 10 * MIN, None, &policy()),
            vec![Action::Suspend(1)]
        );
    }

    #[test]
    fn hidden_window_active_tab_freezes_but_never_discards() {
        let mut t = tab(1, Live, true, 0);
        t.window_hidden_since_ms = Some(10 * SEC);
        assert!(plan(&[t.clone()], 39 * SEC, browser(u64::MAX), &policy()).is_empty());
        assert_eq!(
            plan(&[t.clone()], 40 * SEC, browser(u64::MAX), &policy()),
            vec![Action::Suspend(1)]
        );
        // Once frozen, stays resident even past unload_after_ms and over the memory budget.
        t.residency = Suspended;
        assert!(plan(&[t.clone()], 100 * MIN, browser(u64::MAX), &policy()).is_empty());
        // Playing audio keeps even a hidden active tab live.
        t.residency = Live;
        t.audible = true;
        assert!(plan(&[t], 100 * MIN, browser(u64::MAX), &policy()).is_empty());
    }

    #[test]
    fn budget_sampling_starts_before_grace_expires_or_overflows() {
        let mut tabs = [
            tab(1, Live, true, 0),
            tab(2, Live, true, 0),
            tab(3, Discarded, false, 0),
            tab(4, Suspended, false, MIN),
            tab(5, Live, false, 2 * MIN),
            tab(6, Live, false, 3 * MIN),
        ];
        let policy = policy();
        let due = |tabs: &[TabSnapshot], now| needs_budget(tabs, now, &policy, 2 * SEC);
        assert!(!due(&tabs[..3], 10 * MIN));
        assert!(!due(&tabs[..5], 6 * MIN - 2 * SEC - 1));
        assert!(due(&tabs[..5], 6 * MIN - 2 * SEC));
        assert!(due(&tabs, 4 * MIN));
        tabs[5].audible = true;
        assert!(!due(&tabs, 4 * MIN));
        tabs[4].unsaved = true;
        tabs[3].pinned = true;
        assert!(!due(&tabs, 10 * MIN));
    }

    #[test]
    fn task_sampling_needs_two_discardable_background_pages() {
        let mut tabs = [
            tab(1, Live, true, 0),
            tab(2, Live, true, 0),
            tab(3, Suspended, false, 0),
            tab(4, Discarded, false, 0),
            TabSnapshot {
                unsaved: true,
                ..tab(5, Live, false, 0)
            },
            TabSnapshot {
                sound_stopped_ms: Some(0),
                ..tab(6, Live, false, 0)
            },
        ];
        let track = |tabs: &[TabSnapshot], now_ms, mb| {
            needs_task_sizes(
                tabs,
                now_ms,
                MemoryState {
                    browser_bytes: mb * MB,
                },
                &policy(),
            )
        };
        assert!(!track(&tabs, 1000, 550_u64));
        assert!(!track(&tabs, SOUND_GRACE_MS, 374));
        assert!(track(&tabs, SOUND_GRACE_MS, 375));
        tabs[5].agent = AgentState::Running;
        assert!(!track(&tabs, SOUND_GRACE_MS, 550));
    }

    #[test]
    fn background_tab_is_suspended_then_discarded() {
        let now = 100 * MIN;
        let tabs = [tab(1, Live, true, now), tab(2, Live, false, now - 10 * SEC)];
        assert!(plan(&tabs, now, None, &policy()).is_empty());

        let tabs = [tab(1, Live, true, now), tab(2, Live, false, now - 31 * SEC)];
        assert_eq!(plan(&tabs, now, None, &policy()), vec![Action::Suspend(2)]);

        let tabs = [
            tab(1, Live, true, now),
            tab(2, Suspended, false, now - 16 * MIN),
        ];
        assert_eq!(plan(&tabs, now, None, &policy()), vec![Action::Discard(2)]);
    }

    #[test]
    fn unloading_turned_off_keeps_idle_tabs_frozen() {
        let now = 100 * MIN;
        let off = Policy {
            unload_after_ms: None,
            max_live: 5,
            ..policy()
        };
        let tabs = [
            tab(1, Live, true, now),
            tab(2, Suspended, false, now - 60 * MIN),
            tab(3, Live, false, now - 60 * MIN),
        ];
        assert_eq!(plan(&tabs, now, None, &off), vec![Action::Suspend(3)]);

        // The limits still apply: over the budget the tab is unloaded anyway.
        assert_eq!(
            plan(&tabs, now, browser(900 * MB), &off),
            vec![Action::Suspend(3), Action::Discard(2)]
        );
    }

    #[test]
    fn default_settings_freeze_after_five_seconds_and_unload_after_two_minutes() {
        let now = 100 * MIN;
        let policy = Policy::from_config(&crate::config::Config::default());
        let tabs = [
            tab(1, Live, true, now),
            tab(2, Suspended, false, now - MIN),
            tab(3, Suspended, false, now - 2 * MIN),
            tab(4, Live, false, now - 5 * SEC),
        ];
        assert_eq!(
            plan(&tabs, now, None, &policy),
            vec![Action::Discard(3), Action::Suspend(4)]
        );
    }

    #[test]
    fn suspended_tab_is_not_suspended_again() {
        let now = 100 * MIN;
        let tabs = [tab(1, Live, true, now), tab(2, Suspended, false, now - MIN)];
        assert!(plan(&tabs, now, None, &policy()).is_empty());
    }

    #[test]
    fn over_budget_does_not_discard_a_recently_used_tab() {
        // The reported bug: one big page over the budget made every switch reload the other tab.
        let now = 100 * MIN;
        let tabs = [tab(1, Live, true, now), tab(2, Live, false, now - 3 * SEC)];
        assert!(plan(&tabs, now, browser(900 * MB), &policy()).is_empty());

        let tabs = [
            tab(1, Live, true, now),
            tab(2, Suspended, false, now - 6 * MIN),
        ];
        assert_eq!(
            plan(&tabs, now, browser(900 * MB), &policy()),
            vec![Action::Discard(2)]
        );
    }

    #[test]
    fn a_tab_quiet_for_under_a_minute_still_counts_as_playing() {
        // The reported bug: YouTube between two videos, or reloading, was unloaded as soon as
        // it went quiet. Its music is still what the user is listening to.
        let now = 100 * MIN;
        let quiet_for = |ms| TabSnapshot {
            sound_stopped_ms: Some(now - ms),
            bytes: 900 * MB,
            ..tab(2, Live, false, now - 60 * MIN)
        };
        let squeeze = Policy {
            max_live: 1,
            ..policy()
        };
        let tabs = [tab(1, Live, true, now), quiet_for(10 * SEC)];
        assert!(plan(&tabs, now, browser(u64::MAX), &squeeze).is_empty());

        let tabs = [tab(1, Live, true, now), quiet_for(61 * SEC)];
        assert_eq!(
            plan(&tabs, now, browser(u64::MAX), &squeeze),
            vec![Action::Discard(2)]
        );
    }

    #[test]
    fn live_cap_freezes_inside_grace_and_discards_after() {
        let now = 100 * MIN;
        let tabs = [
            tab(1, Live, true, now),
            tab(2, Live, false, now - 3 * SEC),
            tab(3, Live, false, now - 5 * SEC),
            tab(4, Discarded, false, now - 1),
        ];
        assert_eq!(plan(&tabs, now, None, &policy()), vec![Action::Suspend(3)]);

        let tabs = [
            tab(1, Live, true, now),
            tab(2, Live, false, now - 3 * SEC),
            tab(3, Suspended, false, now - 6 * MIN),
        ];
        assert_eq!(plan(&tabs, now, None, &policy()), vec![Action::Discard(3)]);
    }

    #[test]
    fn a_run_of_new_sites_keeps_only_the_latest_two_loaded() {
        // Ten sites visited in a row: tabs 1..9 in the background, 9 the most recent. Grace used
        // to keep all ten resident for five minutes (800 MB measured on a VM).
        let now = 100 * MIN;
        let mut tabs: Vec<_> = (1..=9)
            .map(|i| tab(i, Live, false, now - (10 - i) * SEC))
            .collect();
        tabs.push(tab(10, Live, true, now));
        let mut expected: Vec<_> = (1..=7).map(Action::Discard).collect();
        expected.push(Action::Suspend(8));
        assert_eq!(plan(&tabs, now, browser(900 * MB), &policy()), expected);
    }

    #[test]
    fn over_budget_spares_only_the_latest_two_inside_grace() {
        let now = 100 * MIN;
        let tabs = [
            tab(1, Live, true, now),
            tab(2, Live, false, now - 3 * SEC),
            tab(3, Live, false, now - 4 * SEC),
            tab(4, Live, false, now - 5 * SEC),
        ];
        let policy = Policy {
            max_live: 5,
            ..policy()
        };
        assert_eq!(
            plan(&tabs, now, browser(900 * MB), &policy),
            vec![Action::Discard(4)]
        );
    }

    #[test]
    fn memory_pressure_discards_the_largest_tab_first() {
        // Least recently used would reload the small tab 2 and still be over budget next round.
        let now = 100 * MIN;
        let sized = |id, idle, mb| TabSnapshot {
            bytes: mb * MB,
            ..tab(id, Suspended, false, now - idle)
        };
        let tabs = [
            tab(1, Live, true, now),
            sized(2, 10 * MIN, 40),
            sized(3, 8 * MIN, 120),
            sized(4, 7 * MIN, 60),
        ];
        let policy = Policy {
            max_live: 5,
            ..policy()
        };
        assert_eq!(
            plan(&tabs, now, browser(900 * MB), &policy),
            vec![Action::Discard(3)]
        );
    }

    #[test]
    fn pinned_tabs_are_frozen_but_never_discarded() {
        let now = 100 * MIN;
        let mut pinned = tab(2, Live, false, now - 60 * MIN);
        pinned.pinned = true;
        let tabs = [
            tab(1, Live, true, now),
            pinned,
            tab(3, Live, false, now - 10 * MIN),
        ];
        assert_eq!(
            plan(&tabs, now, browser(u64::MAX), &policy()),
            vec![Action::Suspend(2), Action::Discard(3)]
        );
    }

    #[test]
    fn unsent_input_and_playing_sound_keep_a_tab_loaded() {
        // A reload would lose the half-written comment and stop the music. Freezing keeps the
        // comment but would stop the music too, so a playing tab is left running.
        let now = 100 * MIN;
        let typing = TabSnapshot {
            unsaved: true,
            ..tab(2, Live, false, now - 60 * MIN)
        };
        let playing = TabSnapshot {
            audible: true,
            bytes: 900 * MB,
            ..tab(3, Live, false, now - 60 * MIN)
        };
        let tabs = [
            tab(1, Live, true, now),
            typing,
            playing,
            tab(4, Live, false, now - 10 * MIN),
        ];
        assert_eq!(
            plan(&tabs, now, browser(u64::MAX), &policy()),
            vec![Action::Suspend(2), Action::Discard(4)]
        );
        assert_eq!(
            plan(
                &tabs,
                now,
                browser(u64::MAX),
                &Policy {
                    max_live: 1,
                    ..policy()
                }
            ),
            vec![Action::Suspend(2), Action::Discard(4)]
        );
    }

    #[test]
    fn sites_allowed_to_notify_keep_running_in_the_background() {
        // A frozen Gmail could not tell Tim about new mail, and an unloaded one not at all. The
        // window may be minimized too.
        let now = 100 * MIN;
        let mail = TabSnapshot {
            notifies: true,
            bytes: 900 * MB,
            ..tab(2, Live, false, now - 60 * MIN)
        };
        let calendar = TabSnapshot {
            notifies: true,
            window_hidden_since_ms: Some(now - 60 * MIN),
            ..tab(5, Live, true, now - 60 * MIN)
        };
        let tabs = [
            tab(1, Live, true, now),
            mail,
            tab(3, Live, false, now - 60 * MIN),
            tab(4, Suspended, false, now - 60 * MIN),
            calendar,
        ];
        let tight = Policy {
            max_live: 1,
            ..policy()
        };
        for policy in [policy(), tight] {
            let actions = plan(&tabs, now, browser(u64::MAX), &policy);
            assert!(
                !actions.contains(&Action::Suspend(2))
                    && !actions.contains(&Action::Discard(2))
                    && !actions.contains(&Action::Suspend(5)),
                "{actions:?}"
            );
            assert!(actions.contains(&Action::Discard(3)), "{actions:?}");
        }
    }

    #[test]
    fn running_agent_tabs_stay_live_in_background() {
        let now = 100 * MIN;
        let agent = TabSnapshot {
            agent: AgentState::Running,
            bytes: 900 * MB,
            ..tab(2, Live, false, now - 60 * MIN)
        };
        let tabs = [
            tab(1, Live, true, now),
            agent,
            tab(3, Live, false, now - 10 * MIN),
        ];
        assert_eq!(
            plan(&tabs, now, browser(u64::MAX), &policy()),
            vec![Action::Discard(3)]
        );
    }

    #[test]
    fn idle_agent_pages_pause_without_ever_losing_the_document() {
        let mut tabs = [tab(1, Live, true, 0), tab(2, Live, false, 0)];
        for t in &mut tabs {
            t.agent = AgentState::Idle;
        }
        let policy = Policy {
            max_live: 1,
            ..policy()
        };
        let plan_at = |tabs: &[TabSnapshot], now| plan(tabs, now, browser(u64::MAX), &policy);
        assert!(plan_at(&tabs, AGENT_IDLE_MS - 1).is_empty());
        assert_eq!(plan_at(&tabs, AGENT_IDLE_MS), [Action::Suspend(2)]);
        assert_eq!(plan_at(&tabs, 100 * MIN), [Action::Suspend(2)]);
        assert!(!needs_budget(&tabs, 100 * MIN, &policy, 2 * SEC));
        tabs[1].residency = Suspended;
        assert!(plan_at(&tabs, 100 * MIN).is_empty());
    }

    #[test]
    fn no_duplicate_discards() {
        let now = 100 * MIN;
        let tabs = [
            tab(1, Live, true, now),
            tab(2, Suspended, false, now - 20 * MIN),
            tab(3, Live, false, now - 10 * MIN),
        ];
        let actions = plan(
            &tabs,
            now,
            browser(u64::MAX),
            &Policy {
                max_live: 1,
                ..policy()
            },
        );
        assert_eq!(actions, vec![Action::Discard(2), Action::Discard(3)]);
    }
    #[test]
    fn defaults_cap_normal_tabs_and_preserve_protected_ones() {
        let policy = Policy::from_config(&crate::config::Config::default());
        let mut tabs = (1..=7)
            .map(|id| tab(id, Live, id == 7, id * SEC))
            .collect::<Vec<_>>();
        tabs[0].agent = AgentState::Running;
        tabs[1].audible = true;
        tabs[2].unsaved = true;
        let actions = plan(&tabs, 8 * SEC - 1, None, &policy);
        assert_eq!(
            actions,
            vec![Action::Discard(4), Action::Suspend(5), Action::Suspend(6)]
        );
        // The draft can freeze at five seconds but must keep its renderer.
        assert_eq!(
            plan(&tabs, 8 * SEC, None, &policy),
            vec![
                Action::Suspend(3),
                Action::Discard(4),
                Action::Suspend(5),
                Action::Suspend(6)
            ]
        );
        assert_eq!(policy.suspend_after_ms, 5 * SEC);
        assert_eq!(policy.unload_after_ms, Some(2 * MIN));
    }
}
