//! Stripped, low-RAM cross-platform CEF (Alloy style) engine wrapper.
//!
//! Every CEF callback posts an [`EngineEvent`] (or app `Event`) to the app's queue; all state
//! changes happen later in `App::handle`, so handlers never re-enter app state.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use cef::rc::Rc as _;
use cef::*;

use crate::adblock::{Blocklist, Rule, TabBlocks};
use crate::app::{post, Event};
use crate::autofill;
use crate::crx;
use crate::devtools;
use crate::logging::{debug, log};
use crate::shortcuts::{self, Modifiers, Shortcut};
use crate::tabs::{Resume, ResumeCause, TabId};
use crate::win::{self, Bounds, NativeWindow, PageVisibility};
use std::rc::Weak;

mod audio;
mod auth;
mod cdp_json;
mod cert_error;
#[cfg(test)]
pub(crate) use cert_error::info_from_cef;
pub use cert_error::CertErrorInfo;
mod page_process;
mod pdf;
pub mod permissions;
mod profiles;
pub use profiles::Profile;

const EVENTFLAG_SHIFT_DOWN: u32 = 1 << 1;
const EVENTFLAG_CONTROL_DOWN: u32 = 1 << 2;
const EVENTFLAG_ALT_DOWN: u32 = 1 << 3;
const EVENTFLAG_COMMAND_DOWN: u32 = 1 << 7;
const EVENTFLAG_IS_REPEAT: u32 = 1 << 13;

static NEXT_CDP_ID: AtomicI32 = AtomicI32::new(1);
static NEXT_DOWNLOAD: AtomicU64 = AtomicU64::new(1);

// CEF checks requests on its IO thread, while the UI reads the count.
static BLOCKED_REQUESTS: AtomicU64 = AtomicU64::new(0);
type ReadyCallback = Box<dyn FnOnce(Result<CefEnvironment, String>)>;
type RetiredWindow = (NativeWindow, Box<dyn FnOnce()>);

thread_local! {
    #[cfg(any(windows, target_os = "macos"))]
    static CLOSING_VIEWS: RefCell<Vec<Browser>> = const { RefCell::new(Vec::new()) };
    // Include pending creations. The native parent must outlive the CEF child
    // until OnBeforeClose, even if its tab already left the strip.
    static BROWSERS: RefCell<Vec<Rc<RefCell<CdpState>>>> = const { RefCell::new(Vec::new()) };
    static RETIRED_WINDOWS: RefCell<Vec<RetiredWindow>> = const { RefCell::new(Vec::new()) };
    static SANDBOX: Cell<*mut u8> = const { Cell::new(std::ptr::null_mut()) };
    static ASK_WHERE_TO_SAVE: Cell<bool> = const { Cell::new(true) };
    // CEF can be writing a temporary file while the destination is still absent.
    static DIRECT_TARGETS: RefCell<HashMap<u64, PathBuf>> = RefCell::default();
    // Chromium's non-Windows Save As dialog uses a process-wide singleton (CHECK(!g_instance)).
    // Queue show_dialog callbacks across all tabs so two Save As dialogs never overlap.
    #[cfg(not(windows))]
    static SAVE_DIALOGS: RefCell<SaveDialogQueue<(BeforeDownloadCallback, String)>> =
        RefCell::default();
    // On Windows, the native Save As dialog runs on a worker thread while CEF's callback stays
    // on the UI thread.
    #[cfg(windows)]
    static SAVE_CALLBACKS: RefCell<HashMap<u64, BeforeDownloadCallback>> = RefCell::default();
    static BROWSER_FULLSCREEN: Cell<bool> = const { Cell::new(false) };
    static ENGINE_INITIALIZED: Cell<bool> = const { Cell::new(false) };
    static PUMP_RUNNING: Cell<bool> = const { Cell::new(false) };
    static PUMP_INTERVAL: Cell<Duration> = const { Cell::new(BUSY_PUMP_DELAY) };
    static PUMP_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static PUMP_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static ENV_READY_CB: RefCell<Option<ReadyCallback>> =
        const { RefCell::new(None) };
    static EARLY_ARGS: RefCell<Option<cef::args::Args>> = const { RefCell::new(None) };
    /// The user's notification answers for ordinary and private tabs, as page processes take them.
    static NOTIFY_ANSWERS: RefCell<[String; 2]> = RefCell::default();
    #[cfg(target_os = "macos")]
    static CEF_LIBRARY: RefCell<Option<cef::library_loader::LibraryLoader>> =
        const { RefCell::new(None) };
}

pub fn set_browser_fullscreen(on: bool) {
    BROWSER_FULLSCREEN.with(|flag| flag.set(on));
}

pub fn blocked_requests() -> u64 {
    BLOCKED_REQUESTS.load(Ordering::Relaxed)
}

/// The user's notification answers ([`crate::notifications::Decisions::answers`]) for ordinary and
/// private tabs, which page processes started from now on take. Running ones take them with
/// [`WebView::send_notify_answers`].
pub fn set_notify_answers(ordinary: String, private: String) {
    NOTIFY_ANSWERS.with_borrow_mut(|answers| *answers = [ordinary, private]);
}

/// Where pages send what they ask for and show; see `notifications`.
const NOTIFY_BINDING: &str = "__tachyonNotify";

/// Token proving CEF has been initialized.
#[derive(Clone)]
pub struct CefEnvironment {
    pub cdp_port: u16,
    tasks: Option<TaskManager>,
}

impl CefEnvironment {
    // Every GetTaskManager creates a sampling observer. Keep one long enough
    // for a refresh, and release it when there is no discard choice to make.
    // Returns true only on the first tick of a new sampling session.
    pub fn track_tasks(&mut self, enabled: bool) -> bool {
        if enabled && self.tasks.is_none() {
            self.tasks = task_manager_get();
            return self.tasks.is_some();
        } else if !enabled {
            self.tasks = None;
        }
        false
    }
}

/// Which of a tab's frames a fill goes to.
#[derive(Clone, Copy)]
pub enum FillFrames<'a> {
    /// Every frame: card fields sit in payment providers' iframes.
    All,
    /// The requesting frame, provided it still has the origin that opened the dropdown.
    One {
        id: &'a str,
        origin: &'a url::Origin,
    },
    /// Frames of the page's own site or the one the password is saved for, never another's.
    Site(&'a str),
}

impl FillFrames<'_> {
    fn accepts(self, id: &str, url: impl FnOnce() -> String, top: &str) -> bool {
        match self {
            Self::All => true,
            Self::One {
                id: requested,
                origin,
            } => requested == id && url::Url::parse(&url()).is_ok_and(|u| &u.origin() == origin),
            Self::Site(saved) => {
                let url = url();
                autofill::site_match_score(&url, saved) > 0
                    || autofill::site_match_score(&url, top) > 0
            }
        }
    }

    fn fallback_to_main(self, sent: usize) -> bool {
        sent == 0 && matches!(self, Self::All)
    }
}

pub enum EngineEvent {
    StatusMessage(String),
    ScaleChanged,
    AuthChanged,
    PermissionChanged,
    TitleChanged(String),
    SourceChanged(String),
    /// A new document starts loading in the main frame; `reload` when it is the same one again.
    NavigationStarting {
        reload: bool,
    },
    /// The user started a non-redirect, non-form main-frame navigation inside the page.
    UserNavigation,
    /// Main-frame HTTP response status code reported when a document finishes loading.
    HttpStatus(i32),
    /// Replaces the failed load's completion only when a retry is eligible.
    SocketNotConnected {
        ticket: u64,
        error: String,
    },
    /// Why the page did not load; None when it did, or when the navigation was superseded.
    NavigationCompleted(Option<String>),
    /// A renderer or helper process for this tab terminated abnormally.
    ProcessFailed(String),
    HistoryChanged {
        can_back: bool,
        can_forward: bool,
    },
    NewWindow(NewWindowRequest),
    HumanInput,
    AgentInput,
    CanvasStore(String),
    CanvasSaved(u64, String, bool),
    /// A Canvas about to close handed over its last change, or this went wrong.
    CanvasFlushed(String),
    CloseRequested,
    RendererGone,
    /// The tab's renderer stopped responding (true) or recovered (false).
    PageUnresponsive(bool),
    Shortcut(Shortcut),
    SuspendFinished(bool),
    Resumed(Resume),
    /// PNG bytes of the page's favicon; empty when the page has none.
    Favicon(Vec<u8>),
    /// The page entered or left HTML5 full screen.
    FullScreen(bool),
    /// Whether this page has pending user input.
    UnsavedInput(bool),
    /// The page started or stopped playing sound.
    Audible(bool),
    /// Find in page counted `count` matches so far; `active` is the one selected (1-based, 0 or
    /// less when none is yet).
    FindResult {
        count: i32,
        active: i32,
    },
    /// The page script's message about notifications (see `notifications::parse_call`).
    Notify(String),
    /// The page autofill script reported focus, blur, keyboard navigation, or a captured form.
    AutofillEvent {
        frame_id: String,
        payload: String,
    },
    /// One frame finished a requested autofill fill operation.
    AutofillFillDone {
        req_id: u64,
        payload: String,
    },
    /// Main frame reported `document.activeElement.getBoundingClientRect()` for iframe positioning.
    AutofillFrameRect {
        seq: u64,
        payload: String,
    },
    /// The ad blocker stopped the tab from opening `url`; the tab stays on its page.
    Blocked {
        url: String,
        host: String,
        rule: Rule,
    },
    /// A frame tried to open a URL that CEF cannot load; the request was cancelled.
    ExternalProtocol {
        url: String,
        /// The `http`/`https` origin that started it. None when the engine names no such origin,
        /// as for a sandboxed frame, a `data:` page or a typed address.
        origin: Option<String>,
    },
    /// A main-frame HTTPS certificate failed validation and needs user attention.
    CertError(CertErrorInfo),
}

// Only this isolated world has the binding. Page scripts cannot call or replace it.
// Pointerdown includes touch and pen. A second touchstart listener would double report.
const INPUT_WORLD: &str = "tachyon-input";
const INPUT_SCRIPT: &str = r#"(() => {
  if (window.__tachyonReportingInput) return;
  window.__tachyonReportingInput = true;
  // The committed renderer can receive its binding after document creation.
  const send = payload => window.__tachyonInteraction?.(payload);
  for (const kind of ['pointerdown','keydown','wheel']) {
    addEventListener(kind, event => {
      if (!event.isTrusted) return;
      // Never send key text, character codes or locations.
      let name = kind === 'pointerdown' ? event.pointerType : kind;
      if (name === 'mouse' && event.button > 0) {
        name = event.button === 2 ? 'right' : event.button === 1 ? 'middle' : 'extra';
      } else if (kind === 'keydown' && event.repeat) {
        name = 'repeat';
      } else if (kind === 'wheel') {
        if (event.deltaY) name = event.deltaY > 0 ? 'down' : 'up';
        else if (event.deltaX) name = event.deltaX > 0 ? 'forward' : 'backward';
      }
      // Some Windows renderers use a different epoch for timeOrigin. Also
      // project this event onto the current wall clock from its monotonic age.
      const age = performance.now() - event.timeStamp;
      send(name + ':' + (performance.timeOrigin + event.timeStamp) + ':' +
        (Date.now() - age) + ':' + age);
    }, {capture:true, passive:true});
  }
  if (window !== window.top) return;
  let ratio = devicePixelRatio;
  addEventListener('resize', () => {
    if (devicePixelRatio !== ratio) {
      ratio = devicePixelRatio;
      send('scale');
    }
  });
})();"#;

/// Send changes to residency guards before a tab switch can trigger eviction.
const RESIDENCY_SCRIPT: &str = r#"(() => {
  if (window !== window.top) return;
  if (window.__tachyonWatching) { window.__tachyonWatching(); return; }
  window.__tachyonWatching = report;
  const playing = new Set();
  let audible = false;
  function mediaChanged(event) {
    const media = event.target;
    if (!(media instanceof HTMLMediaElement)) return;
    if (media.paused || media.ended || media.muted || !media.volume) playing.delete(media);
    else playing.add(media);
    if (audible !== (playing.size > 0)) {
      audible = !audible;
      window.__tachyonAudible?.(audible ? '1' : '0');
    }
  }
  for (const event of ['playing','pause','ended','volumechange','emptied'])
    document.addEventListener(event, mediaChanged, true);
  // Editors often replace the entire input subtree. Never keep a detached
  // editor (and its document data) alive just to check the next keystroke.
  const typed = new Set();
  const watched = new WeakMap();
  const skip = /^(search|password|hidden|checkbox|radio|file|range|color|button|submit|reset|image)$/;
  addEventListener('input', (e) => {
    const el = e.composedPath()[0];
    if (!e.isTrusted || !(el instanceof HTMLElement) || /^(combobox|searchbox)$/.test(el.getAttribute('role') || '')) return;
    if (el.isContentEditable || el instanceof HTMLTextAreaElement || (el instanceof HTMLInputElement && !skip.test(el.type))) {
      if (!watched.has(el)) watched.set(el, new WeakRef(el));
      typed.add(watched.get(el));
    }
  }, true);
  let dirty = false;
  function hasText(el) {
    return /\S/.test('value' in el ? el.value : el.textContent);
  }
  function report(e) {
    // Fast path on keystrokes: if already marked dirty and the edited field still
    // holds text, avoid scanning every tracked editor in the document.
    if (dirty && e && e.type === 'input') {
      const el = e.composedPath()[0];
      if (el instanceof HTMLElement && watched.has(el) && hasText(el)) return;
    }
    let unsaved = false;
    for (const ref of typed) {
      const el = ref.deref();
      if (!el?.isConnected) typed.delete(ref);
      // Reading innerText forces synchronous style and layout in rich editors.
      else if (!unsaved && hasText(el)) unsaved = true;
    }
    if (unsaved !== dirty && typeof window.__tachyonUnsaved === "function") {
      dirty = unsaved;
      window.__tachyonUnsaved?.(dirty ? '1' : '0');
    }
  }
  addEventListener('input', report, true);
  addEventListener('submit', () => { typed.clear(); report(); }, true);
  document.addEventListener('visibilitychange', () => report());
})();"#;

/// `window.open()` / target=_blank / a middle, Ctrl or Shift click on a link in a page.
pub struct NewWindowRequest {
    pub uri: String,
    /// Ctrl/middle click: open in a background tab without loading it yet.
    pub background: bool,
    /// Shift+click: open in a new window, as Chrome does.
    pub new_window: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum DownloadState {
    InProgress,
    Completed,
    Canceled,
    Interrupted,
}

/// Runs CEF's early startup hook at the very beginning of `main()`.
///
/// For renderer/GPU/utility child processes, this executes the subprocess and returns
/// `Some(exit_code)` so the caller exits immediately without touching Slint or app state.
pub fn early_init(args: cef::args::Args, sandbox: *mut u8) -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().expect("Cannot locate the Tachyon app bundle");
        let loader = cef::library_loader::LibraryLoader::new(&exe, false);
        if !loader.load() {
            return Some(1);
        }
        CEF_LIBRARY.with(|c| *c.borrow_mut() = Some(loader));
    }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = page_process::PageProcessApp::new();
    let ret = execute_process(Some(args.as_main_args()), Some(&mut app), sandbox);
    if ret >= 0 {
        return Some(ret);
    }

    SANDBOX.set(sandbox);
    EARLY_ARGS.with(|cell| *cell.borrow_mut() = Some(args));
    None
}

// Some native/IPC work doesn't schedule a wake. Keep a responsive 8 ms pump
// while agent CDP/frame work is in flight and the 30 Hz safety timer while
// otherwise busy. On Windows, back off up to 2 s when views are quiet and stop
// the fallback timer completely when no web views are open.
// GLib and Cocoa still need frequent servicing on the other platforms.
const AGENT_PUMP_DELAY: Duration = Duration::from_millis(8);
const BUSY_PUMP_DELAY: Duration = Duration::from_millis(1000 / 30);
const MAX_PUMP_DELAY: Duration = if cfg!(windows) {
    Duration::from_millis(2_000)
} else {
    BUSY_PUMP_DELAY
};
const MAX_PUMP_BATCH: usize = 16;
const MAX_PUMP_BUDGET: Duration = Duration::from_millis(4);
static POSTED_PUMP: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
/// Number of in-flight agent CDP or frame evaluations waiting for a renderer reply.
/// While > 0, the external message pump stays at `AGENT_PUMP_DELAY` instead of backing off.
static AGENT_CDP_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct AgentPumpLease;

impl AgentPumpLease {
    fn acquire() -> Self {
        AGENT_CDP_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for AgentPumpLease {
    fn drop(&mut self) {
        AGENT_CDP_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

fn agent_pump_active() -> bool {
    AGENT_CDP_IN_FLIGHT.load(Ordering::Relaxed) > 0
}

fn pump_step_interval(current: Duration, busy: bool, agent_active: bool) -> (Duration, Duration) {
    if agent_active {
        return (AGENT_PUMP_DELAY, BUSY_PUMP_DELAY);
    }
    let interval = if busy { BUSY_PUMP_DELAY } else { current };
    (interval, (interval * 4).min(MAX_PUMP_DELAY))
}
/// True while the fallback timer is active (views exist or CEF is still initializing), so
/// background threads can drop distant timer wakes without touching the UI event loop.
static PUMP_KEEP_ALIVE: AtomicBool = AtomicBool::new(false);
/// Monotonic ms (1-based; 0 = unarmed) of the currently armed UI-thread `PUMP_TIMER`.
/// Lets background Chromium threads drop delayed wakes that fall at or after an already-armed
/// future timer without locking `POSTED_PUMP` or waking winit.
static PUMP_ARMED_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static PUMP_EPOCH: OnceLock<Instant> = OnceLock::new();

fn pump_clock_ms(at: Instant) -> u64 {
    let epoch = *PUMP_EPOCH.get_or_init(Instant::now);
    (at.saturating_duration_since(epoch).as_millis() as u64).saturating_add(1)
}

fn skip_distant_wake(delay: Duration, now_ms: u64, armed_ms: u64, keep_alive: bool) -> bool {
    if delay.is_zero() {
        return false;
    }
    if keep_alive && delay >= MAX_PUMP_DELAY {
        return true;
    }
    let target_ms = now_ms.saturating_add(delay.as_millis() as u64);
    armed_ms > now_ms && armed_ms <= target_ms
}

fn queue_wake(pending: &mut Option<(Instant, bool)>, deadline: Instant, immediate: bool) -> bool {
    let first = pending.is_none();
    *pending = Some(match *pending {
        Some((prev, prev_imm)) => (prev.min(deadline), prev_imm || immediate),
        None => (deadline, immediate),
    });
    first
}

fn next_pump_deadline(
    requested: Option<Instant>,
    now: Instant,
    keep_alive: bool,
    fallback_interval: Duration,
) -> Option<Instant> {
    if cfg!(windows) && !keep_alive {
        return requested;
    }
    let fallback = now + fallback_interval;
    Some(requested.map_or(fallback, |deadline| deadline.min(fallback)))
}

fn sync_pump_keep_alive() -> bool {
    let active = ENV_READY_CB.with_borrow(Option::is_some)
        || BROWSERS.with_borrow(|views| !views.is_empty())
        || RETIRED_WINDOWS.with_borrow(|windows| !windows.is_empty())
        || {
            #[cfg(any(windows, target_os = "macos"))]
            {
                CLOSING_VIEWS.with_borrow(|views| !views.is_empty())
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                false
            }
        };
    PUMP_KEEP_ALIVE.store(active, Ordering::Relaxed);
    active
}

fn schedule_pump(delay_ms: i64) {
    let immediate = delay_ms <= 0;
    let delay = Duration::from_millis(delay_ms.max(0) as u64);
    let now = Instant::now();
    if !immediate
        && skip_distant_wake(
            delay,
            pump_clock_ms(now),
            PUMP_ARMED_UNTIL_MS.load(Ordering::Acquire),
            PUMP_KEEP_ALIVE.load(Ordering::Relaxed),
        )
    {
        return; // An already-armed UI timer (or safety timer) will fire at or before this wake.
    }
    let deadline = now + delay;
    // This thread-local flag is only set on the UI thread. Avoid a trip
    // through winit for requests made while draining Chromium itself.
    if ENGINE_INITIALIZED.get() {
        if immediate {
            arm_pump(deadline);
        } else {
            arm_timer(deadline);
        }
        return;
    }
    if queue_wake(&mut POSTED_PUMP.lock().unwrap(), deadline, immediate) {
        let _ = slint::invoke_from_event_loop(|| {
            let next = POSTED_PUMP.lock().unwrap().take();
            if let Some((deadline, immediate)) = next {
                if immediate {
                    PUMP_INTERVAL.set(BUSY_PUMP_DELAY);
                }
                if deadline <= Instant::now() && !PUMP_RUNNING.get() {
                    pump_once();
                } else {
                    arm_timer(deadline);
                }
            }
        });
    }
}

fn arm_pump(deadline: Instant) {
    PUMP_INTERVAL.set(if agent_pump_active() {
        AGENT_PUMP_DELAY
    } else {
        BUSY_PUMP_DELAY
    });
    arm_timer(deadline);
}

fn arm_timer(deadline: Instant) {
    if !ENGINE_INITIALIZED.get() || PUMP_DEADLINE.get().is_some_and(|next| next <= deadline) {
        return;
    }
    PUMP_DEADLINE.set(Some(deadline));
    // CEF can request its next pump from inside DoMessageLoopWork, even
    // while a nested native message loop is running. Arm only on return.
    if PUMP_RUNNING.get() {
        return;
    }
    PUMP_TIMER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let timer = slot.get_or_insert_with(slint::Timer::default);
        timer.start(
            slint::TimerMode::SingleShot,
            deadline.saturating_duration_since(Instant::now()),
            pump_once,
        );
    });
    PUMP_ARMED_UNTIL_MS.store(pump_clock_ms(deadline), Ordering::Release);
}

fn pump_once() {
    PUMP_DEADLINE.set(None);
    PUMP_ARMED_UNTIL_MS.store(0, Ordering::Release);
    if !ENGINE_INITIALIZED.get() || PUMP_RUNNING.get() {
        return;
    }
    PUMP_TIMER.with(|slot| {
        if let Some(timer) = slot.borrow().as_ref() {
            timer.stop();
        }
    });
    PUMP_RUNNING.set(true);
    let started = Instant::now();
    let mut drained = 0usize;
    loop {
        PUMP_DEADLINE.set(None);
        drain_cef();
        drained += 1;
        let again = PUMP_DEADLINE.get().is_some_and(|d| d <= Instant::now());
        if !again
            || !ENGINE_INITIALIZED.get()
            || drained >= MAX_PUMP_BATCH
            || started.elapsed() >= MAX_PUMP_BUDGET
        {
            break;
        }
    }
    PUMP_RUNNING.set(false);
    if !ENGINE_INITIALIZED.get() {
        return;
    }
    let requested = PUMP_DEADLINE.take();
    let now = Instant::now();
    let busy = drained > 1 || requested.is_some_and(|d| d <= now);
    let (interval, next_interval) =
        pump_step_interval(PUMP_INTERVAL.get(), busy, agent_pump_active());
    PUMP_INTERVAL.set(next_interval);
    if let Some(next) = next_pump_deadline(requested, now, sync_pump_keep_alive(), interval) {
        arm_timer(next);
    }
}

fn drain_cef() {
    #[cfg(target_os = "linux")]
    {
        // Winit handles its own X connection, not Chromium's GLib sources.
        // Drain ready X11 and compositor events without blocking Slint.
        extern "C" {
            fn g_main_context_iteration(context: *mut libc::c_void, may_block: i32) -> i32;
        }
        for _ in 0..16 {
            if unsafe { g_main_context_iteration(std::ptr::null_mut(), 0) } == 0 {
                break;
            }
        }
    }
    do_message_loop_work();
    // Returning true from DoClose cancels the top-level close. CEF expects us
    // to tear down the child once the callback stack has unwound.
    #[cfg(any(windows, target_os = "macos"))]
    for browser in CLOSING_VIEWS.take() {
        if browser.is_valid() != 0 {
            if let Some(host) = browser.host() {
                win::destroy_browser_child(host.window_handle());
            }
        }
    }
    // Drop Slint windows outside CEF callbacks. Closing one can synchronously
    // focus another window, so do not hold a RefCell borrow while doing it.
    RETIRED_WINDOWS.with(|windows| {
        if windows.borrow().is_empty() {
            return;
        }
        let ready: Vec<_> = windows
            .borrow_mut()
            .extract_if(.., |(parent, _)| !has_children(*parent))
            .collect();
        for (_, done) in ready {
            done();
        }
    });
}

fn has_children(parent: NativeWindow) -> bool {
    BROWSERS.with_borrow(|views| views.iter().any(|view| view.borrow().parent == parent))
}

pub fn after_children_close(parent: NativeWindow, done: impl FnOnce() + 'static) {
    if has_children(parent) {
        RETIRED_WINDOWS.with_borrow_mut(|windows| windows.push((parent, Box::new(done))));
        arm_pump(Instant::now());
    } else {
        done();
    }
}

/// Parses Tachyon's space-separated Chromium command-line switches into CEF's `CommandLine`.
fn apply_switches(command_line: &mut CommandLine, args: &str) {
    for token in args.split_whitespace() {
        let trimmed = token.trim_start_matches('-');
        if trimmed.is_empty() {
            continue;
        }
        if let Some((name, val)) = trimmed.split_once('=') {
            command_line.append_switch_with_value(
                Some(&CefString::from(name)),
                Some(&CefString::from(val)),
            );
        } else {
            command_line.append_switch(Some(&CefString::from(trimmed)));
        }
    }
}

wrap_app! {
    struct TachyonApp {
        switches: String,
        crl_path: String,
        extensions_arg: String,
        cdp_port: u16,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };
            apply_switches(cmd, &self.switches);
            #[cfg(target_os = "linux")]
            cmd.append_switch_with_value(Some(&CefString::from("ozone-platform")), Some(&CefString::from("x11")));
            cmd.append_switch_with_value(
                Some(&CefString::from("remote-allow-origins")),
                Some(&CefString::from(format!("http://127.0.0.1:{}",self.cdp_port).as_str())),
            );
            // Suppress Chromium's crash/restore UI and Chrome sign-in/keychain prompts.
            cmd.append_switch(Some(&CefString::from("noerrdialogs")));
            cmd.append_switch(Some(&CefString::from("hide-crash-restore-bubble")));
            cmd.append_switch(Some(&CefString::from("disable-session-crashed-bubble")));
            if !self.extensions_arg.is_empty() {
                cmd.append_switch_with_value(
                    Some(&CefString::from("load-extension")),
                    Some(&CefString::from(self.extensions_arg.as_str())),
                );
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(TachyonBrowserProcessHandler::new(self.cdp_port, self.crl_path.clone()))
        }
    }
}

wrap_browser_process_handler! {
    struct TachyonBrowserProcessHandler { cdp_port: u16, crl_path: String, }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            // --disable-component-update skips Chromium's CRLSet registration too.
            load_crlsets_file(Some(&CefString::from(self.crl_path.as_str())));
            if let Some(ctx) = request_context_get_global_context() {
                profiles::disable_chromium_autofill(&ctx);
            }
            let cb = ENV_READY_CB.with(|cell| cell.borrow_mut().take());
            if let Some(done) = cb {
                done(Ok(CefEnvironment { cdp_port: self.cdp_port, tasks: None }));
            }
        }

        fn on_before_child_process_launch(&self, command_line: Option<&mut CommandLine>) {
            let Some(cmd) = command_line else { return };
            let kind = CefString::from(&cmd.switch_value(Some(&CefString::from("type")))).to_string();
            if kind == "renderer" {
                hand_notify_answers(cmd);
            }
            #[cfg(target_os = "macos")]
            {
                let role = match kind.as_str() {
                    "renderer" => " (Renderer)",
                    "gpu-process" => " (GPU)",
                    _ => "",
                };
                let Ok(bundle) = mac_bundle() else { return };
                let helper = mac_helper(&bundle, role);
                if helper.is_file() {
                    cmd.set_program(Some(&CefString::from(helper.to_string_lossy().as_ref())));
                    debug!("Launching Tachyon helper for {kind}");
                } else {
                    log!("Missing Tachyon helper for {kind}");
                }
            }
        }

        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            schedule_pump(delay_ms);
        }
    }
}

/// Puts the user's notification answers on a new page process's command line, unless they are too
/// long for it ([`crate::notifications::LAUNCH_ANSWERS_LIMIT`]; Tachyon tells the user then).
fn hand_notify_answers(cmd: &mut CommandLine) {
    NOTIFY_ANSWERS.with_borrow(|[ordinary, private]| {
        if ordinary.len() + private.len() > crate::notifications::LAUNCH_ANSWERS_LIMIT {
            return;
        }
        for (switch, answers) in [
            (page_process::ANSWERS_SWITCH, ordinary),
            (page_process::PRIVATE_ANSWERS_SWITCH, private),
        ] {
            if !answers.is_empty() {
                cmd.append_switch_with_value(
                    Some(&CefString::from(switch)),
                    Some(&CefString::from(answers.as_str())),
                );
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn mac_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.ancestors()
        .nth(3)
        .map(Path::to_owned)
        .ok_or_else(|| "Cannot locate Tachyon.app".into())
}

#[cfg(target_os = "macos")]
fn mac_helper(bundle: &Path, role: &str) -> PathBuf {
    let name = format!("Tachyon Helper{role}");
    bundle
        .join("Contents/Frameworks")
        .join(format!("{name}.app"))
        .join("Contents/MacOS")
        .join(name)
}

/// Initializes the shared CEF engine (Alloy style, external message pump, stripped switches).
pub fn create_environment(
    user_data: &Path,
    browser_args: String,
    cdp_port: u16,
    dark: bool,
    extensions: &[PathBuf],
    done: impl FnOnce(Result<CefEnvironment, String>) + 'static,
) -> Result<(), String> {
    if ENGINE_INITIALIZED.with(Cell::get) {
        return Err("CEF has already started".into());
    }
    std::fs::create_dir_all(user_data).map_err(|e| format!("Cannot create CEF profile: {e}"))?;
    let user_data = profiles::profile_root(user_data)?;
    #[cfg(target_os = "macos")]
    let bundle = mac_bundle()?;
    // In CefSettings zero disables CDP. Resolve an ephemeral loopback port for
    // automatic mode so the docked frontend can be restricted to its own origin.
    let cdp_port = std::net::TcpListener::bind(("127.0.0.1", cdp_port))
        .or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))
        .and_then(|socket| socket.local_addr())
        .map_err(|e| format!("Cannot select a local debugging port: {e}"))?
        .port();

    let extensions_arg = extensions
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(",");

    // Older Windows updaters only install files they already know about. Keep the
    // release snapshot in the binary and materialize it for CEF's file-only API.
    let crl_path = user_data.join("tachyon-crl-set");
    let crl = include_bytes!("../assets/crl-set");
    if std::fs::read(&crl_path).as_deref().ok() != Some(crl.as_slice()) {
        crate::paths::write_atomic(&crl_path, crl)
            .map_err(|e| format!("Cannot install certificate revocations: {e}"))?;
    }
    let mut app = TachyonApp::new(
        browser_args,
        crl_path.to_string_lossy().into_owned(),
        extensions_arg,
        cdp_port,
    );
    let cache_str = user_data.to_string_lossy().into_owned();
    let bg = if dark { 0xFF111317 } else { 0xFFF3F6FB };

    let settings = Settings {
        #[cfg(target_os = "macos")]
        main_bundle_path: CefString::from(bundle.to_string_lossy().as_ref()),
        #[cfg(target_os = "macos")]
        framework_dir_path: CefString::from(
            bundle
                .join("Contents/Frameworks/Chromium Embedded Framework.framework")
                .to_string_lossy()
                .as_ref(),
        ),
        #[cfg(target_os = "macos")]
        browser_subprocess_path: CefString::from(
            mac_helper(&bundle, "").to_string_lossy().as_ref(),
        ),
        no_sandbox: 0,
        external_message_pump: 1,
        root_cache_path: CefString::from(cache_str.as_str()),
        cache_path: CefString::from(user_data.join("Default").to_string_lossy().as_ref()),
        persist_session_cookies: 1,
        remote_debugging_port: i32::from(cdp_port),
        locale: CefString::from("en-US"),
        log_file: CefString::from(user_data.join("cef.log").to_string_lossy().as_ref()),
        log_severity: LogSeverity::ERROR,
        background_color: bg,
        ..Default::default()
    };

    ENV_READY_CB.with(|cell| *cell.borrow_mut() = Some(Box::new(done)));

    let args = EARLY_ARGS
        .with(|cell| cell.borrow_mut().take())
        .ok_or("Missing CEF startup arguments")?;

    let ok = initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        SANDBOX.get(),
    );
    if ok == 0 {
        ENV_READY_CB.with(|cell| cell.borrow_mut().take());
        return Err(
            "CEF initialization failed (check that CEF runtime files sit next to tachyon)".into(),
        );
    }

    ENGINE_INITIALIZED.with(|f| f.set(true));

    // Keep the Unix argv storage alive until cef_shutdown.
    EARLY_ARGS.with(|cell| *cell.borrow_mut() = Some(args));
    sync_pump_keep_alive();
    arm_pump(Instant::now());
    Ok(())
}

/// Cleanly shuts down CEF after all tabs have been closed.
pub fn shutdown_engine() {
    PUMP_KEEP_ALIVE.store(false, Ordering::Relaxed);
    PUMP_ARMED_UNTIL_MS.store(0, Ordering::Release);
    PUMP_TIMER.with(|cell| {
        if let Some(t) = cell.borrow_mut().take() {
            t.stop();
        }
    });
    if ENGINE_INITIALIZED.with(|f| f.replace(false)) {
        // Browser destruction is asynchronous. Let OnBeforeClose release each
        // browser before cef_shutdown, including views still being created.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !BROWSERS.with_borrow(Vec::is_empty) {
            if Instant::now() >= deadline {
                log!(
                    "CEF did not finish closing {} browsers before exit",
                    BROWSERS.with_borrow(Vec::len)
                );
                return;
            }
            drain_cef();
            std::thread::sleep(Duration::from_millis(1));
        }
        shutdown();
        EARLY_ARGS.with(|cell| cell.borrow_mut().take());
    }
}

/// The embedded Chromium/CEF runtime version label.
pub fn browser_version(_env: &CefEnvironment) -> String {
    format!("CEF {} (Chromium Alloy)", sys::CEF_VERSION_MAJOR)
}

// In-process CDP helper (shared between WebView and DevToolsMessageObserver)

type CdpCallback = Box<dyn FnOnce(Result<String, String>)>;

struct PendingNav {
    url: String,
    retry: SocketRetry,
}

#[derive(Debug, PartialEq, Eq)]
enum SocketRetry {
    Disabled,
    Eligible,
    Failed(String),
    Terminal(String),
    Queued(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryOutcome {
    Started,
    Superseded,
    NoFrame,
}

// MSVC C enums are signed (`i32`) while Clang/GCC enums are unsigned (`u32`).
#[allow(clippy::unnecessary_cast)]
fn transition_bits(transition: TransitionType) -> u32 {
    transition.get_raw() as u32
}

fn is_user_navigation_away(transition_raw: u32, user_gesture: bool, is_redirect: bool) -> bool {
    if !user_gesture || is_redirect {
        return false;
    }
    let flags = transition_bits(TransitionType::CLIENT_REDIRECT_FLAG)
        | transition_bits(TransitionType::SERVER_REDIRECT_FLAG);
    if (transition_raw & flags) != 0 {
        return false;
    }
    let core = transition_raw & transition_bits(TransitionType::SOURCE_MASK);
    core != transition_bits(TransitionType::FORM_SUBMIT)
}

/// Only plain GET navigations without post data, not triggered by a form submission or history
/// traversal, and (for redirects) continuing a safe chain may be retried by URL. `on_before_browse`
/// records only `http` and `https` addresses.
fn is_safe_retry_request(
    method: &str,
    has_post_data: bool,
    transition_raw: u32,
    is_redirect: bool,
    prev_safe: Option<bool>,
) -> bool {
    let core = transition_raw & transition_bits(TransitionType::SOURCE_MASK);
    let form_submit = core == transition_bits(TransitionType::FORM_SUBMIT);
    let forward_back = (transition_raw & transition_bits(TransitionType::FORWARD_BACK_FLAG)) != 0;
    let this_safe =
        method.eq_ignore_ascii_case("GET") && !has_post_data && !form_submit && !forward_back;
    if is_redirect {
        prev_safe == Some(true) && this_safe
    } else {
        this_safe
    }
}

struct UnresponsiveState<T> {
    callback: Option<T>,
    agent: bool,
}

impl<T> UnresponsiveState<T> {
    const fn new() -> Self {
        Self {
            callback: None,
            agent: false,
        }
    }

    fn set_agent(&mut self, agent: bool) -> bool {
        self.agent = agent;
        if agent {
            self.clear()
        } else {
            false
        }
    }

    fn on_unresponsive(&mut self, callback: T) -> (i32, Option<EngineEvent>) {
        if self.agent {
            return (0, None);
        }
        // Replacing a stale callback drops it without calling wait(), so it cannot
        // reset the wait timer for the newer hang callback.
        self.callback = Some(callback);
        (1, Some(EngineEvent::PageUnresponsive(true)))
    }

    fn clear(&mut self) -> bool {
        self.callback.take().is_some()
    }

    fn on_responsive(&mut self) -> Option<EngineEvent> {
        self.clear().then_some(EngineEvent::PageUnresponsive(false))
    }

    fn take(&mut self) -> Option<T> {
        self.callback.take()
    }
}

// CEF calls the audio and request handlers off the UI thread. Share one
// allocation, keeping the locks independent and auth lazy until a challenge.
#[derive(Default)]
struct SharedView {
    audio: Mutex<audio::Tap>,
    auth: OnceLock<Option<Box<auth::Queue>>>,
}

impl SharedView {
    fn auth(&self) -> Option<&auth::Queue> {
        self.auth.get()?.as_deref()
    }

    fn begin_auth(&self) -> Option<&auth::Queue> {
        self.auth
            .get_or_init(|| Some(Box::new(auth::Queue::new())))
            .as_deref()
    }

    fn cancel_auth(&self, tab: TabId) {
        if self.auth().is_some_and(|q| q.cancel(false)) {
            post_engine(tab, EngineEvent::AuthChanged);
        }
    }

    fn close_auth(&self) {
        // If a first challenge is racing with close, either drain it or
        // leave this slot disabled before the IO thread gets to it.
        if let Some(queue) = self.auth.get_or_init(|| None) {
            queue.cancel(true);
        }
    }
}

#[derive(Default)]
struct InputReports(Vec<Dispatch>);

struct Dispatch {
    id: i32,
    kind: &'static str,
    stamp: f64,
    confirmed: bool,
    reported: bool,
    sent: Instant,
}

impl InputReports {
    fn begin(&mut self, id: i32, method: &str, params: &mut serde_json::Value) {
        // A queued hardware event can have exactly the same timestamp and
        // button as a backdated dispatch. Put the synthetic stream slightly
        // ahead of the renderer's clock instead. Shift releases and motion
        // with presses so gesture intervals and ordering are preserved.
        if !matches!(
            method,
            "Input.dispatchMouseEvent" | "Input.dispatchKeyEvent" | "Input.dispatchTouchEvent"
        ) || !params.is_object()
        {
            return;
        }
        // Raw DevTools accepts timestamps in seconds. Leave even invalid
        // caller values intact for Chromium to validate. A caller-supplied
        // past event cannot be distinguished from queued physical input.
        let stamp = if let Some(value) = params.get("timestamp") {
            let Some(seconds) = value.as_f64() else {
                return;
            };
            seconds * 1000.0
        } else {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64()
                * 1000.0
                + 100.0;
            params["timestamp"] = serde_json::json!(ms / 1000.0);
            ms
        };
        let kind = match (method, params["type"].as_str()) {
            ("Input.dispatchMouseEvent", Some("mousePressed")) => match params["button"].as_str() {
                Some("right") => "right",
                Some("middle") => "middle",
                Some("left") | None => "mouse",
                _ => return,
            },
            ("Input.dispatchMouseEvent", Some("mouseWheel")) => {
                let x = params["deltaX"].as_f64().unwrap_or_default();
                let y = params["deltaY"].as_f64().unwrap_or_default();
                if y > 0.0 {
                    "down"
                } else if y < 0.0 {
                    "up"
                } else if x > 0.0 {
                    "forward"
                } else if x < 0.0 {
                    "backward"
                } else {
                    "wheel"
                }
            }
            ("Input.dispatchKeyEvent", Some("rawKeyDown" | "keyDown")) => {
                if params["autoRepeat"] == true {
                    "repeat"
                } else {
                    "keydown"
                }
            }
            ("Input.dispatchTouchEvent", Some("touchStart")) => "touch",
            _ => return,
        };
        self.expire();
        self.0.push(Dispatch {
            id,
            kind,
            stamp,
            confirmed: false,
            reported: false,
            sent: Instant::now(),
        });
    }

    fn expire(&mut self) {
        self.0
            .retain(|d| !d.confirmed || d.sent.elapsed() < Duration::from_secs(2));
    }

    // Some reports precede the acknowledgement. Hold only that exact report
    // and release it as human on rejection or cancellation.
    fn finish(&mut self, id: i32, success: bool) -> bool {
        let Some(i) = self.0.iter().position(|d| d.id == id) else {
            return false;
        };
        if !success || self.0[i].reported {
            return self.0.swap_remove(i).reported && !success;
        }
        self.0[i].confirmed = true;
        self.0[i].sent = Instant::now();
        false
    }

    fn human(&mut self, payload: &str) -> bool {
        self.expire();
        let Some((kind, times)) = payload.split_once(':') else {
            return true;
        };
        let mut times = times
            .split(':')
            .map(|s| s.parse::<f64>().ok().filter(|n| n.is_finite()));
        let Some(Some(stamp)) = times.next() else {
            return true;
        };
        let (Some(Some(wall)), Some(Some(age)), None) = (times.next(), times.next(), times.next())
        else {
            return true;
        };
        // Check at listener time, not when this message reaches the browser.
        // Even a perfectly matching report belongs to the user if the event
        // was already in the past. A stalled renderer thus fails safe.
        let wall = wall + 0.5; // Date.now truncates to milliseconds.
        let Some(i) = self.0.iter().position(|d| {
            if d.reported || d.kind != kind || age >= -2.0 {
                return false;
            }
            let a = (stamp - d.stamp).abs();
            let b = (wall - d.stamp).abs();
            // Windows can shift both clocks together by more than 2 ms.
            // Only admit that extra skew when the two estimates agree.
            (a <= 2.0 && b <= 1.5) || (a.max(b) <= 4.0 && (stamp - wall).abs() <= 1.0)
        }) else {
            if let Some(d) = self.0.iter().rev().find(|d| !d.reported && d.kind == kind) {
                debug!(
                    "Unmatched input clock delta {:.2} ms, wall delta {:?} ms, age {:?} ms",
                    stamp - d.stamp,
                    wall - d.stamp,
                    age
                );
            }
            return true;
        };
        if self.0[i].confirmed {
            self.0.swap_remove(i);
        } else {
            self.0[i].reported = true;
        }
        false
    }
}

fn next_document() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct CdpState {
    inputs: InputReports,
    document: u64,
    drag_document: Option<u64>,
    drag_token: Option<String>,
    tab: TabId,
    parent: NativeWindow,
    is_agent: bool,
    agent_auto_download: bool,
    tab_download_dir: Option<(PathBuf, bool)>,
    next_download_target: Option<(PathBuf, bool)>,
    pending_url_downloads: std::collections::VecDeque<PendingUrlDownload>,
    permissions: Vec<permissions::Pending>,
    pending: HashMap<i32, CdpCallback>,
    cert_nav_url: Option<String>,
    cert_error: Option<Box<cert_error::Pending>>,
    canceled_cert_url: Option<String>,
    /// The one outstanding request to this view's PDF frame: its callback key and CDP session.
    pdf_call: Option<(i32, Box<str>)>,
    dialog: Option<serde_json::Value>,
    /// Set while an agent drags: null until the page starts a native drag, then its data.
    drag: Option<serde_json::Value>,
    shared: Arc<SharedView>,
    // Per-view intent, independent of whether agent audio capture is enabled.
    speaker_muted: bool,
    page_log: bool,
    events: Option<std::collections::VecDeque<serde_json::Value>>,
    closing: bool,
    retrying: bool,
    pending_nav: Option<PendingNav>,
    // None while the child is hidden. Keep only the current hover target.
    status: Option<String>,
    unresponsive: UnresponsiveState<UnresponsiveProcessCallback>,
}

impl CdpState {
    fn finish_input(&mut self, id: i32, success: bool) {
        if self.inputs.finish(id, success) {
            post_engine(self.tab, EngineEvent::HumanInput);
        }
    }

    fn page_event(&mut self, method: &str) {
        if matches!(
            method,
            "Page.frameNavigated"
                | "Page.navigatedWithinDocument"
                | "Page.frameAttached"
                | "Page.frameDetached"
                | "Page.frameSubtreeWillBeDetached"
                | "Page.documentOpened"
                | "Inspector.targetCrashed"
        ) {
            self.document = next_document();
        }
    }

    fn begin_drag(&mut self, token: String) -> bool {
        if self.drag_token.is_some() {
            return false;
        }
        self.drag_document = Some(self.document);
        self.drag_token = Some(token);
        self.drag = Some(serde_json::Value::Null);
        true
    }

    fn finish_drag(&mut self, token: &str) -> Option<bool> {
        if self.drag_token.as_deref() != Some(token) {
            return None;
        }
        self.drag_token = None;
        Some(self.drag_document.take() != Some(self.document))
    }

    fn stale_drag(&self, method: &str) -> bool {
        matches!(
            method,
            "Input.dispatchMouseEvent" | "Input.dispatchDragEvent"
        ) && self.drag_document.is_some_and(|id| id != self.document)
    }

    fn new(tab: TabId, parent: NativeWindow) -> Self {
        Self {
            tab,
            parent,
            is_agent: false,
            agent_auto_download: false,
            tab_download_dir: None,
            next_download_target: None,
            pending_url_downloads: std::collections::VecDeque::new(),
            permissions: Vec::new(),
            pending: HashMap::new(),
            cert_nav_url: None,
            cert_error: None,
            canceled_cert_url: None,
            pdf_call: None,
            dialog: None,
            drag: None,
            inputs: InputReports::default(),
            document: next_document(),
            drag_document: None,
            drag_token: None,
            shared: Default::default(),
            speaker_muted: false,
            page_log: false,
            events: None,
            closing: false,
            retrying: false,
            pending_nav: None,
            status: None,
            unresponsive: UnresponsiveState::new(),
        }
    }

    fn status_changed(&mut self, value: String) -> Option<EngineEvent> {
        let last = self.status.as_mut()?;
        if *last == value {
            return None;
        }
        last.clone_from(&value);
        Some(EngineEvent::StatusMessage(value))
    }

    fn record_browse(
        &mut self,
        url: String,
        method: &str,
        has_post_data: bool,
        transition_raw: u32,
        is_redirect: bool,
    ) {
        let prev_safe = self
            .pending_nav
            .as_ref()
            .map(|p| p.retry == SocketRetry::Eligible);
        // A retry gets no further attempts, including across redirects.
        let safe = !std::mem::take(&mut self.retrying)
            && is_safe_retry_request(
                method,
                has_post_data,
                transition_raw,
                is_redirect,
                prev_safe,
            );
        self.pending_nav = Some(PendingNav {
            url,
            retry: if safe {
                SocketRetry::Eligible
            } else {
                SocketRetry::Disabled
            },
        });
    }

    fn invalidate_pending_nav(&mut self) {
        self.retrying = false;
        self.pending_nav = None;
    }

    // Stop and same-document changes need not generate another loading callback.
    // If the original completion is already queued as a retry, settle it instead.
    fn cancel_retry(&mut self) -> Option<EngineEvent> {
        let queued = self
            .pending_nav
            .as_ref()
            .is_some_and(|p| matches!(p.retry, SocketRetry::Queued(_)));
        self.invalidate_pending_nav();
        queued.then_some(EngineEvent::NavigationCompleted(None))
    }

    fn on_address_change(&mut self, url: &str) -> Option<EngineEvent> {
        if !url.is_empty()
            && !url.starts_with("chrome-error://")
            && self.pending_nav.as_ref().is_some_and(|p| p.url != url)
        {
            return self.cancel_retry();
        }
        None
    }

    fn socket_error(&mut self, url: &str, error: String) -> Option<EngineEvent> {
        if let Some(pending) = &mut self.pending_nav {
            if pending.url != url {
                return None;
            }
            pending.retry = match pending.retry {
                SocketRetry::Eligible => SocketRetry::Failed(error),
                SocketRetry::Disabled => SocketRetry::Terminal(error),
                _ => return None,
            };
            return None;
        }
        Some(EngineEvent::NavigationCompleted(Some(error)))
    }

    // CEF can deliver on_load_end and the final loading=false after on_load_error.
    // Wait for that boundary before scheduling another load. Ordinary navigations
    // always emit their usual completion and require no extra app event.
    fn finish_loading(&mut self) -> EngineEvent {
        if let Some(pending) = &mut self.pending_nav {
            if let SocketRetry::Failed(error) = &mut pending.retry {
                static NEXT_RETRY: AtomicU64 = AtomicU64::new(1);
                let ticket = NEXT_RETRY.fetch_add(1, Ordering::Relaxed);
                let error = std::mem::take(error);
                pending.retry = SocketRetry::Queued(ticket);
                return EngineEvent::SocketNotConnected { ticket, error };
            }
        }
        self.retrying = false;
        let error = self
            .pending_nav
            .take()
            .and_then(|pending| match pending.retry {
                SocketRetry::Terminal(error) => Some(error),
                _ => None,
            });
        EngineEvent::NavigationCompleted(error)
    }

    fn consume_retry(&mut self, ticket: u64) -> Option<String> {
        if self.pending_nav.as_ref()?.retry != SocketRetry::Queued(ticket) {
            return None;
        }
        self.retrying = true;
        Some(self.pending_nav.take()?.url)
    }
}

wrap_dev_tools_message_observer! {
    struct TachyonDevToolsObserver {
        state: Rc<RefCell<CdpState>>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: ::std::os::raw::c_int,
            success: ::std::os::raw::c_int,
            result: Option<&[u8]>,
        ) {
            self.state.borrow_mut().finish_input(message_id, success != 0);
            let cb = self.state.borrow_mut().pending.remove(&message_id);
            let Some(cb) = cb else {
                if success == 0 { debug!("CEF rejected CDP request {message_id}"); }
                return;
            };
            let text = result
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            if success != 0 {
                cb(Ok(text));
            } else {
                cb(Err(if text.is_empty() {
                    "CDP command failed".into()
                } else {
                    text
                }));
            }
        }

        fn on_dev_tools_event(
            &self,
            _browser: Option<&mut Browser>,
            method: Option<&CefString>,
            params: Option<&[u8]>,
        ) {
            let Some(method) = method else { return };
            let method = method.to_string();
            self.state.borrow_mut().page_event(&method);
            if method == "Page.javascriptDialogOpening" {
                if let Ok(v)=serde_json::from_slice::<serde_json::Value>(params.unwrap_or_default()){
                    let message:String=v["message"].as_str().unwrap_or_default().chars().take(500).collect();
                    self.state.borrow_mut().dialog=Some(serde_json::json!({"type":v["type"],"message":message}));
                }
            } else if method == "Page.javascriptDialogClosed" {
                self.state.borrow_mut().dialog=None;
            } else if method == "Input.dragIntercepted" {
                if let Some(drag) = self.state.borrow_mut().drag.as_mut() {
                    *drag = serde_json::from_slice::<serde_json::Value>(params.unwrap_or_default())
                        .map(|mut v| v["data"].take())
                        .unwrap_or_default();
                }
            }
            if let Some(events) = self.state.borrow_mut().events.as_mut() {
                if let Some(event) = crate::mcp::agent::diagnostic(&method,params.unwrap_or_default()) {
                    if events.len() >= 150 {
                        // A busy page must not push its own page loads out of a redirect chain.
                        let oldest = events.iter().position(|e| !e["detail"]["frame"].is_string()).unwrap_or(0);
                        events.remove(oldest);
                    }
                    events.push_back(event);
                }
            }
            if method != "Runtime.bindingCalled" && !self.state.borrow().page_log {
                return;
            }
            let params_str = String::from_utf8_lossy(params.unwrap_or_default());

            if method == "Runtime.bindingCalled" {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&params_str) {
                    let on = v.get("payload").and_then(|p| p.as_str()) == Some("1");
                    let tab = self.state.borrow().tab;
                    match v["name"].as_str() {
                        Some("__tachyonInteraction") if v["payload"] == "scale" => post_engine(tab, EngineEvent::ScaleChanged),
                        Some("__tachyonInteraction") => {
                            if self.state.borrow_mut().inputs.human(v["payload"].as_str().unwrap_or_default()) {
                                post_engine(tab, EngineEvent::HumanInput);
                            }
                        }
                        Some("__tachyonCanvasStore") => {
                            if let Some(payload)=v["payload"].as_str(){
                                post_engine(tab,EngineEvent::CanvasStore(payload.to_owned()));
                            }
                        }
                        Some("__tachyonUnsaved") => post_engine(tab, EngineEvent::UnsavedInput(on)),
                        Some("__tachyonAudible") => post_engine(tab, EngineEvent::Audible(on)),
                        Some(NOTIFY_BINDING) => {
                            if let Some(payload) = v["payload"].as_str() {
                                post_engine(tab, EngineEvent::Notify(payload.to_owned()));
                            }
                        }
                        _ => {}
                    }
                }
                return;
            }

            let tab = self.state.borrow().tab;
            if devtools::PAGE_ERROR_EVENTS.contains(&method.as_str()) {
                if let Some(line) = devtools::page_error(&method, &params_str) {
                    debug!("tab {tab}: page {line}");
                }
            }
        }
    }
}

// CEF's normal method-result callback does not include the child session.
// Register only for the lifetime of a single out-of-process frame request.
wrap_dev_tools_message_observer! {
    struct FrameObserver {
        state: std::rc::Weak<RefCell<CdpState>>,
        id: i32,
        session: String,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_message(
            &self,
            _browser: Option<&mut Browser>,
            message: Option<&[u8]>,
        ) -> ::std::os::raw::c_int {
            let Some(state) = self.state.upgrade() else { return 0 };
            let Ok(reply) = serde_json::from_slice::<serde_json::Value>(message.unwrap_or_default()) else { return 0 };
            // Navigation can discard a frame without a Runtime.evaluate reply.
            let detached = reply["method"] == "Target.detachedFromTarget"
                && reply["params"]["sessionId"] == self.session;
            if !detached && (reply["id"] != self.id || reply["sessionId"] != self.session) {
                return 0;
            }
            let cb = state.borrow_mut().pending.remove(&-self.id);
            if let Some(cb) = cb {
                cb(match reply.get("result") {
                    Some(value) => Ok(value.to_string()),
                    None if detached => Err("PDF frame closed during the request".into()),
                    None => Err("PDF frame command failed".into()),
                });
            }
            1
        }
    }
}

/// Tracks the one outstanding request to a PDF frame. `keep`, its observer
/// registration, lives until the request completes or is failed.
fn track_frame_call(
    state: &Rc<RefCell<CdpState>>,
    id: i32,
    session: &str,
    keep: impl Sized + 'static,
    done: impl FnOnce(Result<String, String>) + 'static,
) {
    let weak = Rc::downgrade(state);
    let mut tracked = state.borrow_mut();
    tracked.pdf_call = Some((id, session.into()));
    tracked.pending.insert(
        -id,
        Box::new(move |result| {
            if let Some(state) = weak.upgrade() {
                let mut state = state.borrow_mut();
                if state.pdf_call.as_ref().is_some_and(|(call, _)| *call == id) {
                    state.pdf_call = None;
                }
            }
            drop(keep);
            done(result);
        }),
    );
}

/// The PDF frame's renderer may never answer. Its decoder's deadline,
/// cancellation or exit ends the request here instead of after the dispatch
/// timeout, and frees the tab for the next request.
fn fail_frame_call(state: &RefCell<CdpState>, reason: &str) {
    let id = state.borrow().pdf_call.as_ref().map(|(id, _)| *id);
    let callback = id.and_then(|id| state.borrow_mut().pending.remove(&-id));
    match callback {
        Some(callback) => callback(Err(reason.into())),
        None => state.borrow_mut().pdf_call = None,
    }
}

/// Completes every pending CDP callback once without holding the `CdpState`
/// borrow, so callbacks can clean up frame state or release leases safely.
fn fail_pending(state: &RefCell<CdpState>, reason: &str) -> usize {
    let pending: Vec<_> = {
        let mut state = state.borrow_mut();
        state.pdf_call = None;
        state.pending.drain().collect()
    };
    let count = pending.len();
    for (id, cb) in pending {
        state.borrow_mut().finish_input(id, false);
        cb(Err(reason.to_owned()));
    }
    count
}

/// Drops a pending CDP callback without invoking it, releasing its pump lease
/// and captured sender once the caller has already stopped waiting.
fn cancel_cdp_in(state: &RefCell<CdpState>, id: i32) -> bool {
    state.borrow_mut().finish_input(id, false);
    let removed = state.borrow_mut().pending.remove(&id);
    removed.is_some()
}

fn send_cdp(
    host: &BrowserHost,
    state: &Rc<RefCell<CdpState>>,
    method: &str,
    mut params: serde_json::Value,
    done: Option<CdpCallback>,
) -> Option<i32> {
    let id = NEXT_CDP_ID.fetch_add(1, Ordering::Relaxed);
    let tracked = done.is_some();
    if let Some(cb) = done {
        state.borrow_mut().inputs.begin(id, method, &mut params);
        state.borrow_mut().pending.insert(id, cb);
    }
    let msg = serde_json::json!({
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    if host.send_dev_tools_message(Some(msg.as_bytes())) == 0 {
        state.borrow_mut().finish_input(id, false);
        let callback = state.borrow_mut().pending.remove(&id);
        if let Some(cb) = callback {
            cb(Err("Could not send CDP message to CEF browser".into()));
        }
        None
    } else {
        // Agent requests and tab lifecycle changes should never wait for
        // the idle safety timer, even if Chromium sends no wake request.
        arm_pump(Instant::now());
        tracked.then_some(id)
    }
}

fn post_engine(tab: TabId, event: EngineEvent) {
    post(Event::Engine(tab, event));
}

fn post_new_window(tab: TabId, url: Option<&CefString>, background: bool, new_window: bool) {
    let uri = url.map(|u| u.to_string()).unwrap_or_default();
    post_engine(
        tab,
        EngineEvent::NewWindow(NewWindowRequest {
            uri,
            background,
            new_window,
        }),
    );
}

/// Copies one entry at a time out of `list`: `None` for one CEF could not read.
/// cef-rs 158's own iterator doesn't clear the copied UTF-16 values.
fn string_list(list: &mut CefStringList) -> impl Iterator<Item = Option<String>> + '_ {
    let raw: *mut sys::_cef_string_list_t = list.into();
    // SAFETY: the iterator borrows the list, which owns the source strings. CEF accepts any index
    // below the size, and each value is cleared once its text is copied.
    let count = if raw.is_null() {
        0
    } else {
        unsafe { sys::cef_string_list_size(raw) }
    };
    (0..count).map(move |i| unsafe {
        let mut value = std::mem::zeroed();
        let text = (sys::cef_string_list_value(raw, i, &mut value) != 0)
            .then(|| CefString::from(std::ptr::from_ref(&value)).to_string());
        sys::cef_string_utf16_clear(&mut value);
        text
    })
}

wrap_download_image_callback! {
    struct FaviconDownloadCallback {
        tab: TabId,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(
            &self,
            _image_url: Option<&CefString>,
            _http_status_code: ::std::os::raw::c_int,
            image: Option<&mut Image>,
        ) {
            let Some(image) = image else { return };
            let mut w = 0;
            let mut h = 0;
            let Some(bin) = image.as_png(1.0, 1, Some(&mut w), Some(&mut h)) else {
                return;
            };
            let size = bin.size();
            let raw = bin.raw_data();
            if size > 0 && !raw.is_null() {
                let bytes = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), size) }.to_vec();
                post_engine(self.tab, EngineEvent::Favicon(bytes));
            }
        }
    }
}

type CreatedCb = Rc<RefCell<Option<Box<dyn FnOnce(Result<WebView, String>)>>>>;

wrap_life_span_handler! {
    struct TachyonLifeSpanHandler {
        tab: TabId,
        cdp: Rc<RefCell<CdpState>>,
        on_created: CreatedCb,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser.cloned() else { return };
            if !ENGINE_INITIALIZED.get() {
                if let Some(host) = browser.host() {
                    host.close_browser(1);
                }
                return;
            }
            let mut registration = None;
            if let Some(host) = browser.host() {
                let mut observer = TachyonDevToolsObserver::new(self.cdp.clone());
                registration = host.add_dev_tools_message_observer(Some(&mut observer));
                // Where a tab's notification API sends what its pages ask for and show.
                // DevTools panes are made for tab 0 and get none.
                if self.tab != 0 {
                    let world = INPUT_WORLD;
                    send_cdp(&host,&self.cdp,"Runtime.addBinding",
                        serde_json::json!({"name":"__tachyonInteraction","executionContextName":world}),None);
                    send_cdp(&host,&self.cdp,"Page.addScriptToEvaluateOnNewDocument",
                        serde_json::json!({"source":INPUT_SCRIPT,"worldName":world,"runImmediately":true}),None);
                    send_cdp(&host, &self.cdp, "Runtime.addBinding",
                        serde_json::json!({ "name": NOTIFY_BINDING }), None);
                }
            }
            let view = WebView {
                browser,
                decoder: RefCell::default(),
                cdp: self.cdp.clone(),
                _cdp_reg: registration,
                bounds: Cell::new(Bounds::default()),
                visibility: Cell::new(None),
                look: Cell::default(),
            };
            if let Some(cb) = self.on_created.borrow_mut().take() {
                cb(Ok(view));
            }
        }

        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let background = target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB
                || win::page_background_click();
            let new_window = target_disposition == WindowOpenDisposition::NEW_WINDOW;
            post_new_window(self.tab, target_url, background, new_window);
            // Cancel CEF's native popup window; Tachyon opens it as a managed tab instead.
            1
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            // The Windows and macOS default asks the root window to close.
            // X11 sends WM_DELETE_WINDOW to the CEF child itself.
            #[cfg(any(windows, target_os = "macos"))]
            {
                if let Some(browser) = browser {
                    CLOSING_VIEWS.with_borrow_mut(|views| views.push(browser.clone()));
                    arm_pump(Instant::now());
                }
                1
            }
            #[cfg(target_os = "linux")]
            { let _ = browser; 0 }
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            cert_error::cancel_nav(&self.cdp);
            BROWSERS.with_borrow_mut(|views| views.retain(|v| !Rc::ptr_eq(v, &self.cdp)));
            let mut state = self.cdp.borrow_mut();
            state.unresponsive.clear();
            state.shared.close_auth();
            let pending_downloads: Vec<_> = state.pending_url_downloads.drain(..).collect();
            if !state.closing {
                state.closing = true;
                post_engine(self.tab, EngineEvent::CloseRequested);
            }
            drop(state);
            for pending in pending_downloads {
                let id = NEXT_DOWNLOAD.fetch_add(1, Ordering::Relaxed);
                post(Event::Download(DownloadUpdate {
                    id,
                    state: DownloadState::Canceled,
                    path: String::new(),
                    tab: self.tab,
                    received: 0,
                    total: 0,
                    paused: false,
                    callback: None,
                    mime_type: String::new(),
                    url: pending.normalized_url,
                    error: Some("Tab closed".into()),
                    explicit_owner: Some(pending.owner),
                    request_id: Some(pending.request_id),
                }));
            }
            permissions::cancel(&self.cdp);
            fail_pending(&self.cdp, "Browser tab closed before responding");
        }
    }
}

wrap_display_handler! {
    struct TachyonDisplayHandler {
        tab: TabId,
        cdp: Rc<RefCell<CdpState>>,
    }

    impl DisplayHandler {
        fn on_status_message(&self, _browser: Option<&mut Browser>, value: Option<&CefString>) {
            let mut state = self.cdp.borrow_mut();
            if state.status.is_some() {
                if let Some(event) = state.status_changed(value.map(ToString::to_string).unwrap_or_default()) {
                    post_engine(self.tab, event);
                }
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(|t| t.to_string()).unwrap_or_default();
            post_engine(self.tab, EngineEvent::TitleChanged(title));
        }

        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                let url = url.map(|u| u.to_string()).unwrap_or_default();
                if let Some(event) = self.cdp.borrow_mut().on_address_change(&url) {
                    post_engine(self.tab, event);
                }
                post_engine(self.tab, EngineEvent::SourceChanged(url));
            }
        }

        fn on_favicon_urlchange(
            &self,
            browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let Some(list) = icon_urls else { return };
            let first_url = string_list(list).next().flatten();
            let Some(url) = first_url.filter(|u| !u.is_empty()) else {
                post_engine(self.tab, EngineEvent::Favicon(Vec::new()));
                return;
            };
            if let Some(host) = browser.and_then(|b| b.host()) {
                let mut cb = FaviconDownloadCallback::new(self.tab);
                host.download_image(Some(&CefString::from(url.as_str())), 1, 64, 0, Some(&mut cb));
            }
        }

        fn on_fullscreen_mode_change(
            &self,
            _browser: Option<&mut Browser>,
            fullscreen: ::std::os::raw::c_int,
        ) {
            post_engine(self.tab, EngineEvent::FullScreen(fullscreen != 0));
        }
    }
}

wrap_load_handler! {
    struct TachyonLoadHandler {
        tab: TabId,
        cdp: Rc<RefCell<CdpState>>,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            post_engine(
                self.tab,
                EngineEvent::HistoryChanged {
                    can_back: can_go_back != 0,
                    can_forward: can_go_forward != 0,
                },
            );
            if is_loading == 0 {
                let event = self.cdp.borrow_mut().finish_loading();
                post_engine(self.tab, event);
            }
        }

        fn on_load_start(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            transition_type: TransitionType,
        ) {
            // Covers child frames in another renderer, even across a DevTools target swap.
            self.cdp.borrow_mut().document = next_document();
            if frame.is_some_and(|f| f.is_main() != 0) {
                permissions::cancel(&self.cdp);
                // Chromium can reset the speaker at document commit. Do this
                // synchronously, even if nobody ever sends a command to this tab.
                if self.cdp.borrow().speaker_muted {
                    if let Some(host) = browser.and_then(|b| b.host()) {
                        restore_speaker_mute(&host);
                    }
                }
                let reload = transition_bits(transition_type)
                    & transition_bits(TransitionType::SOURCE_MASK)
                    == transition_bits(TransitionType::RELOAD);
                post_engine(self.tab, EngineEvent::NavigationStarting { reload });
            }
        }

        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            http_status_code: ::std::os::raw::c_int,
        ) {
            if let Some(frame) = frame.filter(|f| f.is_main() != 0) {
                if self.cdp.borrow().cert_nav_url.is_some() {
                    let url = CefString::from(&frame.url()).to_string();
                    cert_error::finish_nav(&self.cdp, Some(&url));
                }
                if http_status_code > 0
                    && !self.cdp.borrow().pending_nav.as_ref().is_some_and(|p| matches!(p.retry, SocketRetry::Failed(_) | SocketRetry::Terminal(_) | SocketRetry::Queued(_)))
                {
                    post_engine(self.tab, EngineEvent::HttpStatus(http_status_code));
                }
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                let failed = failed_url.map(|u| u.to_string()).filter(|s| !s.is_empty());
                cert_error::finish_nav(&self.cdp, failed.as_deref());
                if cert_error::is_cert_error_code(error_code) {
                    if let Some(url) = failed.as_deref() {
                        let mut state = self.cdp.borrow_mut();
                        if state
                            .canceled_cert_url
                            .as_deref()
                            .is_some_and(|u| cert_error::same_document_url(u, url))
                        {
                            state.canceled_cert_url = None;
                            if state.pending_nav.as_ref().is_some_and(|p| p.url == url) {
                                state.pending_nav = None;
                            }
                            return;
                        }
                    }
                }
                if error_code == Errorcode::ABORTED {
                    if let Some(url) = failed.as_deref() {
                        let mut state = self.cdp.borrow_mut();
                        if state
                            .pending_nav
                            .as_ref()
                            .is_some_and(|p| p.url == url && matches!(p.retry, SocketRetry::Eligible | SocketRetry::Disabled))
                        {
                            state.pending_nav = None;
                        }
                    }
                    return;
                }
                let msg = error_text
                    .map(|t| t.to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "load error".into());
                let raw = error_code.get_raw();
                let formatted = format!("{msg} ({raw})");
                if error_code == Errorcode::SOCKET_NOT_CONNECTED {
                    if let Some(url) = failed.as_deref() {
                        if let Some(event) = self.cdp.borrow_mut().socket_error(url, formatted) {
                            post_engine(self.tab, event);
                        }
                        return;
                    }
                }
                if let Some(url) = failed.as_deref() {
                    let mut state = self.cdp.borrow_mut();
                    if state.pending_nav.as_ref().is_some_and(|p| p.url == url) {
                        state.pending_nav = None;
                    }
                }
                post_engine(self.tab, EngineEvent::NavigationCompleted(Some(formatted)));
            }
        }
    }
}

// One frame navigation to a scheme CEF cannot load. Cancelling it here keeps the page: letting it
// run on to on_protocol_execution and declining there ends in ERR_UNKNOWN_URL_SCHEME, whose error
// page replaces the site. Runs on CEF's IO thread.
wrap_resource_request_handler! {
    struct ProtocolResourceHandler {
        tab: TabId,
        origin: Option<String>,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let Some(req) = request else {
                return ReturnValue::CANCEL;
            };
            // An image or fetch must not open apps. It fails as an unknown scheme.
            let kind = req.resource_type();
            if kind != ResourceType::MAIN_FRAME && kind != ResourceType::SUB_FRAME {
                return ReturnValue::CONTINUE;
            }
            let url = CefString::from(&req.url()).to_string();
            let (tab, origin) = (self.tab, self.origin.clone());
            // The app's event queue is per thread, so hop to the UI thread first.
            if let Err(e) = slint::invoke_from_event_loop(move || {
                post_engine(tab, EngineEvent::ExternalProtocol { url, origin });
            }) {
                log!("tab {tab}: could not ask about an external app link: {e}");
            }
            ReturnValue::CANCEL
        }
    }
}

// Runs on CEF's IO thread for every request. Only a host the list blocks costs more than the
// lookup: the tab's sites opened once, and its page tally.
wrap_resource_request_handler! {
    struct AdblockResourceHandler {
        tab: TabId,
        blocklist: Arc<Blocklist>,
        blocks: Arc<TabBlocks>,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let Some(req) = request else {
                return ReturnValue::CONTINUE;
            };
            let url = CefString::from(&req.url()).to_string();
            let Some(host) = self.blocklist.blocked_host(&url) else {
                return ReturnValue::CONTINUE;
            };
            if self.blocks.allows(&host) {
                return ReturnValue::CONTINUE;
            }
            // A page the tab opens was already turned away in on_before_browse, which says why.
            if req.resource_type() != ResourceType::MAIN_FRAME {
                self.blocks.record(&host);
            }
            BLOCKED_REQUESTS.fetch_add(1, Ordering::Relaxed);
            debug!("tab {}: blocked a request to {host}", self.tab);
            ReturnValue::CANCEL
        }
    }
}

wrap_request_handler! {
    struct TachyonRequestHandler {
        tab: TabId,
        shared: Arc<SharedView>,
        cdp: Rc<RefCell<CdpState>>,
        blocker: Option<ResourceRequestHandler>,
        blocklist: Option<Arc<Blocklist>>,
        blocks: Arc<TabBlocks>,
    }

    impl RequestHandler {
        fn auth_credentials(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            is_proxy: i32,
            host: Option<&CefString>,
            port: i32,
            realm: Option<&CefString>,
            _scheme: Option<&CefString>,
            callback: Option<&mut AuthCallback>,
        ) -> i32 {
            // IO thread. Never touch the UI-thread CdpState here. Returning 0
            // cancels immediately for agent tabs and DevTools.
            let (Some(auth), Some(host), Some(callback)) = (self.shared.begin_auth(), host, callback)
                else { return 0 };
            let host = host.to_string();
            if host.is_empty() { return 0; }
            let challenge = auth::Challenge::new(
                is_proxy != 0, &host, port,
                &origin_url.map(ToString::to_string).unwrap_or_default(),
                &realm.map(ToString::to_string).unwrap_or_default(),
            );
            auth.request(self.tab, challenge, callback)
        }

        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            user_gesture: i32,
            is_redirect: i32,
        ) -> i32 {
            // Invalidate further sends as soon as navigation starts. Input
            // already accepted by Chromium cannot be recalled here.
            if self.cdp.borrow().drag_document.is_some() {
                self.cdp.borrow_mut().document = next_document();
            }
            let Some(request) = request else {return 0;};
            if !frame.is_some_and(|f| f.is_main() != 0) {return 0;}
            let url = CefString::from(&request.url()).to_string();
            // This page stays, so its block counts and its load state still hold.
            // ProtocolResourceHandler takes the link from here.
            if crate::external_protocol::leaves_browser(&url) {
                return 0;
            }
            permissions::cancel(&self.cdp);
            self.shared.cancel_auth(self.tab);
            let host = crate::url_input::host_of(&url);
            cert_error::cancel_nav(&self.cdp);
            if let (Some(list), Some(host)) = (&self.blocklist, &host) {
                if let Some(rule) = list.rule(host).filter(|_| !self.blocks.allows(host)) {
                    self.cdp.borrow_mut().invalidate_pending_nav();
                    post_engine(self.tab, EngineEvent::Blocked { url, host: host.clone(), rule });
                    return 1;
                }
            }
            if let Some(event) = self.cdp.borrow_mut().unresponsive.on_responsive() {
                post_engine(self.tab, event);
            }
            let transition_raw = transition_bits(request.transition_type());
            if is_user_navigation_away(transition_raw, user_gesture != 0, is_redirect != 0) {
                post_engine(self.tab, EngineEvent::UserNavigation);
            }
            if is_redirect == 0 {
                self.blocks.page_started(host.as_deref());
            }
            if url.starts_with("https://") || url.starts_with("http://") {
                let method = CefString::from(&request.method()).to_string();
                let mut state = self.cdp.borrow_mut();
                state.cert_nav_url = url.starts_with("https://").then(|| url.clone());
                state.record_browse(
                    url,
                    &method,
                    method.eq_ignore_ascii_case("GET") && request.post_data().is_some(),
                    transition_raw,
                    is_redirect != 0,
                );
            } else {
                self.cdp.borrow_mut().invalidate_pending_nav();
            }
            0
        }

        fn on_certificate_error(
            &self,
            _browser: Option<&mut Browser>,
            cert_error_code: Errorcode,
            request_url: Option<&CefString>,
            ssl_info: Option<&mut Sslinfo>,
            callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            let (Some(url_str), Some(callback)) = (request_url, callback) else {
                return 0;
            };
            let url = url_str.to_string();
            let allowed = {
                let state = self.cdp.borrow();
                cert_error::can_prompt(
                    self.tab,
                    state.closing,
                    state.is_agent,
                    state.cert_nav_url.as_deref(),
                    &url,
                )
            };
            if !allowed {
                return 0;
            }
            let info = cert_error::info_from_cef(cert_error_code, &url, ssl_info);
            let old = {
                let mut state = self.cdp.borrow_mut();
                if state.closing || state.is_agent {
                    return 0;
                }
                state.canceled_cert_url = None;
                state
                    .cert_error
                    .replace(Box::new(cert_error::Pending::new(info.clone(), callback.clone())))
            };
            if let Some(old) = old {
                old.finish(false);
            }
            post_engine(self.tab, EngineEvent::CertError(info));
            1
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            request_initiator: Option<&CefString>,
            disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            // CEF passes this in already set when it has no loader for the URL's scheme.
            if disable_default_handling.is_some_and(|external| *external != 0) {
                // An opaque initiator reads "null", which names no origin. Never fall back to the
                // page's address: a sandboxed frame would borrow its site's saved permission.
                let origin = request_initiator
                    .and_then(|o| crate::notifications::origin_of(&o.to_string()));
                return Some(ProtocolResourceHandler::new(self.tab, origin));
            }
            self.blocker.clone()
        }

        // A link clicked with the middle button or Ctrl (Shift for a window) asks here for a tab
        // of its own; only one that targets a new window itself reaches on_before_popup. CEF's
        // default loads it in this tab instead, so open it the way Chrome does. Without a click or
        // key press behind it, the page gets CEF's default: no tabs it opened on its own.
        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let background = target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB;
            let new_window = target_disposition == WindowOpenDisposition::NEW_WINDOW;
            let new_tab = background
                || new_window
                || target_disposition == WindowOpenDisposition::NEW_FOREGROUND_TAB
                || target_disposition == WindowOpenDisposition::NEW_POPUP;
            if !new_tab || user_gesture == 0 {
                return 0;
            }
            post_new_window(self.tab, target_url, background, new_window);
            // Keep this tab where it is.
            1
        }

        fn on_render_process_unresponsive(
            &self,
            _browser: Option<&mut Browser>,
            callback: Option<&mut UnresponsiveProcessCallback>,
        ) -> ::std::os::raw::c_int {
            if self.tab == 0 {
                return 0;
            }
            let Some(callback) = callback else {
                return 0;
            };
            let (handled, event) = self
                .cdp
                .borrow_mut()
                .unresponsive
                .on_unresponsive(callback.clone());
            if let Some(event) = event {
                debug!("tab {}: render process unresponsive", self.tab);
                post_engine(self.tab, event);
            } else {
                debug!(
                    "tab {}: render process unresponsive (agent tab; waiting silently)",
                    self.tab
                );
            }
            handled
        }

        fn on_render_process_responsive(&self, _browser: Option<&mut Browser>) {
            if self.tab == 0 {
                return;
            }
            if let Some(event) = self.cdp.borrow_mut().unresponsive.on_responsive() {
                debug!("tab {}: render process responsive again", self.tab);
                post_engine(self.tab, event);
            }
        }

        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            status: TerminationStatus,
            error_code: ::std::os::raw::c_int,
            error_string: Option<&CefString>,
        ) {
            permissions::cancel(&self.cdp);
            self.cdp.borrow_mut().unresponsive.clear();
            self.shared.cancel_auth(self.tab);
            let reason = match status {
                TerminationStatus::PROCESS_CRASHED => "crashed",
                TerminationStatus::PROCESS_OOM => "out of memory",
                TerminationStatus::PROCESS_WAS_KILLED => "killed",
                TerminationStatus::EVICTED_FOR_MEMORY => "evicted for memory",
                TerminationStatus::LAUNCH_FAILED => "launch failed",
                _ => "exited abnormally",
            };
            let extra = error_string.map(|s| s.to_string()).unwrap_or_default();
            let detail = if extra.is_empty() {
                format!("renderer {reason} (code {error_code})")
            } else {
                format!("renderer {reason} (code {error_code}, {extra})")
            };
            post_engine(self.tab, EngineEvent::ProcessFailed(detail));
            post_engine(self.tab, EngineEvent::RendererGone);
        }
    }
}

pub fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{
            FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
        };

        // Follow a moved Downloads folder for direct saves and Ctrl+J.
        unsafe {
            if let Ok(path) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
                let folder = std::ffi::OsString::from_wide(path.as_wide());
                CoTaskMemFree(Some(path.0.cast()));
                return folder.into();
            }
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join("Downloads");
        }
    }
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Downloads");
    }
    std::env::temp_dir()
}

pub fn set_ask_where_to_save(ask: bool) {
    ASK_WHERE_TO_SAVE.set(ask);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadTarget {
    Default,
    Dir(PathBuf),
    File(PathBuf),
}

struct PendingUrlDownload {
    request_id: u64,
    normalized_url: String,
    owner: String,
    target: DownloadTarget,
    overwrite: bool,
}

pub fn normalize_download_url(raw: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(raw) {
        parsed.set_fragment(None);
        return parsed.into();
    }
    raw.split('#').next().unwrap_or(raw).to_owned()
}

pub fn normalize_download_path(raw: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let replaced = raw.replace('/', "\\");
        let (prefix, rest) = if let Some(after) = replaced.strip_prefix("\\\\?\\") {
            ("\\\\?\\", after)
        } else if let Some(after) = replaced.strip_prefix("\\\\") {
            ("\\\\", after)
        } else {
            ("", replaced.as_str())
        };
        let mut out = String::with_capacity(replaced.len());
        out.push_str(prefix);
        let mut prev_sep = false;
        for ch in rest.chars() {
            if ch == '\\' {
                if !prev_sep {
                    out.push(ch);
                }
                prev_sep = true;
            } else {
                out.push(ch);
                prev_sep = false;
            }
        }
        // Strip trailing separator unless it's a drive root ("C:\") or UNC share root.
        while out.ends_with('\\') {
            let without = &out[..out.len() - 1];
            if without.len() == 2 && without.as_bytes()[1] == b':' {
                break;
            }
            if without == "\\\\?" || without == "\\" || without.is_empty() {
                break;
            }
            out.pop();
        }
        PathBuf::from(out)
    }
    #[cfg(not(windows))]
    {
        let mut out = String::with_capacity(raw.len());
        let mut prev_sep = false;
        for ch in raw.chars() {
            if ch == '/' {
                if !prev_sep {
                    out.push(ch);
                }
                prev_sep = true;
            } else {
                out.push(ch);
                prev_sep = false;
            }
        }
        while out.len() > 1 && out.ends_with('/') {
            out.pop();
        }
        PathBuf::from(out)
    }
}

#[cfg(windows)]
fn invalid_windows_component(component: &str) -> bool {
    if component.is_empty() || component.ends_with(' ') || component.ends_with('.') {
        return true;
    }
    if component
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return true;
    }
    let stem = component.split('.').next().unwrap_or(component);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn validate_save_path(raw: &str, is_dir: bool) -> Result<PathBuf, String> {
    let invalid = || {
        if is_dir {
            "save_dir must be an absolute directory path".to_string()
        } else {
            "save_to must be an absolute file path".to_string()
        }
    };
    if raw.is_empty() || raw.chars().any(|c| c == '\0' || (c as u32) < 0x20) {
        return Err(invalid());
    }
    if !is_dir && (raw.ends_with('/') || raw.ends_with('\\')) {
        return Err("save_to is a directory; use save_dir".into());
    }
    let path = normalize_download_path(raw);
    if !path.is_absolute() {
        return Err(invalid());
    }
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir | std::path::Component::ParentDir => {
                return Err(invalid());
            }
            #[cfg(windows)]
            std::path::Component::Normal(part)
                if part.to_str().is_none_or(invalid_windows_component) =>
            {
                return Err(invalid());
            }
            _ => {}
        }
    }
    if !is_dir {
        if path.file_name().is_none() {
            return Err(invalid());
        }
        if path.is_dir() {
            return Err("save_to is a directory; use save_dir".into());
        }
    } else if path.is_file() {
        return Err("save_dir is a file; use save_to".into());
    }
    Ok(path)
}

fn same_download_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        normalize_download_path(&a.to_string_lossy())
            .as_os_str()
            .eq_ignore_ascii_case(normalize_download_path(&b.to_string_lossy()).as_os_str())
    }
    #[cfg(not(windows))]
    {
        normalize_download_path(&a.to_string_lossy())
            == normalize_download_path(&b.to_string_lossy())
    }
}

fn path_in_use(path: &Path, pending: &HashMap<u64, PathBuf>) -> bool {
    pending
        .values()
        .any(|other| same_download_path(other, path))
}

/// Reserve names on CEF's UI thread across all tabs. User downloads fall back to Save As on
/// a filesystem error; agent downloads return the error without prompting.
fn direct_target(target: &Path, pending: &HashMap<u64, PathBuf>) -> std::io::Result<PathBuf> {
    let mut path = target.to_owned();
    for index in 1_u64.. {
        if !path.try_exists()? && !path_in_use(&path, pending) {
            return Ok(path);
        }
        let mut name = target.file_stem().unwrap_or_default().to_owned();
        name.push(format!(" ({index})"));
        if let Some(ext) = target.extension() {
            name.push(".");
            name.push(ext);
        }
        path.set_file_name(name);
    }
    unreachable!()
}

fn safe_suggested_name(suggested_name: &str) -> std::ffi::OsString {
    Path::new(suggested_name)
        .file_name()
        .filter(|name| !name.is_empty())
        .map_or_else(|| std::ffi::OsString::from("download"), ToOwned::to_owned)
}

fn reserve_agent_target(
    target: DownloadTarget,
    suggested_name: &str,
    overwrite: bool,
    pending: &mut HashMap<u64, PathBuf>,
    id: u64,
) -> Result<PathBuf, String> {
    match target {
        DownloadTarget::File(path) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create directory: {e}"))?;
            }
            if path_in_use(&path, pending) {
                return Err("Path in use by another download".into());
            }
            if !overwrite
                && path
                    .try_exists()
                    .map_err(|e| format!("Cannot check destination: {e}"))?
            {
                return Err("File exists; pass overwrite=true".into());
            }
            pending.insert(id, path.clone());
            Ok(path)
        }
        DownloadTarget::Dir(dir) => {
            std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create directory: {e}"))?;
            let candidate = dir.join(safe_suggested_name(suggested_name));
            if overwrite {
                if path_in_use(&candidate, pending) {
                    return Err("Path in use by another download".into());
                }
                pending.insert(id, candidate.clone());
                Ok(candidate)
            } else {
                let path = direct_target(&candidate, pending)
                    .map_err(|e| format!("Cannot prepare download path: {e}"))?;
                pending.insert(id, path.clone());
                Ok(path)
            }
        }
        DownloadTarget::Default => {
            let dir = default_downloads_dir();
            std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create directory: {e}"))?;
            let candidate = dir.join(safe_suggested_name(suggested_name));
            let path = direct_target(&candidate, pending)
                .map_err(|e| format!("Cannot prepare download path: {e}"))?;
            pending.insert(id, path.clone());
            Ok(path)
        }
    }
}

fn interrupt_reason_text(reason: DownloadInterruptReason) -> Option<String> {
    if reason == DownloadInterruptReason::NONE {
        return None;
    }
    let raw = format!("{:?}", reason.as_ref());
    Some(
        raw.strip_prefix("CEF_DOWNLOAD_INTERRUPT_REASON_")
            .unwrap_or(&raw)
            .to_owned(),
    )
}

pub struct DownloadUpdate {
    pub id: u64,
    pub state: DownloadState,
    pub path: String,
    pub tab: TabId,
    pub received: i64,
    pub total: i64,
    pub paused: bool,
    pub callback: Option<DownloadItemCallback>,
    pub mime_type: String,
    pub url: String,
    pub error: Option<String>,
    pub explicit_owner: Option<String>,
    pub request_id: Option<u64>,
}

#[cfg(windows)]
wrap_task! {
    struct FinishSaveDialog {
        id: u64,
        tab: TabId,
        chosen: Option<PathBuf>,
        mime_type: String,
        url: String,
    }
    impl Task {
        fn execute(&self) {
            let Some(cb) = SAVE_CALLBACKS.with_borrow_mut(|map| map.remove(&self.id)) else {
                return;
            };
            if let Some(path) = &self.chosen {
                let target = path.to_string_lossy();
                cb.cont(Some(&CefString::from(target.as_ref())), 0);
                arm_pump(Instant::now());
            } else {
                drop(cb);
                post(Event::Download(DownloadUpdate {
                    id: self.id,
                    paused: false,
                    callback: None,
                    state: DownloadState::Canceled,
                    path: String::new(),
                    tab: self.tab,
                    received: 0,
                    total: 0,
                    mime_type: self.mime_type.clone(),
                    url: self.url.clone(),
                    error: None,
                    explicit_owner: None,
                    request_id: None,
                }));
            }
        }
    }
}

#[cfg(any(test, not(windows)))]
struct SaveDialogQueue<T> {
    active: Option<u64>,
    pending: std::collections::VecDeque<(u64, T)>,
}

#[cfg(any(test, not(windows)))]
impl<T> Default for SaveDialogQueue<T> {
    fn default() -> Self {
        Self {
            active: None,
            pending: std::collections::VecDeque::new(),
        }
    }
}

#[cfg(any(test, not(windows)))]
impl<T> SaveDialogQueue<T> {
    /// Returns `prompt` immediately when no Save As dialog is open; otherwise queues FIFO.
    fn enqueue(&mut self, id: u64, prompt: T) -> Option<T> {
        if self.active.is_none() {
            self.active = Some(id);
            Some(prompt)
        } else {
            self.pending.push_back((id, prompt));
            None
        }
    }

    /// Releases the active slot once its Save As dialog finishes (a path was chosen or the
    /// transfer ended) and returns the next queued prompt to show.
    fn on_update(&mut self, id: u64, ended: bool, has_path: bool) -> Option<T> {
        if self.active == Some(id) {
            if ended || has_path {
                self.active = None;
                if let Some((next_id, next)) = self.pending.pop_front() {
                    self.active = Some(next_id);
                    return Some(next);
                }
            }
        } else if ended {
            self.pending.retain(|(queued, _)| *queued != id);
        }
        None
    }
}

wrap_download_handler! {
    struct TachyonDownloadHandler {
        tab: TabId,
        cdp: Rc<RefCell<CdpState>>,
        // CEF calls every download handler method on its UI thread.
        ids: Rc<RefCell<HashMap<u32, u64>>>,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_download(
            &self,
            browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let (Some(item), Some(cb)) = (download_item, callback) else { return 0 };
            let name = suggested_name
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "download".into());
            let mime_type = CefString::from(&item.mime_type()).to_string();
            let final_url = CefString::from(&item.url()).to_string();
            let original_url = CefString::from(&item.original_url()).to_string();
            let norm_orig = normalize_download_url(if original_url.is_empty() {
                &final_url
            } else {
                &original_url
            });
            let norm_final = normalize_download_url(&final_url);

            let agent_route = {
                let mut state = self.cdp.borrow_mut();
                if let Some(pos) = state.pending_url_downloads.iter().position(|p| {
                    p.normalized_url == norm_orig || p.normalized_url == norm_final
                }) {
                    let pending = state.pending_url_downloads.remove(pos).unwrap();
                    Some((
                        pending.target,
                        pending.overwrite,
                        Some(pending.owner),
                        Some(pending.request_id),
                    ))
                } else if state.agent_auto_download {
                    let (target, overwrite) = if let Some((file, ow)) =
                        state.next_download_target.take()
                    {
                        (DownloadTarget::File(file), ow)
                    } else if let Some((dir, ow)) = state.tab_download_dir.clone() {
                        (DownloadTarget::Dir(dir), ow)
                    } else {
                        (DownloadTarget::Default, false)
                    };
                    Some((target, overwrite, None, None))
                } else {
                    None
                }
            };

            let id = NEXT_DOWNLOAD.fetch_add(1, Ordering::Relaxed);
            if let Some((target, overwrite, explicit_owner, request_id)) = agent_route {
                let resolved = DIRECT_TARGETS.with_borrow_mut(|pending| {
                    reserve_agent_target(target, &name, overwrite, pending, id)
                });
                match resolved {
                    Ok(path) => {
                        let target_str = path.to_string_lossy().into_owned();
                        self.ids.borrow_mut().insert(item.id(), id);
                        debug!("download {id} starting: {target_str}");
                        post(Event::Download(DownloadUpdate {
                            id,
                            paused: item.is_paused() != 0,
                            callback: None,
                            state: DownloadState::InProgress,
                            path: target_str.clone(),
                            tab: self.tab,
                            received: 0,
                            total: item.total_bytes(),
                            mime_type,
                            url: final_url,
                            error: None,
                            explicit_owner,
                            request_id,
                        }));
                        cb.cont(Some(&CefString::from(target_str.as_str())), 0);
                        return 1;
                    }
                    Err(error) => {
                        debug!("download {id} rejected: {error}");
                        post(Event::Download(DownloadUpdate {
                            id,
                            paused: false,
                            callback: None,
                            state: DownloadState::Interrupted,
                            path: String::new(),
                            tab: self.tab,
                            received: 0,
                            total: item.total_bytes(),
                            mime_type,
                            url: final_url,
                            error: Some(error),
                            explicit_owner,
                            request_id,
                        }));
                        return 0;
                    }
                }
            }

            let dir = default_downloads_dir();
            let _ = std::fs::create_dir_all(&dir);
            let target = dir.join(safe_suggested_name(&name));
            let direct = if ASK_WHERE_TO_SAVE.get() {
                None
            } else {
                DIRECT_TARGETS.with_borrow_mut(|pending| {
                    let path = direct_target(&target, pending).ok()?;
                    pending.insert(id, path.clone());
                    Some(path)
                })
            };
            let ask = direct.is_none();
            let target_str = direct.unwrap_or(target).to_string_lossy().into_owned();
            self.ids.borrow_mut().insert(item.id(), id);
            debug!("download {id} starting: {target_str}");
            post(Event::Download(DownloadUpdate {
                id,
                paused: item.is_paused() != 0,
                callback: None,
                state: DownloadState::InProgress,
                path: target_str.clone(),
                tab: self.tab,
                received: 0,
                total: item.total_bytes(),
                mime_type,
                url: final_url,
                error: None,
                explicit_owner: None,
                request_id: None,
            }));
            if ask {
                #[cfg(windows)]
                {
                    let owner = browser
                        .and_then(|b| b.host())
                        .map_or(0, |h| h.window_handle().0 as isize);
                    let suggested = safe_suggested_name(&name).to_string_lossy().into_owned();
                    let tab = self.tab;
                    let mime_for_cancel = CefString::from(&item.mime_type()).to_string();
                    let url_for_cancel = CefString::from(&item.url()).to_string();
                    SAVE_CALLBACKS.with_borrow_mut(|map| map.insert(id, cb.clone()));
                    std::thread::spawn(move || {
                        let chosen = crate::platform::save_file_dialog(owner, dir, suggested);
                        let mut task = FinishSaveDialog::new(
                            id,
                            tab,
                            chosen,
                            mime_for_cancel,
                            url_for_cancel,
                        );
                        if post_task(ThreadId::UI, Some(&mut task)) == 0 {
                            log!("CEF could not dispatch the Save As result to its UI thread");
                        }
                    });
                }
                #[cfg(not(windows))]
                {
                    let ready = SAVE_DIALOGS
                        .with_borrow_mut(|queue| queue.enqueue(id, (cb.clone(), target_str)));
                    if let Some((cb, target_str)) = ready {
                        cb.cont(Some(&CefString::from(target_str.as_str())), 1);
                    }
                }
            } else {
                cb.cont(Some(&CefString::from(target_str.as_str())), 0);
            }
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else { return };
            let state = if item.is_complete() != 0 {
                DownloadState::Completed
            } else if item.is_canceled() != 0 {
                DownloadState::Canceled
            } else if item.is_interrupted() != 0 {
                DownloadState::Interrupted
            } else {
                DownloadState::InProgress
            };
            let mime_type = CefString::from(&item.mime_type()).to_string();
            let final_url = CefString::from(&item.url()).to_string();
            let error = (state == DownloadState::Interrupted)
                .then(|| interrupt_reason_text(item.interrupt_reason()))
                .flatten();
            let id = self.ids.borrow().get(&item.id()).copied();
            let Some(id) = id else {
                // A failed start_download (404/403/network error) skips on_before_download and
                // reports directly here as Interrupted or Canceled.
                if state != DownloadState::InProgress {
                    let original_url = CefString::from(&item.original_url()).to_string();
                    let norm_orig = normalize_download_url(if original_url.is_empty() {
                        &final_url
                    } else {
                        &original_url
                    });
                    let norm_final = normalize_download_url(&final_url);
                    let matched = {
                        let mut cdp = self.cdp.borrow_mut();
                        cdp.pending_url_downloads
                            .iter()
                            .position(|p| {
                                p.normalized_url == norm_orig || p.normalized_url == norm_final
                            })
                            .and_then(|pos| cdp.pending_url_downloads.remove(pos))
                    };
                    if let Some(pending) = matched {
                        let id = NEXT_DOWNLOAD.fetch_add(1, Ordering::Relaxed);
                        post(Event::Download(DownloadUpdate {
                            id,
                            state,
                            path: String::new(),
                            tab: self.tab,
                            received: item.received_bytes(),
                            total: item.total_bytes(),
                            paused: false,
                            callback: None,
                            mime_type,
                            url: final_url,
                            error: error.or_else(|| {
                                (state == DownloadState::Canceled).then(|| "Canceled".into())
                            }),
                            explicit_owner: Some(pending.owner),
                            request_id: Some(pending.request_id),
                        }));
                    }
                }
                return;
            };
            if state != DownloadState::InProgress {
                DIRECT_TARGETS.with_borrow_mut(|pending| pending.remove(&id));
                self.ids.borrow_mut().remove(&item.id());
            }
            let path = CefString::from(&item.full_path()).to_string();
            if state != DownloadState::InProgress {
                debug!("download {id} {state:?}: {path} (error={error:?})");
            }
            #[cfg(not(windows))]
            {
                let next_dialog = SAVE_DIALOGS.with_borrow_mut(|queue| {
                    queue.on_update(id, state != DownloadState::InProgress, !path.is_empty())
                });
                if let Some((cb, target_str)) = next_dialog {
                    cb.cont(Some(&CefString::from(target_str.as_str())), 1);
                    arm_pump(Instant::now());
                }
            }
            let active = state == DownloadState::InProgress;
            post(Event::Download(DownloadUpdate {
                id,
                state,
                path,
                tab: self.tab,
                received: item.received_bytes(),
                total: item.total_bytes(),
                paused: active && item.is_paused() != 0,
                callback: callback.filter(|_| active).cloned(),
                mime_type,
                url: final_url,
                error,
                explicit_owner: None,
                request_id: None,
            }));
        }
    }
}

/// The browser command a key press in a page asks for, and whether the key is held down.
fn shortcut_of(event: Option<&KeyEvent>) -> Option<(Shortcut, bool)> {
    let ev = event?;
    if ev.type_ != KeyEventType::RAWKEYDOWN {
        return None;
    }
    let ctrl = (ev.modifiers & EVENTFLAG_CONTROL_DOWN) != 0
        || (cfg!(target_os = "macos") && (ev.modifiers & EVENTFLAG_COMMAND_DOWN) != 0);
    let mods = Modifiers {
        ctrl,
        shift: (ev.modifiers & EVENTFLAG_SHIFT_DOWN) != 0,
        alt: (ev.modifiers & EVENTFLAG_ALT_DOWN) != 0,
    };
    let vk = ev.windows_key_code as u32;
    let shortcut = if BROWSER_FULLSCREEN.with(Cell::get) {
        shortcuts::from_virtual_key_in_fullscreen(vk, mods)
    } else {
        shortcuts::from_virtual_key(vk, mods)
    }?;
    Some((shortcut, (ev.modifiers & EVENTFLAG_IS_REPEAT) != 0))
}

fn run_shortcut(tab: TabId, shortcut: Shortcut, repeat: bool) {
    if !repeat || shortcut.repeats() {
        post_engine(tab, EngineEvent::Shortcut(shortcut));
    }
}

/// Before the page sees a key. The shortcuts the browser keeps for itself take it here; the
/// others are marked as shortcuts and go on to the page, and come back through
/// `handle_key_event` if the page leaves them alone, as in Chrome.
fn handle_pre_key_event(
    tab: TabId,
    event: Option<&KeyEvent>,
    is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
) -> ::std::os::raw::c_int {
    let Some((shortcut, repeat)) = shortcut_of(event) else {
        return 0;
    };
    if !shortcut.before_page() {
        if let Some(flag) = is_keyboard_shortcut {
            *flag = 1;
        }
        return 0;
    }
    run_shortcut(tab, shortcut, repeat);
    1
}

/// After the page had a key and did not use it (no `preventDefault`).
fn handle_key_event(tab: TabId, event: Option<&KeyEvent>) -> ::std::os::raw::c_int {
    match shortcut_of(event) {
        Some((shortcut, repeat)) if !shortcut.before_page() => {
            run_shortcut(tab, shortcut, repeat);
            1
        }
        _ => 0,
    }
}

#[cfg(target_os = "windows")]
wrap_keyboard_handler! {
    struct TachyonKeyboardHandler {
        tab: TabId,
    }

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::MSG>,
            is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            handle_pre_key_event(self.tab, event, is_keyboard_shortcut)
        }

        fn on_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::MSG>,
        ) -> ::std::os::raw::c_int {
            handle_key_event(self.tab, event)
        }
    }
}

#[cfg(target_os = "linux")]
wrap_keyboard_handler! {
    struct TachyonKeyboardHandler {
        tab: TabId,
    }

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::XEvent>,
            is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            handle_pre_key_event(self.tab, event, is_keyboard_shortcut)
        }

        fn on_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::XEvent>,
        ) -> ::std::os::raw::c_int {
            handle_key_event(self.tab, event)
        }
    }
}

#[cfg(target_os = "macos")]
wrap_keyboard_handler! {
    struct TachyonKeyboardHandler {
        tab: TabId,
    }

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: *mut u8,
            is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            handle_pre_key_event(self.tab, event, is_keyboard_shortcut)
        }

        fn on_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: *mut u8,
        ) -> ::std::os::raw::c_int {
            handle_key_event(self.tab, event)
        }
    }
}

wrap_find_handler! {
    struct TachyonFindHandler {
        tab: TabId,
    }

    impl FindHandler {
        fn on_find_result(
            &self,
            _browser: Option<&mut Browser>,
            _identifier: ::std::os::raw::c_int,
            count: ::std::os::raw::c_int,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: ::std::os::raw::c_int,
            _final_update: ::std::os::raw::c_int,
        ) {
            post_engine(
                self.tab,
                EngineEvent::FindResult {
                    count,
                    active: active_match_ordinal,
                },
            );
        }
    }
}

// Endpoint snapshots alone miss a frame that joined and left between them.
// Only track the renderers in a live CPU request. Overlapping requests have
// independent intervals. No frame IDs, URLs or history are kept at rest.
type WatchedClients = Arc<HashMap<u32, AtomicBool>>;
static WATCHES: Mutex<Vec<WatchedClients>> = Mutex::new(Vec::new());
static WATCHING: AtomicBool = AtomicBool::new(false);

pub struct FrameWatch(WatchedClients);

impl FrameWatch {
    pub fn start(clients: impl Iterator<Item = u32>) -> Self {
        let clients = Arc::new(clients.map(|id| (id, AtomicBool::new(false))).collect());
        let mut watches = WATCHES.lock().unwrap();
        watches.push(Arc::clone(&clients));
        WATCHING.store(true, Ordering::Release);
        Self(clients)
    }

    pub fn unchanged(&self, client: u32) -> bool {
        self.0
            .get(&client)
            .is_some_and(|changed| !changed.load(Ordering::Acquire))
    }
}

impl Drop for FrameWatch {
    fn drop(&mut self) {
        let mut watches = WATCHES.lock().unwrap();
        watches.retain(|w| !Arc::ptr_eq(w, &self.0));
        WATCHING.store(!watches.is_empty(), Ordering::Release);
    }
}

fn frame_changed(frame: Option<&mut Frame>) {
    if !WATCHING.load(Ordering::Acquire) {
        return;
    }
    let client = frame.and_then(|f| frame_client(&CefString::from(&f.identifier()).to_string()));
    for watch in WATCHES.lock().unwrap().iter() {
        if let Some(id) = client {
            if let Some(changed) = watch.get(&id) {
                changed.store(true, Ordering::Release);
            }
        } else {
            for changed in watch.values() {
                changed.store(true, Ordering::Release);
            }
        }
    }
}

wrap_frame_handler! {
    struct TachyonFrameHandler;
    impl FrameHandler {
        fn on_frame_created(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>) {
            frame_changed(frame);
        }
        fn on_frame_attached(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _reattached: i32) {
            frame_changed(frame);
        }
        fn on_frame_detached(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>) {
            frame_changed(frame);
        }
        fn on_frame_destroyed(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>) {
            frame_changed(frame);
        }
    }
}

/// One field per CEF handler, and the macro's constructor takes them all: past clippy's limit of
/// seven arguments, which the macro gives no place to allow except around it.
#[allow(clippy::too_many_arguments)]
mod client {
    use super::*;

    wrap_client! {
        pub(super) struct TachyonClient {
            tab: TabId,
            life_span: LifeSpanHandler,
            display: DisplayHandler,
            load: LoadHandler,
            request: RequestHandler,
            download: DownloadHandler,
            keyboard: KeyboardHandler,
            audio: AudioHandler,
            find: FindHandler,
            permissions: Option<PermissionHandler>,
        }

        impl Client {
            fn permission_handler(&self) -> Option<PermissionHandler> {
                self.permissions.clone()
            }
            fn frame_handler(&self) -> Option<FrameHandler> {
                Some(TachyonFrameHandler::new())
            }
            fn life_span_handler(&self) -> Option<LifeSpanHandler> {
                Some(self.life_span.clone())
            }
            fn display_handler(&self) -> Option<DisplayHandler> {
                Some(self.display.clone())
            }
            fn load_handler(&self) -> Option<LoadHandler> {
                Some(self.load.clone())
            }
            fn request_handler(&self) -> Option<RequestHandler> {
                Some(self.request.clone())
            }
            fn download_handler(&self) -> Option<DownloadHandler> {
                Some(self.download.clone())
            }
            fn audio_handler(&self) -> Option<AudioHandler> { Some(self.audio.clone()) }
            fn keyboard_handler(&self) -> Option<KeyboardHandler> {
                Some(self.keyboard.clone())
            }
            fn find_handler(&self) -> Option<FindHandler> {
                Some(self.find.clone())
            }
            fn on_process_message_received(
                &self,
                _browser: Option<&mut Browser>,
                _frame: Option<&mut Frame>,
                _source_process: ProcessId,
                message: Option<&mut ProcessMessage>,
            ) -> ::std::os::raw::c_int {
                let Some(message) = message else { return 0 };
                let name = CefString::from(&message.name()).to_string();
                let Some(args) = message.argument_list() else { return 0 };
                match name.as_str() {
                    page_process::AUTOFILL_EVENT_MSG => {
                        let frame_id = CefString::from(&args.string(0)).to_string();
                        let payload = CefString::from(&args.string(1)).to_string();
                        post_engine(self.tab, EngineEvent::AutofillEvent { frame_id, payload });
                        1
                    }
                    page_process::AUTOFILL_FILL_DONE_MSG => {
                        let req_id = CefString::from(&args.string(0))
                            .to_string()
                            .parse::<u64>()
                            .unwrap_or(0);
                        let payload = CefString::from(&args.string(1)).to_string();
                        post_engine(self.tab, EngineEvent::AutofillFillDone { req_id, payload });
                        1
                    }
                    page_process::AUTOFILL_RECT_RES_MSG => {
                        let seq = CefString::from(&args.string(0))
                            .to_string()
                            .parse::<u64>()
                            .unwrap_or(0);
                        let payload = CefString::from(&args.string(1)).to_string();
                        post_engine(self.tab, EngineEvent::AutofillFrameRect { seq, payload });
                        1
                    }
                    _ => 0,
                }
            }
        }
    }
}
use client::TachyonClient;

// CEF libcef/common/frame_util.cc MakeFrameIdentifier: hex child ID,
// a dash and the 128-bit local frame token. Fail closed if that format changes.
fn frame_client(id: &str) -> Option<u32> {
    let (client, token) = id.split_once('-')?;
    if token.len() != 32
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
        || !client.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    u32::from_str_radix(client, 16).ok().filter(|&id| id > 0)
}

/// One per live tab or docked DevTools pane.
pub struct WebView {
    browser: Browser,
    decoder: RefCell<Option<Rc<pdf::Decoder>>>,
    cdp: Rc<RefCell<CdpState>>,
    _cdp_reg: Option<Registration>,
    bounds: Cell<Bounds>,
    visibility: Cell<Option<PageVisibility>>,
    look: Cell<Look>,
}

/// What a page is asked to look like.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    pub dark: bool,
    pub reduced_motion: bool,
}

impl Drop for WebView {
    fn drop(&mut self) {
        cert_error::cancel_nav(&self.cdp);
        self.cdp.borrow().shared.close_auth();
        self.close_pdf_decoder(None);
        self._cdp_reg = None;
        let mut state = self.cdp.borrow_mut();
        state.unresponsive.clear();
        if state.closing {
            drop(state);
            fail_pending(&self.cdp, "Browser view closed before responding");
            return;
        }
        state.closing = true;
        drop(state);
        permissions::cancel(&self.cdp);
        fail_pending(&self.cdp, "Browser view closed before responding");
        if let Some(host) = self.browser.host() {
            host.close_browser(1);
            arm_pump(Instant::now());
        }
    }
}

/// Starts creating an Alloy-style CEF child browser inside `parent`. `hold_steps_hz` is how often
/// pages are drawn while their stepped animations are held, or 0.
#[allow(clippy::too_many_arguments)]
pub fn create_view(
    initial_url: &str,
    parent: NativeWindow,
    bounds: Bounds,
    profile: Profile,
    tab: TabId,
    is_agent: bool,
    hold_steps_hz: u32,
    rest_unseen: bool,
    blocklist: Option<Arc<Blocklist>>,
    blocks: Arc<TabBlocks>,
    done: impl FnOnce(Result<WebView, String>) + 'static,
) -> Result<(), String> {
    let cdp = Rc::new(RefCell::new(CdpState::new(tab, parent)));
    let shared = {
        let mut state = cdp.borrow_mut();
        state.is_agent = is_agent;
        state.agent_auto_download = is_agent;
        state.unresponsive.set_agent(is_agent);
        if !is_agent && tab != 0 && initial_url.starts_with("https://") {
            state.cert_nav_url = Some(initial_url.to_string());
        }
        state.shared.clone()
    };
    if tab == 0 || is_agent {
        shared.close_auth();
    }
    let on_created: CreatedCb = Rc::new(RefCell::new(Some(Box::new(done))));

    let blocker = blocklist
        .clone()
        .map(|list| AdblockResourceHandler::new(tab, list, blocks.clone()));
    let mut client = TachyonClient::new(
        tab,
        TachyonLifeSpanHandler::new(tab, cdp.clone(), on_created),
        TachyonDisplayHandler::new(tab, cdp.clone()),
        TachyonLoadHandler::new(tab, cdp.clone()),
        TachyonRequestHandler::new(tab, shared.clone(), cdp.clone(), blocker, blocklist, blocks),
        TachyonDownloadHandler::new(tab, cdp.clone(), Rc::default()),
        TachyonKeyboardHandler::new(tab),
        audio::TabAudio::new(shared),
        TachyonFindHandler::new(tab),
        (tab != 0).then(|| permissions::handler(cdp.clone())),
    );

    let rect = bounds.to_cef_rect();
    let window_info = WindowInfo {
        runtime_style: RuntimeStyle::ALLOY,
        ..Default::default()
    }
    .set_as_child(parent.as_cef_handle(), &rect);

    let settings = BrowserSettings {
        background_color: 0xFF111317,
        ..Default::default()
    };

    // Tells the tab's page processes which scripts its pages get.
    let mut extra = (tab != 0).then(dictionary_value_create).flatten();
    if let Some(extra) = &extra {
        extra.set_bool(
            Some(&CefString::from(page_process::TAB_KEY)),
            i32::from(matches!(profile, Profile::Private)),
        );
        extra.set_int(
            Some(&CefString::from(page_process::STEPS_KEY)),
            hold_steps_hz as i32,
        );
        extra.set_bool(
            Some(&CefString::from(page_process::UNSEEN_KEY)),
            i32::from(rest_unseen),
        );
    }
    let mut context = profile.context()?;
    let url = CefString::from(initial_url);
    let ok = browser_host_create_browser(
        Some(&window_info),
        Some(&mut client),
        Some(&url),
        Some(&settings),
        extra.as_mut(),
        context.as_mut(),
    );
    if ok == 0 {
        return Err("browser_host_create_browser returned false".into());
    }
    BROWSERS.with_borrow_mut(|views| views.push(cdp));
    sync_pump_keep_alive();
    schedule_pump(0);
    Ok(())
}

/// Converts a zoom factor (1.0 = 100%, 1.2 = 120%) to CEF's logarithmic zoom level.
pub fn factor_to_zoom_level(factor: f64) -> f64 {
    if factor <= 0.0 {
        0.0
    } else {
        factor.ln() / 1.2_f64.ln()
    }
}

/// Converts CEF's logarithmic zoom level back to a linear zoom factor (1.0 = 100%).
pub fn zoom_level_to_factor(level: f64) -> f64 {
    1.2_f64.powf(level)
}

fn restore_speaker_mute(host: &BrowserHost) {
    if host.is_audio_muted() == 0 {
        host.set_audio_muted(1);
        if host.is_audio_muted() == 0 {
            log!("Chromium did not restore speaker mute after navigation");
        }
    }
}

impl WebView {
    pub fn host(&self) -> Option<BrowserHost> {
        self.browser.host()
    }

    pub fn add_startup_script(&self, script: &str) {
        if let Some(host) = self.browser.host() {
            send_cdp(&host, &self.cdp, "Page.enable", serde_json::json!({}), None);
            send_cdp(
                &host,
                &self.cdp,
                "Page.addScriptToEvaluateOnNewDocument",
                serde_json::json!({ "source": script }),
                None,
            );
        }
    }

    pub fn apply_page_hooks(&self, css: Option<&str>) {
        // OnAfterCreated runs before the first renderer has a JS context.
        // Register with the committed document, including renderer swaps.
        if let Some(host) = self.browser.host() {
            // Recheck after the other navigation observers and at load finish.
            // A site setting may have changed since the synchronous callback.
            if self.cdp.borrow().speaker_muted {
                restore_speaker_mute(&host);
            }
            // The startup script runs in each new document, but a renderer swap
            // can discard its Runtime binding. Rebind in the same isolated
            // world as the listeners, never in the page's own context.
            send_cdp(
                &host,
                &self.cdp,
                "Runtime.addBinding",
                serde_json::json!({"name":"__tachyonInteraction","executionContextName":INPUT_WORLD}),
                Some(Box::new(|result| {
                    if let Err(e) = result {
                        log!("Could not watch page input: {e}");
                    }
                })),
            );
            for name in ["__tachyonUnsaved", "__tachyonAudible", NOTIFY_BINDING] {
                send_cdp(
                    &host,
                    &self.cdp,
                    "Runtime.addBinding",
                    serde_json::json!({ "name": name }),
                    Some(Box::new(move |result| {
                        if let Err(e) = result {
                            log!("Could not watch page state ({name}): {e}");
                        }
                    })),
                );
            }
        }
        if let Some(frame) = self.browser.main_frame() {
            frame.execute_java_script(Some(&CefString::from(RESIDENCY_SCRIPT)), None, 0);
            if let Some(script) = css {
                frame.execute_java_script(Some(&CefString::from(script)), None, 0);
            }
        }
    }

    /// Gives the page process of this tab's page the user's current notification answers, for the
    /// pages it starts next.
    pub fn send_notify_answers(&self) {
        if let Some(frame) = self.browser.main_frame() {
            NOTIFY_ANSWERS.with_borrow(|[ordinary, private]| {
                page_process::send_message(
                    &frame,
                    ProcessId::RENDERER,
                    page_process::ANSWERS_MESSAGE,
                    &[ordinary, private],
                );
            });
        }
    }

    /// Runs one of `notifications`' page script calls in the page's top frame, without waiting
    /// for it. A frozen page runs it when it wakes.
    pub fn tell_page(&self, script: &str) {
        if let Some(frame) = self.browser.main_frame() {
            frame.execute_java_script(Some(&CefString::from(script)), None, 0);
        }
    }

    pub fn client_bounds(&self) -> Bounds {
        self.bounds.get()
    }

    /// Sends an autofill fill payload to the live frames in this tab that `to` names. Returns how
    /// many frames were messaged.
    pub fn send_autofill_fill(
        &self,
        payload: &str,
        to: FillFrames<'_>,
        req_id: Option<u64>,
    ) -> usize {
        let top = self.url().unwrap_or_default();
        let mut list = CefStringList::new();
        self.browser.frame_identifiers(Some(&mut list));
        let req_str = req_id.map(|id| id.to_string()).unwrap_or_default();
        let send = |frame: &Frame| {
            page_process::send_message(
                frame,
                ProcessId::RENDERER,
                page_process::AUTOFILL_FILL_MSG,
                &[payload, &req_str],
            )
        };
        let mut sent = 0usize;
        for id in string_list(&mut list).flatten() {
            let Some(frame) = self
                .browser
                .frame_by_identifier(Some(&CefString::from(id.as_str())))
            else {
                continue;
            };
            if frame.is_valid() == 0
                || !to.accepts(&id, || CefString::from(&frame.url()).to_string(), &top)
            {
                continue;
            }
            sent += usize::from(send(&frame));
        }
        if to.fallback_to_main(sent) {
            sent = usize::from(self.browser.main_frame().is_some_and(|frame| send(&frame)));
        }
        if sent > 0 {
            arm_pump(Instant::now());
        }
        sent
    }

    /// The address of one live frame, from the browser rather than from the page's own word.
    pub fn frame_url(&self, frame_id: &str) -> Option<String> {
        let frame = self
            .browser
            .frame_by_identifier(Some(&CefString::from(frame_id)))?;
        let url = CefString::from(&frame.url()).to_string();
        (!url.is_empty()).then_some(url)
    }

    /// Tells a frame (or the main frame when `frame_id` is empty) whether Tachyon's autofill
    /// dropdown popup is open so it intercepts ArrowUp/ArrowDown/Enter/Escape cleanly.
    pub fn send_autofill_popup(&self, frame_id: &str, open: bool) {
        let frame = if frame_id.is_empty() {
            self.browser.main_frame()
        } else {
            self.browser
                .frame_by_identifier(Some(&CefString::from(frame_id)))
                .or_else(|| self.browser.main_frame())
        };
        let Some(frame) = frame else { return };
        if page_process::send_message(
            &frame,
            ProcessId::RENDERER,
            page_process::AUTOFILL_POPUP_MSG,
            &[if open { "1" } else { "0" }],
        ) {
            arm_pump(Instant::now());
        }
    }

    /// Asks the main frame for `document.activeElement.getBoundingClientRect()`, used to locate a
    /// cross-origin iframe inside the viewport when positioning the autofill dropdown.
    pub fn request_main_frame_active_rect(&self, seq: u64) {
        let Some(frame) = self.browser.main_frame() else {
            return;
        };
        if page_process::send_message(
            &frame,
            ProcessId::RENDERER,
            page_process::AUTOFILL_RECT_REQ_MSG,
            &[&seq.to_string()],
        ) {
            arm_pump(Instant::now());
        }
    }

    /// The main frame's address, or None before anything was committed there.
    pub fn url(&self) -> Option<String> {
        let frame = self.browser.main_frame()?;
        let url = CefString::from(&frame.url()).to_string();
        (!url.is_empty()).then_some(url)
    }

    pub(crate) fn auth_prompt(&self) -> Option<auth::Challenge> {
        self.cdp.borrow().shared.auth()?.current()
    }

    pub(crate) fn answer_auth(&self, id: i32, credentials: Option<(String, String)>) {
        if let Some(auth) = self.cdp.borrow().shared.auth() {
            auth.answer(id, credentials);
        }
    }

    fn cancel_auth(&self) {
        let state = self.cdp.borrow();
        state.shared.cancel_auth(state.tab);
    }

    pub fn navigate(&self, url: &str) -> bool {
        cert_error::cancel_nav(&self.cdp);
        self.cancel_auth();
        let (tab, event) = {
            let mut state = self.cdp.borrow_mut();
            state.invalidate_pending_nav();
            (state.tab, state.unresponsive.on_responsive())
        };
        if let Some(event) = event {
            post_engine(tab, event);
        }
        if let Some(frame) = self.browser.main_frame() {
            frame.load_url(Some(&CefString::from(url)));
            arm_pump(Instant::now());
            true
        } else {
            log!("Cannot navigate: CEF has no main frame");
            false
        }
    }

    /// Runs on the app queue after CEF has completed the failed load.
    pub fn retry_navigation(&self, ticket: u64) -> RetryOutcome {
        let Some(url) = self.cdp.borrow_mut().consume_retry(ticket) else {
            return RetryOutcome::Superseded;
        };
        if let Some(frame) = self.browser.main_frame() {
            frame.load_url(Some(&CefString::from(url.as_str())));
            arm_pump(Instant::now());
            RetryOutcome::Started
        } else {
            self.cdp.borrow_mut().invalidate_pending_nav();
            RetryOutcome::NoFrame
        }
    }

    pub fn cancel_retry(&self) {
        let mut state = self.cdp.borrow_mut();
        if let Some(event) = state.cancel_retry() {
            post_engine(state.tab, event);
        }
    }

    pub fn go_back(&self) {
        cert_error::cancel_nav(&self.cdp);
        self.cdp.borrow_mut().invalidate_pending_nav();
        self.browser.go_back();
        arm_pump(Instant::now());
    }

    pub fn go_forward(&self) {
        cert_error::cancel_nav(&self.cdp);
        self.cdp.borrow_mut().invalidate_pending_nav();
        self.browser.go_forward();
        arm_pump(Instant::now());
    }

    pub fn reload(&self) {
        cert_error::cancel_nav(&self.cdp);
        self.cdp.borrow_mut().invalidate_pending_nav();
        self.browser.reload();
        arm_pump(Instant::now());
    }

    /// Reloads the page and everything on it from the network, past the cache.
    pub fn reload_ignore_cache(&self) {
        cert_error::cancel_nav(&self.cdp);
        self.cdp.borrow_mut().invalidate_pending_nav();
        self.browser.reload_ignore_cache();
        arm_pump(Instant::now());
    }

    /// Finds `text` in the page and selects a match: the first one for a new search, else the
    /// next one (or previous, `forward` false) after the selected one.
    pub fn find(&self, text: &str, forward: bool, next: bool) {
        if let Some(host) = self.browser.host() {
            host.find(Some(&CefString::from(text)), forward.into(), 0, next.into());
            arm_pump(Instant::now());
        }
    }

    /// Ends find in page; `clear` drops the selected match too, else it stays selected.
    pub fn stop_finding(&self, clear: bool) {
        if let Some(host) = self.browser.host() {
            host.stop_finding(clear.into());
            arm_pump(Instant::now());
        }
    }

    /// The system print dialog for the page.
    pub fn print(&self) {
        if let Some(host) = self.browser.host() {
            host.print();
            arm_pump(Instant::now());
        }
    }

    /// Downloads `url` (for Save page) using the user's download preference.
    pub fn download(&self, url: &str) {
        if let Some(host) = self.browser.host() {
            host.start_download(Some(&CefString::from(url)));
            arm_pump(Instant::now());
        }
    }

    /// Controls whether page-triggered downloads on this view save directly without prompting.
    /// Turning this off also clears any armed agent download paths on the view.
    pub fn set_agent_auto_download(&self, enabled: bool) {
        let mut state = self.cdp.borrow_mut();
        state.agent_auto_download = enabled;
        if !enabled {
            state.tab_download_dir = None;
            state.next_download_target = None;
        }
    }

    /// Syncs the tab's armed agent download paths (`save_to` one-shot and `save_dir` sticky).
    pub fn set_download_targets(
        &self,
        save_to: Option<(PathBuf, bool)>,
        save_dir: Option<(PathBuf, bool)>,
    ) {
        let mut state = self.cdp.borrow_mut();
        state.next_download_target = save_to;
        state.tab_download_dir = save_dir;
    }

    /// Starts an explicit agent download through this tab's profile without prompting.
    pub fn start_agent_download(
        &self,
        request_id: u64,
        url: &str,
        owner: String,
        target: DownloadTarget,
        overwrite: bool,
    ) -> Result<(), String> {
        let Some(host) = self.browser.host() else {
            return Err("Tab is not ready".into());
        };
        let normalized_url = normalize_download_url(url);
        self.cdp
            .borrow_mut()
            .pending_url_downloads
            .push_back(PendingUrlDownload {
                request_id,
                normalized_url,
                owner,
                target,
                overwrite,
            });
        host.start_download(Some(&CefString::from(url)));
        arm_pump(Instant::now());
        Ok(())
    }

    /// Removes a pending `start_agent_download` waiter that never triggered CEF callbacks.
    pub fn cancel_pending_url_download(&self, request_id: u64) {
        self.cdp
            .borrow_mut()
            .pending_url_downloads
            .retain(|p| p.request_id != request_id);
    }

    pub fn stop(&self) {
        cert_error::cancel_nav(&self.cdp);
        self.cancel_auth();
        self.cancel_retry();
        self.browser.stop_load();
        arm_pump(Instant::now());
    }

    pub fn set_bounds(&self, bounds: Bounds) {
        if self.bounds.replace(bounds) != bounds
            && self.visibility.get() == Some(PageVisibility::Shown)
        {
            if let Some(host) = self.browser.host() {
                win::position_child_window(host.window_handle(), bounds, PageVisibility::Shown);
                arm_pump(Instant::now());
            }
        }
    }

    pub fn clear_status(&self) {
        if let Some(status) = &mut self.cdp.borrow_mut().status {
            *status = String::new();
        }
    }

    pub fn set_visibility(&self, visibility: PageVisibility) {
        if self.visibility.replace(Some(visibility)) != Some(visibility) {
            self.cdp.borrow_mut().status = (visibility == PageVisibility::Shown).then(String::new);
            if let Some(host) = self.browser.host() {
                win::position_child_window(host.window_handle(), self.bounds.get(), visibility);
                arm_pump(Instant::now());
            }
        }
    }

    /// Moves the page into another browser window, live: nothing reloads.
    pub fn set_parent(&self, window: NativeWindow) -> Result<(), String> {
        if self.cdp.borrow().parent == window {
            return Ok(());
        }
        let host = self.host().ok_or("The Chromium view has already closed")?;
        win::reparent_child(host.window_handle(), window)?;
        self.cdp.borrow_mut().parent = window;
        host.notify_move_or_resize_started();
        arm_pump(Instant::now());
        Ok(())
    }

    pub fn focus(&self) {
        if let Some(host) = self.browser.host() {
            host.set_focus(1);
            arm_pump(Instant::now());
        }
    }

    pub fn try_suspend(&self, tab: TabId) {
        let Some(host) = self.browser.host() else {
            post_engine(tab, EngineEvent::SuspendFinished(false));
            return;
        };
        send_cdp(
            &host,
            &self.cdp,
            "Page.setWebLifecycleState",
            serde_json::json!({ "state": "frozen" }),
            Some(Box::new(move |result| {
                if let Err(e) = &result {
                    debug!("tab {tab}: freeze failed: {e}");
                }
                post_engine(tab, EngineEvent::SuspendFinished(result.is_ok()));
            })),
        );
    }

    pub fn resume(&self, tab: TabId, cause: Option<ResumeCause>) {
        if let Some(host) = self.browser.host() {
            send_cdp(
                &host,
                &self.cdp,
                "Page.setWebLifecycleState",
                serde_json::json!({ "state": "active" }),
                Some(Box::new(move |result| {
                    if let Err(e) = result {
                        log!("CEF could not resume a page: {e}");
                    } else if let Some(cause) = cause {
                        let unix_ms = crate::storage::unix_time().as_millis() as u64;
                        post_engine(tab, EngineEvent::Resumed(Resume { unix_ms, cause }));
                    }
                })),
            );
        }
    }

    pub fn trim_memory(&self) {
        if let Some(host) = self.browser.host() {
            send_cdp(
                &host,
                &self.cdp,
                // A forced purge destroys the execution context and all live state.
                // Collect unreachable objects only, including after minimize.
                "HeapProfiler.collectGarbage",
                serde_json::json!({}),
                None,
            );
        }
    }

    pub fn zoom(&self) -> f64 {
        self.browser
            .host()
            .map_or(1.0, |h| zoom_level_to_factor(h.zoom_level()))
    }

    pub fn set_zoom(&self, factor: f64) {
        if let Some(host) = self.browser.host() {
            host.set_zoom_level(factor_to_zoom_level(factor));
            arm_pump(Instant::now());
        }
    }

    pub fn observe_dialogs(&self) {
        if let Some(host) = self.host() {
            send_cdp(&host, &self.cdp, "Page.enable", serde_json::json!({}), None);
        }
    }

    pub fn document(&self) -> u64 {
        self.cdp.borrow().document
    }

    pub fn dialog(&self) -> Option<serde_json::Value> {
        self.cdp.borrow().dialog.clone()
    }

    /// Chromium reports a native drag from now on instead of starting the system's own.
    pub fn start_drag(
        &self,
        token: String,
        done: impl FnOnce(Result<serde_json::Value, String>) + 'static,
    ) -> Option<i32> {
        // Request workers serialize drags. A late UI callback after a timeout
        // must never replace a different owner's pending release.
        if !self.cdp.borrow_mut().begin_drag(token) {
            done(Err("The previous drag is still being released.".into()));
            return None;
        }
        self.agent_cdp(
            "Input.setInterceptDrags",
            serde_json::json!({"enabled":true}),
            done,
        )
    }

    pub fn drag_data(&self) -> Option<serde_json::Value> {
        self.cdp.borrow().drag.clone()
    }

    /// Releases a held button away from page content, then hands drags back to the page. The order
    /// matters: a busy page could otherwise start a system drag from an earlier move.
    pub fn end_drag(
        &self,
        token: &str,
        held: Option<(f64, f64)>,
        done: impl FnOnce(Result<serde_json::Value, String>) + 'static,
    ) {
        let stale = self.cdp.borrow_mut().finish_drag(token);
        let Some(stale) = stale else {
            return done(Ok(serde_json::Value::Null));
        };
        if !stale {
            let code = format!(
                "(() => {{const d=window[Symbol.for('tachyon.drag.v1')]; if(d?.token==={}) d.off()}})()",
                serde_json::json!(token)
            );
            self.execute_script(&code, |_| {});
        }
        let Some(data) = self.cdp.borrow_mut().drag.take() else {
            return done(Ok(serde_json::Value::Null));
        };
        let off = serde_json::json!({"enabled":false});
        if held.is_none() {
            self.agent_cdp("Input.setInterceptDrags", off, done);
            return;
        }
        // Cancellation needs no source content or page coordinates, even if a
        // navigation commits between the last browser check and dispatch.
        let (x, y) = (-1.0, -1.0);
        let data = if data.is_null() {
            data
        } else {
            serde_json::json!({"items":[],"dragOperationsMask":0})
        };
        let (method, params) = if data.is_null() {
            (
                "Input.dispatchMouseEvent",
                serde_json::json!({"type":"mouseReleased","x":x,"y":y,"button":"left","buttons":0,"clickCount":1}),
            )
        } else {
            (
                "Input.dispatchDragEvent",
                serde_json::json!({"type":"dragCancel","x":x,"y":y,"data":data}),
            )
        };
        let host = self.host();
        let state = Rc::downgrade(&self.cdp);
        self.agent_cdp(method, params, move |released| {
            if let (Some(host), Some(state)) = (host, state.upgrade()) {
                // A drag that began meanwhile still needs its own handover.
                let idle = {
                    let state = state.borrow();
                    !state.closing && state.drag.is_none()
                };
                if idle {
                    let finish = move |off: Result<String, String>| {
                        done(match (released, off) {
                            (Ok(_), Err(e)) => Err(format!(
                                "Drags in this tab may not start until it reloads: {e}"
                            )),
                            (released, _) => released,
                        });
                    };
                    send_cdp(
                        &host,
                        &state,
                        "Input.setInterceptDrags",
                        off,
                        Some(Box::new(finish)),
                    );
                    return;
                }
            }
            done(released);
        });
    }

    pub fn events(&self, enabled: Option<bool>, clear: bool) -> serde_json::Value {
        let mut state = self.cdp.borrow_mut();
        let result = serde_json::json!({"events":state.events, "enabled":enabled.unwrap_or(state.events.is_some())});
        if enabled == Some(false) {
            state.events = None;
        } else if enabled == Some(true) || (clear && state.events.is_some()) {
            state.events = Some(Default::default());
        }
        result
    }

    pub fn cancel_cdp(&self, id: i32) -> bool {
        cancel_cdp_in(&self.cdp, id)
    }

    pub fn agent_cdp(
        &self,
        method: &str,
        params: serde_json::Value,
        done: impl FnOnce(Result<serde_json::Value, String>) + 'static,
    ) -> Option<i32> {
        if self.cdp.borrow().stale_drag(method) {
            done(Err("Drag cancelled because a frame navigated.".into()));
            return None;
        }
        if method == "Page.stopLoading" {
            self.cancel_retry();
        } else if matches!(method, "Page.navigateToHistoryEntry" | "Page.reload")
            || (method == "Page.navigate" && params.get("frameId").is_none())
        {
            self.cdp.borrow_mut().invalidate_pending_nav();
        }
        let Some(host) = self.host() else {
            done(Err("Browser host unavailable".into()));
            return None;
        };
        let lease = AgentPumpLease::acquire();
        let input = method.starts_with("Input.dispatch") || method == "Input.insertText";
        // CDP input has no document parameter. A navigation while the final
        // input is outstanding makes its delivery uncertain even on success.
        let drop_document = if (method == "Input.dispatchDragEvent" && params["type"] == "drop")
            || (method == "Input.dispatchMouseEvent" && params["type"] == "mouseReleased")
        {
            self.cdp
                .borrow()
                .drag_document
                .map(|id| (Rc::downgrade(&self.cdp), id))
        } else {
            None
        };
        let tab = self.cdp.borrow().tab;
        send_cdp(
            &host,
            &self.cdp,
            method,
            params,
            Some(Box::new(move |result| {
                drop(lease);
                if input && result.is_ok() {
                    post_engine(tab, EngineEvent::AgentInput);
                    if let Some((view, document)) = drop_document {
                        if view
                            .upgrade()
                            .is_none_or(|v| v.borrow().document != document)
                        {
                            return done(Err(
                                "A frame navigated during the drop. Delivery is uncertain.".into(),
                            ));
                        }
                    }
                }
                done(result.and_then(cdp_json::parse));
            })),
        )
    }

    pub fn evaluate_frame(
        &self,
        session: &str,
        params: serde_json::Value,
        done: impl FnOnce(Result<serde_json::Value, String>) + 'static,
    ) {
        let Some(host) = self.host() else {
            return done(Err("Browser host unavailable".into()));
        };
        // Only a live decoder can end a frame request that never answers.
        if !self
            .decoder
            .borrow()
            .as_ref()
            .is_some_and(|d| d.accepts(session))
        {
            return done(Err("PDF decoder closed".into()));
        }
        if self.cdp.borrow().pdf_call.is_some() {
            return done(Err("A PDF request is already running on this tab".into()));
        }
        // Store the registration under -id so the main observer, which sees
        // the same wire id but no session, cannot consume this callback.
        let id = NEXT_CDP_ID.fetch_add(1, Ordering::Relaxed);
        let mut observer = FrameObserver::new(Rc::downgrade(&self.cdp), id, session.to_owned());
        let Some(registration) = host.add_dev_tools_message_observer(Some(&mut observer)) else {
            return done(Err("Could not observe the PDF frame".into()));
        };
        let lease = AgentPumpLease::acquire();
        track_frame_call(&self.cdp, id, session, registration, move |result| {
            drop(lease);
            done(result.and_then(cdp_json::parse))
        });
        let mut message =
            serde_json::json!({"id":id, "sessionId":session, "method":"Runtime.evaluate"});
        message["params"] = params;
        let message = message.to_string();
        if host.send_dev_tools_message(Some(message.as_bytes())) == 0 {
            let cb = self.cdp.borrow_mut().pending.remove(&-id);
            if let Some(cb) = cb {
                cb(Err("Cannot reach the PDF frame".into()));
            }
        } else {
            arm_pump(Instant::now());
        }
    }

    pub fn cancel_capture(&self) {
        let session = self.cdp.borrow().pdf_call.as_ref().map(|(_, s)| s.clone());
        self.close_pdf_decoder(None);
        if let (Some(session), Some(host)) = (session, self.host()) {
            let message = serde_json::json!({
                "id":NEXT_CDP_ID.fetch_add(1, Ordering::Relaxed),
                "sessionId":session, "method":"Runtime.evaluate",
                "params":{"expression":"window[Symbol.for('tachyon.pdf.v1')]?.()"}
            })
            .to_string();
            host.send_dev_tools_message(Some(message.as_bytes()));
            arm_pump(Instant::now());
        }
        self.cancel_native_audio();
        self.execute_script("window[Symbol.for('tachyon.media.v1')]?.finish()", |_| {});
    }

    pub fn cancel_native_audio(&self) {
        if let Ok(mut tap) = self.cdp.borrow().shared.audio.lock() {
            tap.cancel();
        }
    }

    pub fn cancel_audio_token(&self, token: &str) {
        if let Ok(mut tap) = self.cdp.borrow().shared.audio.lock() {
            tap.cancel_owned(token);
        }
        let code = format!(
            "({})({})",
            include_str!("mcp/agent/audio-release.js"),
            serde_json::json!(token)
        );
        self.execute_script(&code, |_| {});
    }

    pub fn audio_clip(
        &self,
        token: &str,
        max_seconds: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let cdp = self.cdp.borrow();
        let mut tap = cdp
            .shared
            .audio
            .lock()
            .map_err(|_| "Audio capture unavailable")?;
        if let Some(secs) = max_seconds {
            return tap.start(token, secs).map(|on| serde_json::json!(on));
        }
        let (samples, dropped_samples) = tap.finish(token)?;
        drop(tap);
        let pcm: Vec<_> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
        Ok(serde_json::json!({
            "pcm": base64::engine::general_purpose::STANDARD.encode(pcm),
            "dropped_samples": dropped_samples,
        }))
    }

    pub fn speaker_muted(&self) -> Option<bool> {
        self.host().map(|host| host.is_audio_muted() != 0)
    }

    pub fn set_muted(&self, muted: bool, agent: bool) -> Result<(), String> {
        let host = self.host().ok_or("Browser host unavailable")?;
        host.set_audio_muted(i32::from(muted));
        if (host.is_audio_muted() != 0) != muted {
            return Err("Chromium did not confirm the speaker mute state".into());
        }
        // A normal mute on a personal tab must not attach a loopback.
        let mut state = self.cdp.borrow_mut();
        state
            .shared
            .audio
            .lock()
            .map_err(|_| "Audio capture unavailable")?
            .set_muted(muted && agent);
        state.speaker_muted = muted;
        arm_pump(Instant::now());
        Ok(())
    }

    /// Evaluates JavaScript in the page via in-process CDP and returns its JSON-encoded value.
    pub fn execute_script(
        &self,
        script: &str,
        done: impl FnOnce(Result<String, String>) + 'static,
    ) {
        let Some(host) = self.browser.host() else {
            done(Err("Browser host unavailable".into()));
            return;
        };
        send_cdp(
            &host,
            &self.cdp,
            "Runtime.evaluate",
            serde_json::json!({
                "expression": script,
                "returnByValue": true,
            }),
            Some(Box::new(move |res| {
                done(res.and_then(|body| {
                    let parsed: serde_json::Value = serde_json::from_str(&body)
                        .map_err(|e| format!("Invalid CDP JSON: {e}"))?;
                    if let Some(exc) = parsed.get("exceptionDetails") {
                        let text = exc
                            .get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("JavaScript exception");
                        return Err(text.to_string());
                    }
                    let val = parsed
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    Ok(val.to_string())
                }));
            })),
        );
    }

    /// Captures the page as a PNG via in-process CDP `Page.captureScreenshot`.
    pub fn capture_png(&self, done: impl FnOnce(Result<Vec<u8>, String>) + 'static) {
        let Some(host) = self.browser.host() else {
            done(Err("Browser host unavailable".into()));
            return;
        };
        send_cdp(
            &host,
            &self.cdp,
            "Page.captureScreenshot",
            serde_json::json!({ "format": "png" }),
            Some(Box::new(move |res| {
                done(res.and_then(|body| {
                    let parsed: serde_json::Value = serde_json::from_str(&body)
                        .map_err(|e| format!("Invalid CDP JSON: {e}"))?;
                    let b64 = parsed
                        .get("data")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Screenshot response missing data".to_string())?;
                    base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| format!("Screenshot base64 decode failed: {e}"))
                }));
            })),
        );
    }

    pub fn inspector_url(&self, port: u16, done: impl FnOnce(Result<String, String>) + 'static) {
        let Some(host) = self.browser.host() else {
            done(Err("Browser host unavailable".into()));
            return;
        };
        send_cdp(
            &host,
            &self.cdp,
            "Target.getTargetInfo",
            serde_json::json!({}),
            Some(Box::new(move |result| {
                done(result.and_then(|body| {
                    devtools::frontend_url(port, &body)
                        .ok_or_else(|| "No inspectable page target".into())
                }));
            })),
        );
    }

    /// Opens CEF's standalone DevTools window as fallback when docked DevTools isn't used.
    pub fn open_devtools_window(&self) {
        if let Some(host) = self.browser.host() {
            let window_info = WindowInfo {
                runtime_style: RuntimeStyle::ALLOY,
                ..Default::default()
            };
            #[cfg(target_os = "windows")]
            let window_info = window_info.set_as_popup(Default::default(), "Tachyon DevTools");
            let settings = BrowserSettings::default();
            host.show_dev_tools(Some(&window_info), None, Some(&settings), None);
            arm_pump(Instant::now());
        }
    }

    /// Asks the page for its dark look, and for its look with less motion. What is off is left to
    /// the system's own preference.
    pub fn set_look(&self, look: Look) {
        if self.look.replace(look) == look {
            return;
        }
        if let Some(host) = self.browser.host() {
            let features: Vec<_> = [
                (look.dark, "prefers-color-scheme", "dark"),
                (look.reduced_motion, "prefers-reduced-motion", "reduce"),
            ]
            .into_iter()
            .filter(|(on, ..)| *on)
            .map(|(_, name, value)| serde_json::json!({ "name": name, "value": value }))
            .collect();
            send_cdp(
                &host,
                &self.cdp,
                "Emulation.setEmulatedMedia",
                serde_json::json!({ "features": features }),
                None,
            );
        }
    }

    pub fn set_agent(&self, agent: bool) {
        let (tab, cleared, closed_auth) = {
            let mut state = self.cdp.borrow_mut();
            let closed_auth = if agent {
                let had_auth = state.shared.auth().is_some();
                state.shared.close_auth();
                had_auth
            } else {
                false
            };
            (state.tab, state.unresponsive.set_agent(agent), closed_auth)
        };
        if cleared {
            post_engine(tab, EngineEvent::PageUnresponsive(false));
        }
        if closed_auth {
            post_engine(tab, EngineEvent::AuthChanged);
        }
        if agent {
            permissions::cancel(&self.cdp);
        }
        cert_error::set_agent(&self.cdp, agent);
    }

    pub fn answer_unresponsive(&self, terminate: bool) -> bool {
        let callback = self.cdp.borrow_mut().unresponsive.take();
        let Some(callback) = callback else {
            return false;
        };
        if terminate {
            callback.terminate();
        } else {
            callback.wait();
        }
        arm_pump(Instant::now());
        true
    }

    pub fn set_page_log(&self, on: bool) {
        self.cdp.borrow_mut().page_log = on;
        if let Some(host) = self.browser.host() {
            for domain in ["Runtime", "Log"] {
                let method = format!("{domain}.{}", if on { "enable" } else { "disable" });
                send_cdp(&host, &self.cdp, &method, serde_json::json!({}), None);
            }
        }
    }

    /// Browser-side CEF metadata only. An out-of-process iframe can share
    /// another tab's main renderer even when these two main frames don't.
    pub fn renderer_clients(&self) -> (Option<u32>, Vec<u32>) {
        let main = self
            .browser
            .main_frame()
            .filter(|f| f.is_valid() != 0)
            .and_then(|f| frame_client(&CefString::from(&f.identifier()).to_string()));
        let mut clients: Vec<_> = main.into_iter().collect();
        if self.browser.frame_count() > 1 {
            let mut list = CefStringList::new();
            self.browser.frame_identifiers(Some(&mut list));
            clients.extend(
                string_list(&mut list)
                    .flatten()
                    .filter_map(|id| frame_client(&id)),
            );
            clients.sort_unstable();
            clients.dedup();
        }
        (main, clients)
    }

    pub fn task_memory(&self, env: &CefEnvironment) -> Option<u64> {
        let manager = env.tasks.as_ref()?;
        let id = manager.task_id_for_browser_id(self.browser.identifier());
        let info = Self::task_info(manager, id)?;
        (info.memory > 0).then_some(info.memory as u64)
    }

    fn task_info(manager: &TaskManager, id: i64) -> Option<TaskInfo> {
        if id < 0 {
            return None;
        }
        // cef-rs 158.1.1 passes a cloned output struct to get_task_info and
        // discards it. Use the C API so the caller receives the footprint
        // and can release the returned title on every sample.
        let mut info: sys::cef_task_info_t = TaskInfo::default().into();
        let raw = ImplTaskManager::get_raw(manager);
        // SAFETY: the live manager owns this interface for the duration of
        // this UI-thread call. TaskInfo::default sets the required ABI size.
        let ok = unsafe {
            let get = (*raw).get_task_info?;
            let result = get(raw, id, &mut info);
            sys::cef_string_utf16_clear(&mut info.title);
            result != 0
        };
        ok.then(|| info.into())
    }
}

// Extensions (directory-backed unpacked Chrome extensions loaded via `--load-extension`)

#[derive(Clone, Debug)]
pub struct ExtensionInfo {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

pub enum ExtensionChange {
    Enable(bool),
    Remove,
}

fn state_file(extensions_dir: &Path) -> PathBuf {
    extensions_dir.join(".tachyon-extensions.json")
}

fn load_enabled_set(dir: &Path) -> Result<HashMap<String, bool>, String> {
    let file = state_file(dir);
    match std::fs::read(&file) {
        Ok(data) => serde_json::from_slice(&data)
            .map_err(|e| format!("Invalid extension settings in {}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(e) => Err(format!(
            "Cannot read extension settings {}: {e}",
            file.display()
        )),
    }
}

/// The directory name is the stable key, even when the manifest is nested
/// in a versioned subdirectory. Reading the list never changes a user's switches.
fn extension_folders(dir: &Path) -> Result<Vec<(String, PathBuf, bool)>, String> {
    let enabled = load_enabled_set(dir)?;
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(path) = crx::manifest_dir(&entry.path()) {
            let on = enabled.get(&id).copied().unwrap_or(true);
            folders.push((id, path, on));
        }
    }
    folders.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(folders)
}

/// The extensions to load: the ones the user left on. When their switches cannot be read, none load,
/// since any of them may be one the user turned off.
pub fn enabled_extension_paths(dir: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(extension_folders(dir)?
        .into_iter()
        .filter(|item| item.2)
        .map(|item| item.1)
        .collect())
}

pub fn list_extensions(dir: &Path) -> Result<Vec<ExtensionInfo>, String> {
    extension_folders(dir).map(|entries| {
        let mut list: Vec<_> = entries
            .into_iter()
            .map(|(id, path, enabled)| {
                let name = crx::manifest_name(&path).unwrap_or_else(|| id.clone());
                ExtensionInfo { id, name, enabled }
            })
            .collect();
        list.sort_by_cached_key(|a| a.name.to_lowercase());
        list
    })
}

pub fn update_extension(dir: &Path, id: String, change: ExtensionChange) -> Result<(), String> {
    if !extension_folders(dir)?.iter().any(|entry| entry.0 == id) {
        return Err("Unknown extension folder".into());
    }
    let mut map = load_enabled_set(dir)?;
    match change {
        ExtensionChange::Enable(enabled) => {
            map.insert(id, enabled);
        }
        ExtensionChange::Remove => {
            std::fs::remove_dir_all(dir.join(&id))
                .map_err(|e| format!("Could not remove extension folder: {e}"))?;
            map.remove(&id);
        }
    }
    let bytes = serde_json::to_vec_pretty(&map).map_err(|e| e.to_string())?;
    crate::paths::write_atomic(&state_file(dir), &bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_devtools_timestamps_survive_dispatch_tracking() {
        let mut reports = InputReports::default();
        for (method, kind) in [
            ("Input.dispatchMouseEvent", "mousePressed"),
            ("Input.dispatchMouseEvent", "mouseReleased"),
            ("Input.dispatchKeyEvent", "rawKeyDown"),
            ("Input.dispatchTouchEvent", "touchStart"),
        ] {
            for value in [
                serde_json::json!(1234.125),
                serde_json::json!(0),
                serde_json::Value::Null,
                serde_json::json!("invalid"),
            ] {
                let original = serde_json::json!({"type":kind,"timestamp":value});
                let mut params = original.clone();
                reports.begin(7, method, &mut params);
                assert_eq!(params, original);
                assert!(!reports.finish(7, false));
            }
        }
    }

    #[test]
    fn only_confirmed_matching_dispatches_consume_a_report() {
        let mut reports = InputReports::default();
        for (method, kind, event) in [
            ("Input.dispatchMouseEvent", "mousePressed", "mouse"),
            ("Input.dispatchMouseEvent", "mouseWheel", "wheel"),
            ("Input.dispatchKeyEvent", "keyDown", "keydown"),
            ("Input.dispatchTouchEvent", "touchStart", "touch"),
        ] {
            let begin = |reports: &mut InputReports| {
                let mut params = serde_json::json!({"type":kind});
                reports.begin(7, method, &mut params);
                params["timestamp"].as_f64().unwrap() * 1000.0
            };
            let stamp = begin(&mut reports);
            assert!(!reports.finish(7, false));
            assert!(reports.human(&format!("{event}:{stamp}:{stamp}:-98")));
            let stamp = begin(&mut reports);
            assert!(!reports.finish(7, true));
            let shifted = format!("{event}:{}:{}", stamp + 0.9, stamp - 1.5);
            assert!(reports.human(&format!("{shifted}:1")));
            assert!(reports.human(&format!("{shifted}:34")));
            assert!(!reports.human(&format!("{shifted}:-98")));
            assert!(reports.human(&format!("{shifted}:-98")));
            let stamp = begin(&mut reports);
            assert!(!reports.human(&format!("{event}:{stamp}:{stamp}:-98")));
            assert!(reports.finish(7, false));
            let stamp = begin(&mut reports);
            assert!(!reports.finish(7, true));
            reports.0[0].sent -= Duration::from_millis(250);
            assert!(reports.human(&format!("pen:{stamp}")));
            assert!(reports.human(&format!("{event}:{}", stamp + 1.0)));
            assert!(!reports.human(&format!("{event}:{stamp}:{stamp}:-98")));
            assert!(reports.human(&format!("{event}:{stamp}:{stamp}:-98")));
        }
    }

    #[test]
    fn matching_clock_skew_does_not_admit_delayed_physical_input() {
        let mut reports = InputReports::default();
        let mut params = serde_json::json!({"type":"mousePressed","button":"left"});
        reports.begin(7, "Input.dispatchMouseEvent", &mut params);
        let stamp = params["timestamp"].as_f64().unwrap() * 1000.0;
        let windows = format!("mouse:{}:{}", stamp - 2.03, stamp - 2.43);
        assert!(reports.human(&format!("{windows}:34")));
        assert!(reports.human(&format!("mouse:{}:{stamp}:-97.1", stamp - 2.03)));
        assert!(!reports.human(&format!("{windows}:-97.1")));
        assert!(!reports.finish(7, true));
        assert!(reports.human(&format!("{windows}:-97.1")));
    }

    #[test]
    fn unrelated_physical_input_does_not_consume_a_late_dispatch() {
        for (method, mut p, actual, physical) in [
            (
                "Input.dispatchMouseEvent",
                serde_json::json!({"type":"mousePressed","button":"left"}),
                "mouse",
                "right",
            ),
            (
                "Input.dispatchMouseEvent",
                serde_json::json!({"type":"mouseWheel","deltaY":50}),
                "down",
                "up",
            ),
            (
                "Input.dispatchKeyEvent",
                serde_json::json!({"type":"keyDown"}),
                "keydown",
                "repeat",
            ),
        ] {
            let mut reports = InputReports::default();
            reports.begin(7, method, &mut p);
            let stamp = p["timestamp"].as_f64().unwrap() * 1000.0;
            assert!(reports.human(&format!("{actual}:{stamp}:{stamp}:1")));
            assert!(reports.human(&format!("{physical}:{stamp}:{stamp}:-98")));
            assert!(reports.human(&format!("{actual}:{stamp}:{stamp}:34")));
            assert!(reports.human(&format!("{physical}:{}:{stamp}:34", stamp + 1.0)));
            assert!(!reports.finish(7, true));
            assert!(reports.human(&format!("{actual}:{stamp}:{stamp}:34")));
            assert!(reports.human(&format!("{actual}:{stamp}:{}:-98", stamp + 8.0)));
            assert!(!reports.human(&format!("{actual}:{stamp}:{stamp}:-98")));
            assert!(reports.human(&format!("{actual}:{stamp}:{stamp}:-98")));
        }
    }

    #[test]
    fn drag_cleanup_requires_the_original_token() {
        let mut state = test_state();
        assert_eq!(state.finish_drag("refused"), None);
        assert!(state.begin_drag("new".to_owned()));
        let payload = serde_json::json!({"items":[{"data":"drag in progress"}]});
        state.drag = Some(payload.clone());
        assert!(!state.begin_drag("late".to_owned()));
        assert_eq!(state.finish_drag("late"), None);
        assert_eq!(state.drag, Some(payload));
        assert_eq!(state.drag_document, Some(state.document));
        state.page_event("Page.frameNavigated");
        assert_eq!(state.finish_drag("new"), Some(true));
        assert_eq!(state.finish_drag("new"), None);
    }

    #[test]
    fn navigation_invalidates_capture_and_each_drag_dispatch() {
        let mut state = test_state();
        for event in [
            "Page.frameNavigated",
            "Page.navigatedWithinDocument",
            "Page.frameAttached",
            "Page.frameDetached",
            "Page.documentOpened",
        ] {
            state.drag_document = Some(state.document);
            assert!(!state.stale_drag("Input.dispatchMouseEvent"));
            state.page_event(event);
            assert!(state.stale_drag("Input.dispatchMouseEvent"));
            assert!(state.stale_drag("Input.dispatchDragEvent"));
        }
    }

    fn test_state() -> CdpState {
        CdpState::new(1, NativeWindow(unsafe { std::mem::zeroed() }))
    }

    #[test]
    fn only_visible_changes_of_hover_target_reach_the_app() {
        let mut state = test_state();
        let link = "https://example.org/";
        assert!(state.status_changed(link.into()).is_none());
        state.status = Some(String::new());
        assert!(
            matches!(state.status_changed(link.into()),Some(EngineEvent::StatusMessage(url)) if url == link)
        );
        assert!(state.status_changed(link.into()).is_none());
        assert!(
            matches!(state.status_changed(String::new()),Some(EngineEvent::StatusMessage(url)) if url.is_empty())
        );
        assert!(state.status_changed(String::new()).is_none());
        assert!(state.status_changed(link.into()).is_some());
    }

    #[test]
    fn direct_saves_keep_existing_and_pending_files() {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let first = direct_target(&target, &HashMap::new()).unwrap();
        assert_ne!(target, first);
        let pending = HashMap::from([(1, first.clone())]);
        let second = direct_target(&target, &pending).unwrap();
        assert_ne!(second, first);
        assert_ne!(second, target);
        assert_eq!(second.extension(), target.extension());
        assert_eq!(second.parent(), target.parent());
    }

    #[test]
    fn only_unrestricted_fills_can_fall_back_to_the_main_frame() {
        let site = FillFrames::Site("https://login.example.org");
        let top = "data:text/html,login";
        assert!(!site.accepts("main", || top.into(), top));
        assert!(!site.fallback_to_main(0));
        assert!(FillFrames::All.fallback_to_main(0));
        assert!(!FillFrames::All.fallback_to_main(1));
    }

    #[test]
    fn password_pick_requires_the_requesting_frame_and_origin() {
        let origin = url::Url::parse("https://login.example.org/start")
            .unwrap()
            .origin();
        let target = FillFrames::One {
            id: "frame",
            origin: &origin,
        };
        let accepts = |id, url: &str| target.accepts(id, || url.into(), "https://example.org");
        assert!(accepts("frame", "https://login.example.org/next"));
        assert!(!accepts("other", "https://login.example.org/next"));
        assert!(!accepts("frame", "https://other.example.org"));
        assert!(!accepts("frame", "http://login.example.org"));
        assert!(!accepts("frame", "https://login.example.org:8443"));
        assert!(!accepts("frame", ""));
        assert!(!target.fallback_to_main(0));
    }

    #[test]
    fn cef_frame_client_is_hex_and_is_not_an_os_pid() {
        let token = "0123456789ABCDEF0123456789ABCDEF";
        assert_eq!(frame_client(&format!("1A-{token}")), Some(26));
        assert_eq!(frame_client(&format!("10-{token}")), Some(16));
        assert_eq!(frame_client(&format!("0-{token}")), None);
        assert_eq!(frame_client("12-XYZ"), None);
        assert_eq!(frame_client(""), None);
    }

    #[test]
    fn a_stalled_pdf_frame_request_ends_when_its_decoder_stops() {
        // The PDF frame's renderer never answers the byte relay. Separately
        // from a stalled decoder, which is killed, the stop must fail this
        // request, drop its observer and accept the next request at once.
        let state = Rc::new(RefCell::new(test_state()));
        let replies = Rc::new(RefCell::new(Vec::new()));
        let record = || {
            let replies = replies.clone();
            move |reply: Result<String, String>| replies.borrow_mut().push(reply)
        };
        let registration = Rc::new(());
        track_frame_call(&state, 7, "plugin", registration.clone(), record());
        assert_eq!(Rc::strong_count(&registration), 2);
        fail_frame_call(&state, "PDF decoding timed out");
        assert_eq!(
            *replies.borrow(),
            [Err("PDF decoding timed out".to_string())]
        );
        assert_eq!(
            Rc::strong_count(&registration),
            1,
            "observer still registered"
        );
        assert!(state.borrow().pdf_call.is_none() && state.borrow().pending.is_empty());
        // A second stop or a late reply finds nothing to complete.
        fail_frame_call(&state, "PDF request cancelled");
        assert_eq!(replies.borrow().len(), 1);
        track_frame_call(&state, 8, "plugin", (), record());
        let callback = state.borrow_mut().pending.remove(&-8).unwrap();
        callback(Ok("{}".into()));
        assert!(state.borrow().pdf_call.is_none());
        assert_eq!(replies.borrow()[1], Ok("{}".to_string()));
    }

    #[test]
    fn fail_pending_drains_once_without_holding_borrow_and_drops_resources() {
        struct DropFlag(Rc<Cell<bool>>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let state = Rc::new(RefCell::new(test_state()));
        let main_dropped = Rc::new(Cell::new(false));
        let main_reply = Rc::new(RefCell::new(None));
        let state_in_cb = state.clone();
        let reply_slot = main_reply.clone();
        let guard = DropFlag(main_dropped.clone());
        state.borrow_mut().pending.insert(
            11,
            Box::new(move |res| {
                // Re-entering CdpState must not panic when pending drains.
                assert!(state_in_cb.borrow_mut().pending.is_empty());
                let _keep = guard;
                *reply_slot.borrow_mut() = Some(res);
            }),
        );
        let frame_reg = Rc::new(());
        let frame_reply = Rc::new(RefCell::new(None));
        let frame_slot = frame_reply.clone();
        track_frame_call(&state, 12, "plugin", frame_reg.clone(), move |res| {
            *frame_slot.borrow_mut() = Some(res);
        });
        assert_eq!(Rc::strong_count(&frame_reg), 2);

        assert_eq!(
            fail_pending(&state, "Browser tab closed before responding"),
            2
        );
        assert_eq!(fail_pending(&state, "ignored"), 0);
        assert!(state.borrow().pending.is_empty());
        assert!(state.borrow().pdf_call.is_none());
        assert!(main_dropped.get());
        assert_eq!(Rc::strong_count(&frame_reg), 1);
        assert_eq!(
            *main_reply.borrow(),
            Some(Err("Browser tab closed before responding".into()))
        );
        assert_eq!(
            *frame_reply.borrow(),
            Some(Err("Browser tab closed before responding".into()))
        );
    }

    #[test]
    fn cancel_cdp_drops_only_the_targeted_request_without_invoking_it() {
        struct DropFlag(Rc<Cell<bool>>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let state = Rc::new(RefCell::new(test_state()));
        let dropped_one = Rc::new(Cell::new(false));
        let called_one = Rc::new(Cell::new(false));
        let called_two = Rc::new(Cell::new(false));
        let guard_one = DropFlag(dropped_one.clone());
        let c1 = called_one.clone();
        let c2 = called_two.clone();

        state.borrow_mut().pending.insert(
            21,
            Box::new(move |_| {
                let _keep = guard_one;
                c1.set(true);
            }),
        );
        state.borrow_mut().pending.insert(
            22,
            Box::new(move |res| {
                assert_eq!(res, Ok("ok".into()));
                c2.set(true);
            }),
        );

        assert!(cancel_cdp_in(&state, 21));
        assert!(!cancel_cdp_in(&state, 21));
        assert!(!cancel_cdp_in(&state, 99));
        assert!(dropped_one.get());
        assert!(!called_one.get());

        let sibling = state.borrow_mut().pending.remove(&22).unwrap();
        sibling(Ok("ok".into()));
        assert!(called_two.get());
    }

    #[test]
    fn a_burst_posts_once_and_keeps_the_earliest_deadline() {
        let now = Instant::now();
        let mut pending = None;
        assert!(queue_wake(&mut pending, now + BUSY_PUMP_DELAY, false));
        assert!(!queue_wake(&mut pending, now, true));
        assert!(!queue_wake(&mut pending, now + MAX_PUMP_DELAY, false));
        assert_eq!(pending.take(), Some((now, true)));
        assert!(queue_wake(&mut pending, now, false));
    }

    #[test]
    fn distant_wakes_are_skipped_only_when_covered_by_future_or_safety_timer() {
        assert!(!skip_distant_wake(Duration::ZERO, 100, 150, true));
        assert!(skip_distant_wake(
            Duration::from_millis(200),
            100,
            150,
            false
        ));
        assert!(!skip_distant_wake(
            Duration::from_millis(20),
            100,
            150,
            false
        ));
        // An already-due armed timer must not suppress a future wake.
        assert!(!skip_distant_wake(
            Duration::from_millis(200),
            150,
            150,
            false
        ));
        assert!(skip_distant_wake(MAX_PUMP_DELAY, 100, 0, true));
        assert!(!skip_distant_wake(MAX_PUMP_DELAY, 100, 0, false));
    }

    #[test]
    fn agent_in_flight_keeps_pump_at_8ms_and_resumes_idle_backoff_after() {
        let (use_now, next) = pump_step_interval(MAX_PUMP_DELAY, false, true);
        assert_eq!(use_now, AGENT_PUMP_DELAY);
        assert_eq!(next, BUSY_PUMP_DELAY);

        // Once agent work completes, idle backoff resumes from BUSY_PUMP_DELAY up to MAX_PUMP_DELAY.
        let (use_now, mut next) = pump_step_interval(next, false, false);
        assert_eq!(use_now, BUSY_PUMP_DELAY);
        if cfg!(windows) {
            assert!(next > BUSY_PUMP_DELAY, "quiet views are pumped less often");
        }
        for _ in 0..10 {
            next = pump_step_interval(next, false, false).1;
        }
        assert_eq!(next, MAX_PUMP_DELAY);
    }

    #[test]
    fn reloading_nested_extensions_preserves_disabled_state() {
        let root = crate::import::test_dir("extension-folders");
        let nested = root.join("example/1.0");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("manifest.json"), r#"{"name":"Sample"}"#).unwrap();
        assert_eq!(enabled_extension_paths(&root).unwrap(), [nested]);
        update_extension(&root, "example".into(), ExtensionChange::Enable(false)).unwrap();
        let items = list_extensions(&root).unwrap();
        assert_eq!(items[0].id, "example");
        assert!(!items[0].enabled);
        assert!(enabled_extension_paths(&root).unwrap().is_empty());
        assert!(update_extension(&root, "../".into(), ExtensionChange::Remove).is_err());
    }

    #[test]
    fn invalid_extension_settings_fail_closed() {
        let root = crate::import::test_dir("bad-extension-settings");
        std::fs::write(state_file(&root), b"invalid").unwrap();
        assert!(extension_folders(&root).is_err());
        assert!(enabled_extension_paths(&root).is_err());
    }

    #[test]
    fn user_navigation_away_excludes_redirects_and_forms() {
        let link = transition_bits(TransitionType::LINK);
        let form = transition_bits(TransitionType::FORM_SUBMIT);
        let client_redirect = link | transition_bits(TransitionType::CLIENT_REDIRECT_FLAG);
        let server_redirect = link | transition_bits(TransitionType::SERVER_REDIRECT_FLAG);
        let back_forward = link | transition_bits(TransitionType::FORWARD_BACK_FLAG);

        assert!(is_user_navigation_away(link, true, false));
        assert!(is_user_navigation_away(back_forward, true, false));
        assert!(!is_user_navigation_away(link, false, false));
        assert!(!is_user_navigation_away(link, true, true));
        assert!(!is_user_navigation_away(client_redirect, true, false));
        assert!(!is_user_navigation_away(server_redirect, true, false));
        assert!(!is_user_navigation_away(form, true, false));
    }

    #[test]
    fn socket_retry_rejects_sent_forms_and_redirects_from_forms() {
        let mut state = test_state();
        let link = transition_bits(TransitionType::LINK);
        let form = transition_bits(TransitionType::FORM_SUBMIT);
        let back_forward = link | transition_bits(TransitionType::FORWARD_BACK_FLAG);

        // POST form submission is never retried.
        state.record_browse(
            "https://shop.example/order".into(),
            "POST",
            true,
            form,
            false,
        );
        assert!(!may_retry(&state));
        assert!(state
            .socket_error("https://shop.example/order", "failed".into())
            .is_none());
        assert!(matches!(
            state.finish_loading(),
            EngineEvent::NavigationCompleted(Some(_))
        ));

        // GET form submission (TT_FORM_SUBMIT) is never retried.
        state.record_browse(
            "https://shop.example/confirm?ok=1".into(),
            "GET",
            false,
            form,
            false,
        );
        assert!(!may_retry(&state));
        assert!(state
            .socket_error("https://shop.example/confirm?ok=1", "failed".into())
            .is_none());
        assert!(matches!(
            state.finish_loading(),
            EngineEvent::NavigationCompleted(Some(_))
        ));

        // A GET redirect coming from a POST form inherits unsafe status.
        state.record_browse(
            "https://shop.example/submit".into(),
            "POST",
            true,
            link,
            false,
        );
        assert!(!may_retry(&state));
        state.record_browse(
            "https://shop.example/receipt".into(),
            "GET",
            false,
            link,
            true,
        );
        assert!(!may_retry(&state));
        assert!(state
            .socket_error("https://shop.example/receipt", "failed".into())
            .is_none());
        assert!(matches!(
            state.finish_loading(),
            EngineEvent::NavigationCompleted(Some(_))
        ));

        // History traversal is never retried with load_url.
        state.record_browse(
            "https://shop.example/page".into(),
            "GET",
            false,
            back_forward,
            false,
        );
        assert!(!may_retry(&state));
    }

    fn may_retry(state: &CdpState) -> bool {
        state
            .pending_nav
            .as_ref()
            .is_some_and(|p| p.retry == SocketRetry::Eligible)
    }

    fn browse(state: &mut CdpState, url: &str, redirect: bool) -> bool {
        state.record_browse(
            url.into(),
            "GET",
            false,
            transition_bits(TransitionType::LINK),
            redirect,
        );
        may_retry(state)
    }

    fn queued_drop(state: &mut CdpState, url: &str) -> u64 {
        assert!(browse(state, url, false));
        assert!(state.socket_error(url, "dropped".into()).is_none());
        let EngineEvent::SocketNotConnected { ticket, error } = state.finish_loading() else {
            panic!("expected retry at the end of the load");
        };
        assert_eq!(error, "dropped");
        ticket
    }

    #[test]
    fn socket_retry_does_not_pull_tab_back_after_newer_navigation() {
        let mut state = test_state();
        let old = "https://old.example/";
        let ticket = queued_drop(&mut state, old);
        assert!(browse(&mut state, "https://new.example/", false));
        assert!(state.consume_retry(ticket).is_none());
        assert!(state.socket_error(old, "late".into()).is_none());
        assert!(matches!(
            state.finish_loading(),
            EngineEvent::NavigationCompleted(None)
        ));

        let ticket = queued_drop(&mut state, old);
        assert!(state
            .on_address_change("chrome-error://chromewebdata/")
            .is_none());
        assert!(matches!(
            state.on_address_change("https://old.example/#other"),
            Some(EngineEvent::NavigationCompleted(None))
        ));
        assert!(state.consume_retry(ticket).is_none());
    }

    #[test]
    fn stop_settles_a_failed_load_before_or_after_the_final_callback() {
        let mut state = test_state();
        let url = "https://example.test/";
        assert!(browse(&mut state, url, false));
        assert!(state.socket_error(url, "dropped".into()).is_none());
        assert!(state.cancel_retry().is_none());
        assert!(matches!(
            state.finish_loading(),
            EngineEvent::NavigationCompleted(None)
        ));

        let ticket = queued_drop(&mut state, url);
        assert!(matches!(
            state.cancel_retry(),
            Some(EngineEvent::NavigationCompleted(None))
        ));
        assert!(state.consume_retry(ticket).is_none());
        assert!(state.cancel_retry().is_none());
    }

    #[test]
    fn one_retry_including_redirects_then_ordinary_navigation_recovers() {
        let mut state = test_state();
        let url = "https://example.test/";
        let ticket = queued_drop(&mut state, url);
        assert_eq!(state.consume_retry(ticket).as_deref(), Some(url));
        assert!(state.consume_retry(ticket).is_none());
        assert!(!browse(&mut state, url, false));
        let next = "https://other.example/";
        assert!(!browse(&mut state, next, true));
        assert!(state.socket_error(next, "again".into()).is_none());
        assert!(
            matches!(state.finish_loading(), EngineEvent::NavigationCompleted(Some(error)) if error == "again")
        );
        assert!(browse(&mut state, url, false));
        assert!(browse(&mut state, next, true));
        assert!(matches!(
            state.finish_loading(),
            EngineEvent::NavigationCompleted(None)
        ));
        assert!(state.pending_nav.is_none());
    }

    #[test]
    fn unresponsive_state_stores_replaces_and_answers_callback() {
        let dropped = Rc::new(RefCell::new(Vec::<u32>::new()));
        struct FakeCb {
            id: u32,
            dropped: Rc<RefCell<Vec<u32>>>,
        }
        impl Drop for FakeCb {
            fn drop(&mut self) {
                self.dropped.borrow_mut().push(self.id);
            }
        }

        let mut state = UnresponsiveState::new();
        let (handled, event) = state.on_unresponsive(FakeCb {
            id: 1,
            dropped: dropped.clone(),
        });
        assert_eq!(handled, 1);
        assert!(matches!(event, Some(EngineEvent::PageUnresponsive(true))));
        assert!(dropped.borrow().is_empty());

        // Replacing a stale callback drops it instead of keeping both alive.
        let (handled, event) = state.on_unresponsive(FakeCb {
            id: 2,
            dropped: dropped.clone(),
        });
        assert_eq!(handled, 1);
        assert!(matches!(event, Some(EngineEvent::PageUnresponsive(true))));
        assert_eq!(*dropped.borrow(), vec![1]);

        let cb = state.take().expect("latest callback retained");
        assert_eq!(cb.id, 2);
        assert!(state.on_responsive().is_none());
        drop(cb);
        assert_eq!(*dropped.borrow(), vec![1, 2]);
    }

    #[test]
    fn unresponsive_state_auto_dismisses_on_responsive_and_clears_on_close_or_nav() {
        let mut state = UnresponsiveState::new();
        assert!(state.on_responsive().is_none());

        assert!(matches!(
            state.on_unresponsive("hang-1"),
            (1, Some(EngineEvent::PageUnresponsive(true)))
        ));
        assert!(matches!(
            state.on_responsive(),
            Some(EngineEvent::PageUnresponsive(false))
        ));
        assert!(state.on_responsive().is_none());
        assert!(state.take().is_none());

        // Clearing on close, renderer termination, or navigation removes the stored callback.
        assert!(matches!(
            state.on_unresponsive("hang-2"),
            (1, Some(EngineEvent::PageUnresponsive(true)))
        ));
        assert!(state.clear());
        assert!(!state.clear());
        assert!(state.on_responsive().is_none());
        assert!(state.take().is_none());
    }

    #[test]
    fn unresponsive_state_suppresses_agent_tabs() {
        let mut state = UnresponsiveState::new();
        assert!(!state.set_agent(true));
        let (handled, event) = state.on_unresponsive("agent-hang");
        assert_eq!(handled, 0);
        assert!(event.is_none());
        assert!(state.take().is_none());
        assert!(state.on_responsive().is_none());

        // Turning a hung user tab into an agent tab clears the pending callback.
        assert!(!state.set_agent(false));
        assert!(matches!(
            state.on_unresponsive("user-hang"),
            (1, Some(EngineEvent::PageUnresponsive(true)))
        ));
        assert!(state.set_agent(true));
        assert!(state.take().is_none());
        assert!(state.on_responsive().is_none());
    }

    #[test]
    fn save_dialog_queue_serializes_prompts_and_drops_canceled_waiters() {
        let mut queue = SaveDialogQueue::default();
        assert_eq!(queue.enqueue(1, "first"), Some("first"));
        assert_eq!(queue.enqueue(2, "second"), None);
        assert_eq!(queue.enqueue(3, "third"), None);

        // Progress updates without a resolved path keep the active dialog holding the slot.
        assert_eq!(queue.on_update(1, false, false), None);
        assert_eq!(queue.on_update(2, false, false), None);

        // A queued download that ends before its turn is dropped without opening a dialog.
        assert_eq!(queue.on_update(2, true, false), None);

        // Once the active dialog picks a path, the next surviving queued prompt opens.
        assert_eq!(queue.on_update(1, false, true), Some("third"));
        // Subsequent completion of the first download does not disturb the new active dialog.
        assert_eq!(queue.on_update(1, true, true), None);
        // Canceling the active dialog frees the queue so a future prompt runs immediately.
        assert_eq!(queue.on_update(3, true, false), None);
        assert_eq!(queue.enqueue(4, "fourth"), Some("fourth"));
    }

    #[test]
    fn download_path_validation_and_reservation_handle_collisions_and_overwrite() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(std::env::temp_dir().join(format!(
            "tachyon-dl-webview-test-{}",
            NEXT_DOWNLOAD.fetch_add(1, Ordering::Relaxed)
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let dir_str = dir.0.to_string_lossy().into_owned();
        let file = dir.0.join("report.csv");
        let file_str = file.to_string_lossy().into_owned();

        assert!(validate_save_path("relative.csv", false).is_err());
        assert!(validate_save_path("relative_dir", true).is_err());
        assert_eq!(
            validate_save_path(&format!("{dir_str}/"), false).unwrap_err(),
            "save_to is a directory; use save_dir"
        );
        assert_eq!(
            validate_save_path(&dir_str, false).unwrap_err(),
            "save_to is a directory; use save_dir"
        );
        assert_eq!(validate_save_path(&dir_str, true).unwrap(), dir.0);
        assert_eq!(validate_save_path(&file_str, false).unwrap(), file);

        let mut pending = HashMap::new();
        let first = reserve_agent_target(
            DownloadTarget::File(file.clone()),
            "ignored.csv",
            false,
            &mut pending,
            1,
        )
        .unwrap();
        assert_eq!(first, file);
        assert_eq!(
            reserve_agent_target(
                DownloadTarget::File(file.clone()),
                "ignored.csv",
                true,
                &mut pending,
                2,
            )
            .unwrap_err(),
            "Path in use by another download"
        );
        pending.remove(&1);
        std::fs::write(&file, b"old").unwrap();
        assert_eq!(
            validate_save_path(&file_str, true).unwrap_err(),
            "save_dir is a file; use save_to"
        );
        assert_eq!(
            reserve_agent_target(
                DownloadTarget::File(file.clone()),
                "ignored.csv",
                false,
                &mut pending,
                3,
            )
            .unwrap_err(),
            "File exists; pass overwrite=true"
        );
        assert_eq!(
            reserve_agent_target(
                DownloadTarget::File(file.clone()),
                "ignored.csv",
                true,
                &mut pending,
                4,
            )
            .unwrap(),
            file
        );
        pending.remove(&4);

        // save_dir picks a unique name when overwrite=false and replaces when overwrite=true.
        let numbered = reserve_agent_target(
            DownloadTarget::Dir(dir.0.clone()),
            "report.csv",
            false,
            &mut pending,
            5,
        )
        .unwrap();
        assert_eq!(numbered, dir.0.join("report (1).csv"));
        let replaced = reserve_agent_target(
            DownloadTarget::Dir(dir.0.clone()),
            "report.csv",
            true,
            &mut pending,
            6,
        )
        .unwrap();
        assert_eq!(replaced, file);
        assert_eq!(
            normalize_download_url("https://Example.COM/a/b?x=1#frag"),
            "https://example.com/a/b?x=1"
        );
    }
}
