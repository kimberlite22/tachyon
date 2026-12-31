//! The browser: owns the tabs and WebViews, reacts to UI and CEF events.
//!
//! Everything runs on the UI thread. UI callbacks and CEF event handlers only `post()` an
//! [`Event`]; the queue is drained from a zero-delay Slint timer, so `App::handle` is never
//! re-entered while it is already running.
//!
//! There can be several browser windows (a tab dragged out of the strip becomes one). `App`'s
//! per-window fields describe one window at a time; the others wait in `App::parked`, and each
//! event first brings in the window it concerns (`App::enter`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use crate::adblock::{Blocklist, TabBlocks};
use crate::config::{Config, DevtoolsDock};
use crate::favicon::{self, FaviconCache};
use crate::import::{self, Profile};
use crate::logging::{self, debug, log, trace, Level};
use crate::memory;
use crate::paths::Paths;
use crate::platform;
use crate::shortcuts::{self, Modifiers, Shortcut};
use crate::storage::{
    self, Bookmarks, FolderEntry, History, Session, SessionTab, SessionWindow, SuggestionKind,
    WindowState, ZoomLevels, OTHER_FOLDER,
};
use crate::tabs::{
    self, Action, AgentState, MemoryState, Policy, Residency, ResumeCause, TabId, TabSnapshot,
};
use crate::theme::{self, ThemeConfig};
use crate::url_input;
use crate::vortex::Vortex;
use crate::webview::{
    self, CefEnvironment, DownloadState, EngineEvent, ExtensionChange, ExtensionInfo,
    NewWindowRequest, RetryOutcome, WebView,
};
use crate::win::{self, Bounds, NativeWindow, PageVisibility};
use crate::{crash, crx, devtools, mcp, update};

slint::include_modules!();

const TICK_MS: u64 = 2_000;
const TOP_SITE_COUNT: usize = 8;

mod agent;
mod agent_groups;
mod approval;
mod autofill_ui;
mod blocked;
mod canvas;
mod cert_error;
#[cfg(test)]
mod chrome_tests;
mod chromium;
mod desk;
mod downloads;
mod hud;
mod menu;
mod notices;
mod plugin_host;
mod problems;
mod protocol;
mod restart;
mod site_notify;
mod site_permissions;
pub(crate) mod tab_drag;
mod tab_order;
#[cfg(test)]
mod vortex_tests;

use agent_groups::{AgentGroup, Lane};
use blocked::BlockedSite;
use cert_error::CertErrorState;
use menu::{
    Anchor, BookmarkAction, FolderAction, GroupAction, Line, MainAction, Menu, MenuKind, Outcome,
    TabAction,
};
use problems::Problem;

/// Internal pages are tabs whose URL names the page, so they open, switch and close like any other
/// tab (Chrome's chrome:// pages): page, URL, tab title.
const INTERNAL_PAGES: [(Page, &str, &str); 7] = [
    (Page::Desk, "tachyon://desk", "Desk"),
    (Page::Bookmarks, "tachyon://bookmarks", "Bookmarks"),
    (Page::History, "tachyon://history", "History"),
    (Page::Extensions, "tachyon://extensions", "Extensions"),
    (Page::Settings, "tachyon://settings", "Settings"),
    (Page::Import, "tachyon://import", "Import"),
    (Page::Passwords, "tachyon://passwords", "Passwords"),
];

fn internal_url(page: Page) -> Option<&'static str> {
    INTERNAL_PAGES.iter().find(|p| p.0 == page).map(|p| p.1)
}

/// The config's dock side as the UI names it, and back.
fn dock_side(dock: DevtoolsDock) -> DockSide {
    match dock {
        DevtoolsDock::Bottom => DockSide::Bottom,
        DevtoolsDock::Left => DockSide::Left,
        DevtoolsDock::Right => DockSide::Right,
    }
}

fn devtools_dock(side: DockSide) -> DevtoolsDock {
    match side {
        DockSide::Bottom => DevtoolsDock::Bottom,
        DockSide::Left => DevtoolsDock::Left,
        DockSide::Right => DevtoolsDock::Right,
    }
}

/// A config number as the Settings steppers hold it; larger values show as the largest they can.
fn whole(value: u64) -> i32 {
    value.min(i32::MAX as u64) as i32
}

// Only exact section names are navigation targets.
const SETTINGS_SECTIONS: [(SettingsSection, &str); 10] = [
    (SettingsSection::General, "general"),
    (SettingsSection::Appearance, "appearance"),
    (SettingsSection::Performance, "performance"),
    (SettingsSection::Agents, "agents"),
    (SettingsSection::Plugins, "plugins"),
    (SettingsSection::Developer, "developer"),
    (SettingsSection::Data, "data"),
    (SettingsSection::Updates, "updates"),
    (SettingsSection::Chromium, "chromium"),
    (SettingsSection::Privacy, "privacy"),
];

fn settings_section(url: &str) -> Option<SettingsSection> {
    let name = url.strip_prefix("tachyon://settings/")?;
    SETTINGS_SECTIONS.iter().find(|s| s.1 == name).map(|s| s.0)
}

/// What a tab with this URL shows.
fn page_of(url: &str) -> Page {
    if url.is_empty() {
        return Page::NewTab;
    }
    if desk::slot(url).is_some() {
        return Page::Desk;
    }
    if settings_section(url).is_some() {
        return Page::Settings;
    }
    if url == "tachyon://autofill" {
        return Page::Passwords;
    }
    INTERNAL_PAGES
        .iter()
        .find(|p| p.1 == url)
        .map_or(Page::Web, |p| p.0)
}

// Event queue

/// A browser window, numbered from `FIRST_WINDOW` in the order they open.
pub type WinId = u32;
/// For events that belong to no window in particular: they go to the one the user is in.
pub const ANY_WINDOW: WinId = 0;
const FIRST_WINDOW: WinId = 1;

pub enum Event {
    Ui(WinId, UiEvent),
    // Keep credentials out of UiEvent, which is logged even at debug level.
    AuthAnswer(WinId, i32, Option<(String, String)>),
    Engine(TabId, EngineEvent),
    InitNative,
    /// A window shown for the first time may have its native window now.
    WindowNative(WinId),
    /// Windows made this window the active one.
    WindowActivated(NativeWindow),
    WindowMoved(NativeWindow),
    /// Windows deactivated this window.
    WindowDeactivated(NativeWindow),
    /// Another top-level window started moving or resizing: reveal occluded views immediately.
    DesktopReveal,
    /// Desktop z-order or minimize state changed: recheck whether windows are fully covered.
    DesktopOcclusionCheck,
    /// A one-tab window was released over another window's tab strip.
    DropTab(NativeWindow, TabId, NativeWindow, usize),
    EnvironmentReady(Result<CefEnvironment, String>),
    ViewCreated {
        tab: TabId,
        requested: String,
        result: Result<WebView, String>,
    },
    ExtensionsListed(Result<Vec<ExtensionInfo>, String>),
    /// A store download finished; the payload is the unpacked folder name.
    ExtensionDownloaded(Result<String, String>),
    ExtensionChanged(Result<(), String>),
    /// The docked DevTools view finished being created.
    DevtoolsTarget(WinId, u64, Result<String, String>),
    DevtoolsViewCreated(WinId, u64, Result<WebView, String>),
    Download(webview::DownloadUpdate),
    /// The background update check moved on.
    Update(UpdateStep),
    /// How the last run ended, read from Windows' records when it did not close.
    LastRun(Option<crash::LastRun>),
    /// Something went wrong off the UI thread that the user should hear about.
    Problem(Problem),
    /// Windows asked to paint a part of a window that something had covered.
    RepaintAll(NativeWindow),
    HomePaused(NativeWindow, bool),
    /// A browser command the window itself heard: the mouse's back and forward buttons.
    WindowShortcut(NativeWindow, Shortcut),
    /// The MCP server is up (or off): read the plugins folder.
    LoadPlugins,
    /// Tabs opened while handling earlier events are settled: tell the plugins.
    PluginTabsOpened,
    /// A plugin's process ended: its ID, which start of it, and how.
    PluginExited(String, u64, crate::plugins::Exit),
    /// Drop a timed-out MCP request's pending CDP callback once `APP` is free.
    CancelPendingCdp(TabId, i32),
    /// The user clicked or closed a site's Windows notification.
    Toast(crate::notifications::toast::Feedback),
    Tick,
}

pub enum UpdateStep {
    /// A newer release was found and is being downloaded: its version and commit.
    Downloading {
        version: String,
        commit: Option<String>,
    },
    /// That release is staged for the next start.
    Ready {
        version: String,
        commit: Option<String>,
    },
    /// Nothing newer: the newest published tag and commit, when the reply named them.
    UpToDate {
        latest: Option<String>,
        commit: Option<String>,
    },
    /// What went wrong, as the settings page shows it.
    Failed(String),
}

#[derive(Debug)]
pub enum UiEvent {
    Command(Shortcut),
    ToggleZoom,
    PlaceHuds,
    HudTimeout,
    SelectTab(usize),
    /// A tab was dragged from one slot to another.
    MoveTab(usize, usize),
    /// A tab was dragged out of the strip: where the pointer holds it, logical pixels from the
    /// tab's top-left corner.
    TearOffTab(usize, f32, f32),
    CloseTab(usize),
    Navigate(String),
    /// Enter in the address bar with Ctrl, Shift or Alt held: what was typed, and which.
    NavigateWith {
        text: String,
        ctrl: bool,
        shift: bool,
        alt: bool,
    },
    OpenUrl(String),
    /// A URL to open in a new background tab; true for a link on a page (the new tab page's
    /// sites, the history page), which opens beside it as links do, false for a bookmark or a
    /// suggestion, which opens at the end of the strip as in Chrome.
    OpenUrlNewTab(String, bool),
    /// An open tab was picked from the address bar's suggestions.
    SwitchToTab(TabId),
    NavigationMenu(bool),
    NavigationReady(TabId, (i32, i32), Vec<MenuEntry>),
    AddressEdited(String),
    AddressFocus(bool),
    /// The find bar's text changed.
    FindEdited(String),
    /// Enter in the find bar or its arrows: the next match, or the previous one (false).
    FindStep(bool),
    CloseFind,
    CloseSuggestions,
    ShowPage(Page),
    RemoveBookmark(usize),
    SaveBookmark {
        index: usize,
        title: String,
        url: String,
        folder: String,
    },
    BookmarkMenu(usize),
    /// A bookmarks-bar folder: its path and the chip's place (x, y, width, height), logical
    /// pixels.
    BookmarkFolderMenu(String, [f32; 4]),
    /// The bookmarks bar's » button: the first chip that did not fit, and the button's place.
    BookmarkOverflowMenu(usize, [f32; 4]),
    /// Right-click on a bookmarks-bar folder: its path.
    BookmarkFolderContextMenu(String),
    /// A bookmarks-bar chip was dragged from its place to a gap between chips (0 = first).
    MoveBarItem(usize, usize),
    /// The bookmark editor window's buttons (its fields are read from the window).
    BookmarkEditor(EditorAction),
    HistorySearch(String),
    RemoveHistory(String),
    ClearHistory,
    InstallExtension(String),
    ToggleExtension(String, bool),
    RemoveExtension(String),
    OpenExtensionsFolder,
    ReloadExtensions,
    TogglePlugin(String, bool),
    /// A plugin's folder by ID, or the plugins folder for an empty one.
    OpenPluginFolder(String),
    ReloadPlugins,
    OpenDataFolder,
    OpenLogFile,
    EditBlocklist,
    /// A switch in the settings page's Chromium section: the feature's name and its new state.
    SetChromiumFeature(String, bool),
    /// The blocked page's Open once and Always allow.
    OpenBlockedOnce,
    AlwaysAllowBlocked,
    /// Invalid TLS certificate warning actions.
    CertErrorGoBack,
    CertErrorProceed,
    /// The address bar's page info button, at (x, y, width, height) in logical pixels.
    PageInfo([f32; 4]),
    EditTheme,
    EditUserCss,
    MakeDefaultBrowser,
    /// Restart from settings or the update notice, applying any staged update.
    RestartApp,
    /// The settings page's Check Now.
    CheckUpdate,
    SaveSettings(SettingsData),
    /// A notice's close button, by notice ID.
    DismissNotice(i32),
    /// A notice's Copy details, by notice ID.
    CopyNoticeDetails(i32),
    /// The user answered the active tab's unresponsive prompt: true exits, false waits.
    AnswerUnresponsive(bool),
    /// The user answered the active tab's permission or notification prompt: 1 Allow, 2 Block, 0 neither.
    SitePrompt(i32, i32),
    SetPermission(PermissionData, i32),
    /// The user answered the external protocol prompt with this ID: 1 Open, 2 Always allow, 0 Cancel.
    ProtocolPrompt(u64, i32),
    /// Remove one saved `(origin, scheme)` external protocol allow rule from Settings.
    RemoveProtocolAllow(String, String),
    /// Remove all saved external protocol allow rules from Settings.
    ClearProtocolAllows,
    /// A site's row in Settings: allow or block its notifications, or `None` to ask again.
    SiteNotifications(String, Option<bool>),
    GeometryChanged,
    TabContextMenu(usize),
    /// The tab's speaker icon was clicked.
    ToggleMute(usize),
    /// An agent group's chip was clicked or right-clicked: the index of the group's first tab.
    ToggleGroup(usize),
    GroupContextMenu(usize),
    /// The ⋮ button was clicked; its bottom-right corner in logical window coordinates.
    MainMenu(f32, f32),
    /// What an open menu's window heard.
    Menu(menu::MenuInput),
    /// The user answered an agent's request to use the browser, or it expired: its number.
    Approval(u64, approval::Answer),
    /// Tachyon Desk's PC notice showed or hid: agents' notices move clear of it.
    PlaceApprovals,
    AddressMenu,
    /// A dock button on the DevTools strip.
    DockDevtools(DockSide),
    MinimizeWindow,
    ToggleMaximizeWindow,
    CloseWindow,
    /// Alt+F4, or "close window" from the taskbar or Task Manager.
    SystemCloseWindow,
    #[cfg(target_os = "macos")]
    QuitApplication,
    RefreshImport,
    ImportRun {
        bookmarks: bool,
        history: bool,
    },
    ImportPasswordsCsv,
    AutofillTabChanged(i32),
    PasswordSearch(String),
    ToggleReveal(String),
    CopyPassword(String),
    CopyCard(String),
    CopyAddress(String),
    ToggleAutofillTier(String),
    DeleteAutofillEntry(String),
    StartAutofillAdd,
    StartAutofillEdit(String),
    SaveAutofillEdit,
    CancelAutofillEdit,
    RemoveNeverSaveSite(String),
    AutofillPrompt(i32),
    Downloads(downloads::Action),
    /// The username field of the save bar was edited.
    AutofillPromptUsername(String),
    /// The address bar's key button, at (x, y, width, height).
    PasswordsMenu([f32; 4]),
    AutofillPopupPick(usize),
    AutofillPopupPlace,
    AutofillFillTimeout(u64),
    /// A second launch asked this instance to open a URL.
    OpenUrlFromOtherInstance(String),
}

#[derive(Clone, Copy, Debug)]
pub enum EditorAction {
    Save,
    Cancel,
    Remove,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

pub fn post(event: Event) {
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        let dup = matches!(
            (&event, q.back()),
            (
                Event::DesktopOcclusionCheck,
                Some(Event::DesktopOcclusionCheck)
            ) | (Event::DesktopReveal, Some(Event::DesktopReveal))
        );
        if !dup {
            q.push_back(event);
        }
    });
    schedule(Duration::ZERO);
}

fn schedule(delay: Duration) {
    if !SCHEDULED.with(|s| s.replace(true)) {
        slint::Timer::single_shot(delay, process_queue);
    }
}

fn process_queue() {
    SCHEDULED.with(|s| s.set(false));
    while let Some(event) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
        let leftover = APP.with(move |cell| match cell.try_borrow_mut() {
            Ok(mut app) => {
                if let Some(app) = app.as_mut() {
                    app.handle(event);
                }
                None
            }
            Err(_) => Some(event),
        });
        if let Some(event) = leftover {
            QUEUE.with(|q| q.borrow_mut().push_front(event));
            schedule(Duration::from_millis(1));
            return;
        }
    }
}

// Entry point

pub fn run() {
    let paths = Paths::detect();
    logging::init(&paths.log());
    log!(
        "Tachyon {} starting; data dir {}",
        update::VERSION,
        paths.root.display()
    );
    log!(
        "pid {}, exe {}, {}",
        std::process::id(),
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        platform::os_version()
    );

    // A URL passed on the command line (e.g. from "open with" or a second launch's forwarding).
    let launch_url = std::env::args().skip(1).find(|a| !a.starts_with('-'));

    // Single instance: a second launch forwards its URL to the first and exits.
    let instance = match platform::acquire_single_instance(&paths.root, launch_url.as_deref()) {
        Ok(Some(guard)) => Rc::new(guard),
        Ok(None) => {
            log!("another Tachyon is running; handed it this launch");
            return;
        }
        Err(e) => {
            log!("single instance: {e}");
            platform::show_error(&format!(
                "Tachyon is already open, but it did not take this {}. Try again in a moment.\n\n{e}",
                if launch_url.is_some() { "link" } else { "window" }
            ));
            return;
        }
    };

    let live_restart = restart::live_restart();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut update_failed = None;
    // Swap only a verified Windows bundle before initializing CEF.
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        match update::apply_staged(&paths.root, &exe) {
            update::Applied::Replaced => {
                log!("installed a staged update; relaunching");
                // Let go of the single-instance mutex first: if the new build got there while we
                // still held it, it would take itself for a second launch and exit.
                drop(instance);
                if let Err(e) = restart::relaunch(&exe, std::env::args_os().skip(1)) {
                    log!("could not launch updated Tachyon: {e}");
                    platform::show_error(&format!(
                        "Tachyon installed its update but could not start again. Open it once \
                         more.\n\n{e}"
                    ));
                }
                return;
            }
            update::Applied::Failed(e) => {
                log!("update not installed: {e}");
                update_failed = Some(e);
            }
            update::Applied::Nothing => {}
        }
    }

    // What goes wrong before the window exists is shown once it does.
    let mut early = Vec::new();
    // An earlier "Make default" picks up what this build registers (such as web file types).
    if let Ok(exe) = std::env::current_exe() {
        match platform::refresh_browser_registration(&exe) {
            Ok(true) => log!("updated the default browser registration"),
            Ok(false) => {}
            Err(e) => early.push(Problem::new(
                notices::Topic::DefaultBrowser,
                "Tachyon could not update its default browser registration, so links from other \
                 apps may not open here. Make default in Settings tries again.",
                e,
            )),
        }
    }

    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    #[cfg(windows)]
    platform::create_singleton_window(|url| {
        post(Event::Ui(
            ANY_WINDOW,
            UiEvent::OpenUrlFromOtherInstance(url),
        ))
    });

    let config = Config::load(&paths.config());
    let vortex = match win::select_backend(config.0.disable_gpu, config.0.merge_mouse_moves) {
        #[cfg(windows)]
        Ok(Some(slint::wgpu_30::WGPUConfiguration::Manual { device, queue, .. })) => {
            Vortex::gpu(device, queue)
        }
        Ok(_) => Vortex::default(),
        Err(e) => {
            log!("cannot start the UI backend: {e}");
            platform::show_error(&format!("Tachyon could not draw its window.\n\n{e}"));
            return;
        }
    };
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            log!("cannot create window: {e}");
            platform::show_error(&format!("Tachyon could not open its window.\n\n{e}"));
            return;
        }
    };
    wire_callbacks(&ui, FIRST_WINDOW, &vortex);
    ui.set_reduced_motion(win::reduced_motion());

    let _ = std::fs::remove_file(paths.cdp_port());
    let _ = std::fs::remove_file(paths.mcp_url());
    let running = paths.running();
    let unclosed = crash::begin(&running);
    let mut app = App::new(
        ui.clone_strong(),
        paths,
        launch_url,
        config,
        vortex,
        live_restart,
    );
    app.recall_last_run(unclosed, update_failed);
    for problem in early {
        app.report(problem);
    }
    APP.with(|cell| *cell.borrow_mut() = Some(app));
    start_mcp_server();
    // Once the event loop runs, after the MCP server so plugins started now get its URL.
    post(Event::LoadPlugins);

    let tick = slint::Timer::default();
    #[cfg(unix)]
    let listener = Rc::downgrade(&instance);
    tick.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(TICK_MS),
        move || {
            #[cfg(unix)]
            if let Some(listener) = listener.upgrade() {
                listener.forward_pending(|url| {
                    post(Event::Ui(
                        ANY_WINDOW,
                        UiEvent::OpenUrlFromOtherInstance(url),
                    ))
                });
            }
            post(Event::Tick)
        },
    );
    slint::Timer::single_shot(Duration::from_millis(20), || post(Event::InitNative));

    // Keep every native parent alive through asynchronous CEF teardown.
    // AppWindow::run() would hide the first window before its views close.
    let ui_failed = match ui.show().and_then(|_| slint::run_event_loop()) {
        Ok(()) => None,
        Err(e) => {
            log!("event loop error: {e}");
            Some(e)
        }
    };

    tick.stop();
    let mut restarting = false;
    let mut display_error = false;
    let mut app = APP.with(|cell| cell.borrow_mut().take());
    if let Some(app) = &mut app {
        // The session it saves brings the agents' tabs back too.
        restarting = app.restart;
        if ui_failed.is_some() && !restarting {
            restarting = restart::restart_after_ui_error(app.started.elapsed());
            display_error = restarting;
            log!(
                "the interface stopped; {}",
                if restarting {
                    "restarting with the saved session"
                } else {
                    "it stopped within its first minute, so not restarting"
                }
            );
        }
        app.shutdown();
    }
    QUEUE.with(|q| q.borrow_mut().clear());
    webview::shutdown_engine();
    if let Some(app) = app {
        app.each_ui(|ui| {
            let _ = ui.hide();
        });
    }
    #[cfg(windows)]
    platform::destroy_singleton_window();
    if display_error {
        crash::end_because(&running, crash::Reason::DisplayError);
    } else {
        crash::end(&running);
    }
    log!("Tachyon exited");
    if restarting {
        // The new process installs any staged update. It must find the mutex free, as above.
        drop(instance);
        if let Err(e) = std::env::current_exe().and_then(|exe| restart::restart(&exe)) {
            log!("cannot restart: {e}");
            platform::show_error(&format!(
                "Tachyon closed to restart but could not start again. Open it once more.\n\n{e}"
            ));
        }
    } else if let Some(e) = ui_failed {
        // The window stopped within its first minute: a restart would likely stop the same way.
        platform::show_error(&format!(
            "Tachyon's window stopped working right after it started, so Tachyon closed instead \
             of starting again.\n\n{e}"
        ));
    }
}

/// Starts the MCP endpoint when it is enabled, and records the URL an LLM client should use.
/// When agents cannot reach it, the user hears so.
fn start_mcp_server() {
    let (enabled, host, port, paths) = APP.with(|cell| {
        let app = cell.borrow();
        let app = app.as_ref().expect("app exists before the event loop runs");
        (
            app.cfg.mcp_enabled,
            app.cfg.mcp_host.clone(),
            app.cfg.mcp_port,
            app.paths.clone(),
        )
    });
    if !enabled {
        return;
    }
    let report = |problem: Problem| {
        APP.with(|cell| {
            if let Some(app) = cell.borrow_mut().as_mut() {
                app.report(problem);
            }
        })
    };
    let host: std::net::IpAddr = host.parse().expect("Config::sanitize validates mcp_host");
    let token = mcp::generate_token();
    let mut key = [0; 32];
    let keyed = getrandom::getrandom(&mut key)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            crate::paths::write_atomic(&paths.root.join("mcp-session.key"), &key)
                .map_err(|e| e.to_string())
        });
    if let Err(e) = keyed {
        report(Problem::new(
            notices::Topic::Agents,
            problems::NO_MCP_SERVER,
            format!("No private session key: {e}"),
        ));
        return;
    }
    match mcp::serve(
        (host, port).into(),
        token.clone(),
        key,
        std::sync::Arc::new(mcp_dispatch),
    ) {
        Ok(mut bound) => {
            // Agents find the address on their own; Settings says why the port is not the one set.
            let busy = (port != 0 && bound.port() != port).then(|| {
                log!(
                    "MCP port {port} was busy, using {} for this run",
                    bound.port()
                );
                format!(
                    "Port {port} was in use, so Tachyon uses {} until it restarts",
                    bound.port()
                )
            });
            // 0.0.0.0 cannot be dialed; a client on this machine reaches it through loopback.
            if bound.ip().is_unspecified() {
                bound.set_ip(match bound.ip() {
                    std::net::IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                    std::net::IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
                });
            }
            let url = format!("http://{bound}/mcp/{token}");
            log!("MCP endpoint listening on {bound}");
            APP.with(|cell| {
                if let Some(app) = cell.borrow_mut().as_mut() {
                    app.mcp_key = Some(key);
                    app.mcp_url = url.clone();
                    let note = busy.unwrap_or_default();
                    app.each_ui(|ui| {
                        ui.set_mcp_url(url.clone().into());
                        ui.set_mcp_port_note(note.clone().into());
                    });
                }
            });
            // The token is new on every run, so write the current URL out for client config.
            if let Err(e) = crate::paths::write_atomic(&paths.mcp_url(), url.as_bytes()) {
                report(Problem::new(
                    notices::Topic::Agents,
                    problems::MCP_NOT_PUBLISHED,
                    format!("{}: {e}", paths.mcp_url().display()),
                ));
            }
        }
        Err(e) => report(Problem::new(
            notices::Topic::Agents,
            problems::NO_MCP_SERVER,
            format!("{host}:{port}: {e}"),
        )),
    }
}

/// Hands theme.toml to one window's Theme: each Slint window has its own.
fn theme_globals(config: &ThemeConfig, g: &Theme) {
    // A color theme.toml gets wrong falls back to the default's.
    let default = ThemeConfig::default();
    let parse = |hex: &str, fallback: &str| -> Color {
        theme::parse_hex_color(hex)
            .or_else(|| theme::parse_hex_color(fallback))
            .map(|(a, r, g, b)| Color::from_argb_u8(a, r, g, b))
            .unwrap_or_default()
    };
    g.set_custom_frame(parse(&config.frame, &default.frame));
    g.set_custom_surface(parse(&config.surface, &default.surface));
    g.set_custom_page(parse(&config.page, &default.page));
    g.set_custom_field(parse(&config.field, &default.field));
    g.set_custom_field_hover(parse(&config.field_hover, &default.field_hover));
    g.set_custom_text(parse(&config.text, &default.text));
    g.set_custom_icon(parse(&config.icon, &default.icon));
    g.set_custom_dim(parse(&config.dim, &default.dim));
    g.set_custom_border(parse(&config.border, &default.border));
    g.set_custom_tab_hover(parse(&config.tab_hover, &default.tab_hover));
    g.set_custom_accent(parse(&config.accent, &default.accent));
    g.set_custom_danger(parse(&config.danger, &default.danger));
    g.set_agent_bg(parse(&config.agent_bg, &default.agent_bg));
    g.set_agent_accent(parse(&config.agent_accent, &default.agent_accent));
    g.set_agent_badge_bg(parse(&config.agent_badge_bg, &default.agent_badge_bg));
    g.set_agent_badge_fg(parse(&config.agent_badge_fg, &default.agent_badge_fg));
    g.set_tab_height(config.tab_height.clamp(28, 52) as f32);
    g.set_toolbar_height(config.toolbar_height.clamp(34, 56) as f32);
    g.set_use_custom(true);
}

fn slot_fields(slot: agent_groups::Slot, label: impl FnOnce() -> SharedString) -> TabData {
    TabData {
        grouped: slot.grouped,
        group_start: slot.group_start,
        group_label: if slot.group_start {
            label()
        } else {
            SharedString::new()
        },
        group_first: slot.group_first as i32,
        group_last: slot.group_last as i32,
        folded: slot.folded,
        icons_before: slot.icons_before as i32,
        lead: slot.lead,
        chip_w: slot.chip_w,
        ..Default::default()
    }
}

/// How the strip's rows go from the tab ids `old` to `new` in one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowChange {
    Same,
    Remove(usize),
    Insert(usize),
    /// A row moved from the first index to the second.
    Move(usize, usize),
    /// More changed than one step: the rows are made again.
    Reset,
}

fn row_change(old: &[i32], new: &[i32]) -> RowChange {
    if old == new {
        return RowChange::Same;
    }
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[head..], &new[head..]);
    let tail = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    let n = a.len();
    match (n, b.len()) {
        (1, 0) => RowChange::Remove(head),
        (0, 1) => RowChange::Insert(head),
        (n, m) if n == m && n >= 2 && a[0] == b[n - 1] && a[1..] == b[..n - 1] => {
            RowChange::Move(head, head + n - 1)
        }
        (n, m) if n == m && n >= 2 && a[n - 1] == b[0] && a[..n - 1] == b[1..] => {
            RowChange::Move(head + n - 1, head)
        }
        _ => RowChange::Reset,
    }
}

fn wire_callbacks(ui: &AppWindow, win: WinId, vortex: &Vortex) {
    vortex.connect(ui);
    desk::connect(ui);
    ui.set_frame_rate_available(cfg!(windows));
    tab_drag::connect(ui);

    let ui_post = move |event: UiEvent| post(Event::Ui(win, event));
    ui.on_downloads_clicked(move || ui_post(UiEvent::Downloads(downloads::Action::Toggle)));
    ui.on_command(move |name| {
        if let Some(s) = shortcuts::from_name(&name) {
            ui_post(UiEvent::Command(s));
        }
    });
    // A key typed while the browser's own UI has the focus: the same table as keys in a page.
    ui.on_shortcut_key(move |text, ctrl, shift, alt, repeat| {
        let Some(s) = shortcuts::from_slint_key(&text, Modifiers { ctrl, shift, alt }) else {
            return false;
        };
        if !repeat || s.repeats() {
            ui_post(UiEvent::Command(s));
        }
        true
    });
    ui.on_toggle_zoom(move || ui_post(UiEvent::ToggleZoom));
    ui.on_select_tab(move |i| ui_post(UiEvent::SelectTab(i.max(0) as usize)));
    ui.on_move_tab(move |from, to| {
        ui_post(UiEvent::MoveTab(from.max(0) as usize, to.max(0) as usize))
    });
    ui.on_tear_off_tab(move |i, x, y| ui_post(UiEvent::TearOffTab(i.max(0) as usize, x, y)));
    ui.on_close_tab(move |i| ui_post(UiEvent::CloseTab(i.max(0) as usize)));
    ui.on_tab_context_menu(move |i| ui_post(UiEvent::TabContextMenu(i.max(0) as usize)));
    ui.on_toggle_tab_mute(move |i| ui_post(UiEvent::ToggleMute(i.max(0) as usize)));
    ui.on_toggle_group(move |i| ui_post(UiEvent::ToggleGroup(i.max(0) as usize)));
    ui.on_group_context_menu(move |i| ui_post(UiEvent::GroupContextMenu(i.max(0) as usize)));
    ui.on_main_menu(move |x, y| ui_post(UiEvent::MainMenu(x, y)));
    ui.on_address_menu(move || ui_post(UiEvent::AddressMenu));
    ui.on_navigate(move |text| ui_post(UiEvent::Navigate(text.into())));
    ui.on_navigate_with(move |text, ctrl, shift, alt| {
        ui_post(UiEvent::NavigateWith {
            text: text.into(),
            ctrl,
            shift,
            alt,
        })
    });
    ui.on_open_internal(move |page| {
        if let Some(url) = internal_url(page) {
            ui_post(UiEvent::OpenUrl(url.into()));
        }
    });
    ui.on_open_url(move |url| ui_post(UiEvent::OpenUrl(url.into())));
    ui.on_open_url_new_tab(move |url, link| ui_post(UiEvent::OpenUrlNewTab(url.into(), link)));
    ui.on_switch_to_tab(move |id| ui_post(UiEvent::SwitchToTab(id.max(0) as TabId)));
    ui.on_navigation_menu(move |forward| ui_post(UiEvent::NavigationMenu(forward)));
    ui.on_go_back(move || ui_post(UiEvent::Command(Shortcut::Back)));
    ui.on_go_forward(move || ui_post(UiEvent::Command(Shortcut::Forward)));
    ui.on_reload(move || ui_post(UiEvent::Command(Shortcut::Reload)));
    ui.on_stop(move || ui_post(UiEvent::Command(Shortcut::Stop)));
    ui.on_address_edited(move |text| ui_post(UiEvent::AddressEdited(text.into())));
    ui.on_find_edited(move |text| ui_post(UiEvent::FindEdited(text.into())));
    ui.on_find_step(move |forward| ui_post(UiEvent::FindStep(forward)));
    ui.on_close_find(move || ui_post(UiEvent::CloseFind));
    ui.on_address_focus_changed(move |focused| ui_post(UiEvent::AddressFocus(focused)));
    ui.on_close_suggestions(move || ui_post(UiEvent::CloseSuggestions));
    ui.on_show_page(move |page| ui_post(UiEvent::ShowPage(page)));
    ui.on_remove_bookmark(move |i| ui_post(UiEvent::RemoveBookmark(i.max(0) as usize)));
    ui.on_save_bookmark(move |i, title, url, folder| {
        ui_post(UiEvent::SaveBookmark {
            index: i.max(0) as usize,
            title: title.into(),
            url: url.into(),
            folder: folder.into(),
        })
    });
    ui.on_bookmark_menu(move |i| ui_post(UiEvent::BookmarkMenu(i.max(0) as usize)));
    ui.on_bookmark_folder_menu(move |path, x, y, w, h| {
        ui_post(UiEvent::BookmarkFolderMenu(path.into(), [x, y, w, h]))
    });
    ui.on_bookmark_overflow_menu(move |first, x, y, w, h| {
        ui_post(UiEvent::BookmarkOverflowMenu(
            first.max(0) as usize,
            [x, y, w, h],
        ))
    });
    ui.on_bookmark_folder_context_menu(move |path| {
        ui_post(UiEvent::BookmarkFolderContextMenu(path.into()))
    });
    ui.on_move_bar_item(move |from, to| {
        ui_post(UiEvent::MoveBarItem(
            from.max(0) as usize,
            to.max(0) as usize,
        ))
    });
    ui.on_history_search(move |q| ui_post(UiEvent::HistorySearch(q.into())));
    ui.on_remove_history(move |url| ui_post(UiEvent::RemoveHistory(url.into())));
    ui.on_clear_history(move || ui_post(UiEvent::ClearHistory));
    ui.on_install_extension(move |url| ui_post(UiEvent::InstallExtension(url.into())));
    ui.on_toggle_extension(move |id, enabled| {
        ui_post(UiEvent::ToggleExtension(id.into(), enabled))
    });
    ui.on_remove_extension(move |id| ui_post(UiEvent::RemoveExtension(id.into())));
    ui.on_open_extensions_folder(move || ui_post(UiEvent::OpenExtensionsFolder));
    ui.on_reload_extensions(move || ui_post(UiEvent::ReloadExtensions));
    ui.on_toggle_plugin(move |id, on| ui_post(UiEvent::TogglePlugin(id.into(), on)));
    ui.on_open_plugin_folder(move |id| ui_post(UiEvent::OpenPluginFolder(id.into())));
    ui.on_reload_plugins(move || ui_post(UiEvent::ReloadPlugins));
    ui.on_open_data_folder(move || ui_post(UiEvent::OpenDataFolder));
    ui.on_open_log_file(move || ui_post(UiEvent::OpenLogFile));
    ui.on_edit_blocklist(move || ui_post(UiEvent::EditBlocklist));
    ui.on_set_chromium_feature(move |key, on| ui_post(UiEvent::SetChromiumFeature(key.into(), on)));
    ui.on_open_blocked_once(move || ui_post(UiEvent::OpenBlockedOnce));
    ui.on_always_allow_blocked(move || ui_post(UiEvent::AlwaysAllowBlocked));
    ui.on_cert_error_go_back(move || ui_post(UiEvent::CertErrorGoBack));
    ui.on_cert_error_proceed(move || ui_post(UiEvent::CertErrorProceed));
    ui.on_page_info(move |x, y, w, h| ui_post(UiEvent::PageInfo([x, y, w, h])));
    ui.on_edit_theme(move || ui_post(UiEvent::EditTheme));
    ui.on_edit_user_css(move || ui_post(UiEvent::EditUserCss));
    ui.on_reload_theme(move || ui_post(UiEvent::Command(Shortcut::ReloadTheme)));
    ui.on_make_default_browser(move || ui_post(UiEvent::MakeDefaultBrowser));
    ui.on_restart_to_update(move || ui_post(UiEvent::RestartApp));
    ui.on_restart_app(move || ui_post(UiEvent::RestartApp));
    ui.on_check_update(move || ui_post(UiEvent::CheckUpdate));
    ui.on_save_settings(move |s| ui_post(UiEvent::SaveSettings(s)));
    ui.on_dismiss_notice(move |id| ui_post(UiEvent::DismissNotice(id)));
    ui.on_answer_unresponsive(move |terminate| ui_post(UiEvent::AnswerUnresponsive(terminate)));
    ui.on_answer_site_prompt(move |id, answer| ui_post(UiEvent::SitePrompt(id, answer)));
    ui.on_set_permission(move |row, answer| ui_post(UiEvent::SetPermission(row, answer)));
    ui.on_answer_protocol_prompt(move |id, answer| {
        // Slint has no 64-bit integer, so the ID crosses it as text. No prompt has ID 0.
        ui_post(UiEvent::ProtocolPrompt(id.parse().unwrap_or(0), answer))
    });
    ui.on_remove_protocol_allow(move |origin, scheme| {
        ui_post(UiEvent::RemoveProtocolAllow(origin.into(), scheme.into()))
    });
    ui.on_clear_protocol_allows(move || ui_post(UiEvent::ClearProtocolAllows));
    ui.on_answer_autofill_prompt(move |answer| ui_post(UiEvent::AutofillPrompt(answer)));
    ui.on_autofill_prompt_username_edited(move |name| {
        ui_post(UiEvent::AutofillPromptUsername(name.into()))
    });
    ui.on_passwords_menu(move |x, y, w, h| ui_post(UiEvent::PasswordsMenu([x, y, w, h])));
    ui.on_answer_auth(move |id, submit, username, password| {
        post(Event::AuthAnswer(
            win,
            id,
            submit.then(|| (username.into(), password.into())),
        ));
    });
    ui.on_set_site_notifications(move |origin, allowed| {
        ui_post(UiEvent::SiteNotifications(origin.into(), Some(allowed)))
    });
    ui.on_forget_site_notifications(move |origin| {
        ui_post(UiEvent::SiteNotifications(origin.into(), None))
    });
    ui.on_copy_notice_details(move |id| ui_post(UiEvent::CopyNoticeDetails(id)));
    ui.on_content_geometry_changed(move || ui_post(UiEvent::GeometryChanged));
    ui.on_toggle_devtools(move || ui_post(UiEvent::Command(Shortcut::ToggleDevtools)));
    ui.on_devtools_dock_to(move |side| ui_post(UiEvent::DockDevtools(side)));
    ui.on_minimize_window(move || ui_post(UiEvent::MinimizeWindow));
    ui.on_toggle_maximize_window(move || ui_post(UiEvent::ToggleMaximizeWindow));
    ui.on_close_window(move || ui_post(UiEvent::CloseWindow));
    ui.on_refresh_import(move || ui_post(UiEvent::RefreshImport));
    ui.on_import_run(move |bookmarks, history| ui_post(UiEvent::ImportRun { bookmarks, history }));
    ui.on_import_passwords_csv(move || ui_post(UiEvent::ImportPasswordsCsv));
    ui.on_password_search(move |q| ui_post(UiEvent::PasswordSearch(q.into())));
    ui.on_autofill_tab_changed(move |tab| ui_post(UiEvent::AutofillTabChanged(tab)));
    ui.on_toggle_password(move |id| ui_post(UiEvent::ToggleReveal(id.into())));
    ui.on_copy_password(move |id| ui_post(UiEvent::CopyPassword(id.into())));
    ui.on_toggle_card(move |id| ui_post(UiEvent::ToggleReveal(id.into())));
    ui.on_copy_card(move |id| ui_post(UiEvent::CopyCard(id.into())));
    ui.on_copy_address(move |id| ui_post(UiEvent::CopyAddress(id.into())));
    ui.on_toggle_autofill_tier(move |id| ui_post(UiEvent::ToggleAutofillTier(id.into())));
    ui.on_delete_autofill_entry(move |id| ui_post(UiEvent::DeleteAutofillEntry(id.into())));
    ui.on_start_autofill_add(move || ui_post(UiEvent::StartAutofillAdd));
    ui.on_start_autofill_edit(move |id| ui_post(UiEvent::StartAutofillEdit(id.into())));
    ui.on_save_autofill_edit(move || ui_post(UiEvent::SaveAutofillEdit));
    ui.on_cancel_autofill_edit(move || ui_post(UiEvent::CancelAutofillEdit));
    ui.on_remove_never_save_site(move |site| ui_post(UiEvent::RemoveNeverSaveSite(site.into())));
    // Alt+F4, or "close window" from the taskbar or Task Manager: App closes the window (and
    // quits after the last one), so the window stays up until then.
    ui.window().on_close_requested(move || {
        post(Event::Ui(win, UiEvent::SystemCloseWindow));
        slint::CloseRequestResponse::KeepWindowShown
    });
}

// MCP bridge
//
// The MCP server runs on its own thread, but CEF may only be touched on the UI thread, so
// every call hops across with `invoke_from_event_loop` and waits for the answer on a channel.

pub(super) type McpAnswer = std::sync::mpsc::Sender<Result<serde_json::Value, String>>;

enum CancelState {
    Pending,
    Recorded(TabId, i32),
    Cancelled,
}

#[derive(Clone)]
pub(super) struct McpCancel(Arc<std::sync::Mutex<CancelState>>);

impl Default for McpCancel {
    fn default() -> Self {
        Self(Arc::new(std::sync::Mutex::new(CancelState::Pending)))
    }
}

impl McpCancel {
    /// Returns false if the caller already timed out before dispatch began.
    fn begin_dispatch(&self) -> bool {
        let Ok(slot) = self.0.lock() else {
            return true;
        };
        !matches!(*slot, CancelState::Cancelled)
    }

    /// Records the CDP call for timeout cleanup. Returns false if the caller
    /// already timed out, in which case the UI thread must cancel it now.
    pub(super) fn record(&self, tab: TabId, cdp_id: i32) -> bool {
        let Ok(mut slot) = self.0.lock() else {
            return true;
        };
        if matches!(*slot, CancelState::Pending) {
            *slot = CancelState::Recorded(tab, cdp_id);
            true
        } else {
            false
        }
    }

    /// Marks the request cancelled and returns any already-recorded CDP call to drop.
    fn cancel(&self) -> Option<(TabId, i32)> {
        let mut slot = self.0.lock().ok()?;
        match std::mem::replace(&mut *slot, CancelState::Cancelled) {
            CancelState::Recorded(tab, cdp_id) => Some((tab, cdp_id)),
            CancelState::Pending | CancelState::Cancelled => None,
        }
    }
}

fn wait_mcp_reply(
    rx: &std::sync::mpsc::Receiver<Result<serde_json::Value, String>>,
    timeout: Duration,
    dispatched: &std::sync::atomic::AtomicBool,
) -> (Result<serde_json::Value, String>, bool) {
    match rx.recv_timeout(timeout) {
        Ok(reply) => (reply, false),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (
            Err(format!(
                "Browser did not respond within {}s",
                timeout.as_secs()
            )),
            true,
        ),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let message = if dispatched.load(std::sync::atomic::Ordering::Acquire) {
                "Browser response channel closed before replying"
            } else {
                "Browser closed the request before dispatching it to the UI thread"
            };
            (Err(message.to_string()), false)
        }
    }
}

fn call_runs_after_timeout(call: &mcp::Call) -> bool {
    matches!(call, mcp::Call::Agent(cmd) if cmd.op.runs_after_timeout())
}

fn mcp_cancel_for(call: &mcp::Call) -> Option<McpCancel> {
    (!call_runs_after_timeout(call)).then(McpCancel::default)
}

fn mcp_dispatch(call: mcp::Call) -> Result<serde_json::Value, String> {
    let timeout = match &call {
        mcp::Call::Agent(mcp::agent::Command {
            op: mcp::agent::Op::CanvasRead(_),
            ..
        }) => 70,
        // The user has this long to answer, and the agent then hears that they did not.
        mcp::Call::Agent(mcp::agent::Command {
            op: mcp::agent::Op::RequestApproval(_, seconds),
            ..
        }) => seconds + 15,
        mcp::Call::Agent(mcp::agent::Command {
            op: mcp::agent::Op::Autofill(args),
            ..
        }) => autofill_ui::approval_timeout(args).unwrap_or(mcp::agent::APPROVAL_SECONDS) + 15,
        _ => 30,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel = mcp_cancel_for(&call);
    let dispatched_ui = dispatched.clone();
    let cancel_ui = cancel.clone();
    slint::invoke_from_event_loop(move || {
        if cancel_ui.as_ref().is_some_and(|c| !c.begin_dispatch()) {
            return;
        }
        let answered = APP.with(|cell| match cell.try_borrow_mut() {
            Ok(mut app) => match app.as_mut() {
                Some(app) => {
                    // Calls that name no tab act on the window the user is in.
                    let focused = app.focused;
                    app.enter(focused);
                    dispatched_ui.store(true, std::sync::atomic::Ordering::Release);
                    app.dispatch_mcp_call(call, tx.clone(), cancel_ui.as_ref());
                    true
                }
                None => false,
            },
            Err(_) => false,
        });
        if !answered {
            let _ = tx.send(Err("Browser is not ready yet".into()));
        }
    })
    .map_err(|e| format!("Could not dispatch to browser UI thread: {e}"))?;
    // Long enough for a page to load and a script to run, short enough not to hang the model.
    let (result, timed_out) = wait_mcp_reply(&rx, Duration::from_secs(timeout), &dispatched);
    if timed_out {
        if let Some((tab, cdp_id)) = cancel.and_then(|c| c.cancel()) {
            // Queue through process_queue so cleanup retries if APP is currently borrowed.
            let _ = slint::invoke_from_event_loop(move || {
                post(Event::CancelPendingCdp(tab, cdp_id));
            });
        }
    }
    result
}

/// An event as the log shows it: in full, or only its name when its fields are typed text or
/// URLs that should not be written down.
fn describe(event: &impl std::fmt::Debug, full: bool) -> String {
    let text = format!("{event:?}");
    if full {
        text.chars().take(300).collect()
    } else {
        text[..text.find([' ', '(', '{']).unwrap_or(text.len())].to_string()
    }
}

// App state

struct Tab {
    id: TabId,
    // Apply the URL selection once. Switching away saves the user's selection.
    pending_section: Option<SettingsSection>,
    url: String,
    title: String,
    pinned: bool,
    last_active_ms: u64,
    loading: bool,
    can_back: bool,
    can_forward: bool,
    view: Option<WebView>,
    /// A controller is being created for this tab.
    creating: bool,
    suspending: bool,
    suspended: bool,
    last_resume: Option<tabs::Resume>,
    /// The tab whose page opened this one (window.open / target=_blank).
    opener: Option<TabId>,
    /// Chrome's opener on the strip: the tab this one was opened from, which decides where the
    /// next tab opened from there goes and which tab comes up when this one closes. Forgotten
    /// once the user goes on to other tabs.
    strip_opener: Option<TabId>,
    /// Forget `strip_opener` as soon as another tab comes up: a new tab opened at the end to look
    /// something up returns to its tab only if it is closed right away.
    opener_until_switch: bool,
    /// Last URL written to history, so a reload or repeated event is not counted twice.
    recorded_url: String,
    /// The site icon, if known (empty image otherwise).
    favicon: Image,
    /// A private tab: in-memory profile, and nothing is written to history or the session.
    private: bool,
    /// Opened by an AI agent (MCP / CDP): tinted in the tab bar, and saved with the session
    /// together with its owner (see `restart`).
    agent: bool,
    work: agent::Activity,
    /// The agent session that opened it, which its tab group is keyed by; empty for an agent that
    /// gave none.
    group: String,
    /// An agent's tab the user dragged out of its group: still the agent's, drawn as a plain tab.
    loose: bool,
    /// Memory of the renderers running this tab, from the last measurement; 0 when unknown.
    bytes: u64,
    /// The page last reported, when it went to the background, that it holds text the user
    /// has not sent.
    unsaved: bool,
    /// The page plays sound (even while muted).
    audible: bool,
    /// When the page last stopped playing sound; `None` if it has not since it loaded.
    sound_stopped_ms: Option<u64>,
    /// The user muted the tab; outlives its WebView, like its URL.
    muted: bool,
    /// Its page process stopped while the tab was in the background; the strip marks it until
    /// the page loads again.
    crashed: bool,
    /// The page's renderer is currently unresponsive (hang monitor fired).
    unresponsive: bool,
    /// The user chose Exit page on an unresponsive prompt; cleared by explicit Reload/Navigate/
    /// Back/Forward so `RendererGone` leaves the tab stopped instead of auto-reloading in a loop.
    exited_unresponsive: bool,
    /// Find in page: what the bar looks for, while it is open over this tab.
    find: Option<String>,
    /// Matches found so far (-1 before anything was looked for) and the selected one, from 1.
    find_count: i32,
    find_active: i32,
    /// The site in this tab asked to show notifications and waits for the user's answer: its origin.
    notify_ask: Option<String>,
    /// Pending confirmation to open an external app / custom protocol link on this tab.
    protocol_prompt: Option<crate::external_protocol::PendingPrompt>,
    /// What the page's forms showed: a captured entry to save, and whether they take a login.
    autofill: autofill_ui::TabAutofill,
    /// What the site in an agent's tab notified or asked for, for the agent's tool results.
    notify_notes: VecDeque<serde_json::Value>,
    _toasts: site_notify::TabToasts,
    /// The ad blocker's side of this tab: sites opened once, and what its page had blocked.
    /// Outlives its WebView, like its URL.
    blocks: Arc<TabBlocks>,
    /// Main-frame HTTP status code from the last completed document load.
    http_status: Option<i32>,
    /// The site the ad blocker kept this tab from opening, shown until the tab moves on.
    blocked: Option<BlockedSite>,
    /// Pending invalid/self-signed HTTPS certificate warning for this tab.
    cert_error: Option<CertErrorState>,
    /// Each private view owns its own in-memory request context.
    private_cert_hosts: BTreeSet<String>,
}

impl Tab {
    fn new(id: TabId, url: String, title: String) -> Self {
        Self {
            id,
            pending_section: settings_section(&url),
            url,
            title,
            pinned: false,
            last_active_ms: 0,
            loading: false,
            can_back: false,
            can_forward: false,
            view: None,
            creating: false,
            suspended: false,
            suspending: false,
            last_resume: None,
            opener: None,
            strip_opener: None,
            opener_until_switch: false,
            recorded_url: String::new(),
            favicon: Image::default(),
            private: false,
            agent: false,
            work: agent::Activity::default(),
            group: String::new(),
            loose: false,
            bytes: 0,
            unsaved: false,
            audible: false,
            sound_stopped_ms: None,
            muted: false,
            crashed: false,
            unresponsive: false,
            exited_unresponsive: false,
            find: None,
            find_count: -1,
            find_active: 0,
            notify_ask: None,
            protocol_prompt: None,
            autofill: autofill_ui::TabAutofill::default(),
            notify_notes: VecDeque::new(),
            _toasts: site_notify::TabToasts(id),
            blocks: Arc::default(),
            http_status: None,
            blocked: None,
            cert_error: None,
            private_cert_hosts: BTreeSet::new(),
        }
    }

    fn navigate_view(&mut self) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| !view.navigate(&self.url))
        {
            self.loading = false;
            self.work.load_error = Some("Cannot navigate: CEF has no main frame".into());
        }
    }

    /// Lets go of the WebView and of everything that only lived in its page.
    fn drop_view(&mut self) {
        self.view = None;
        self.suspended = false;
        self.suspending = false;
        self.loading = false;
        self.http_status = None;
        self.bytes = 0;
        self.unsaved = false;
        self.audible = false;
        self.sound_stopped_ms = None;
        self.find_count = -1;
        self.unresponsive = false;
        self.cert_error = None;
        self.private_cert_hosts.clear();
    }

    /// Whether `ensure_view` may create a WebView for this tab right now.
    fn can_ensure_view(&self) -> bool {
        !self.is_resident() && !self.exited_unresponsive && page_of(&self.url) == Page::Web
    }

    /// Handles renderer loss, distinguishing a user-initiated Exit page from an unexpected crash.
    fn on_renderer_gone(&mut self, is_active: bool) -> RendererGoneOutcome {
        self.drop_view();
        if self.exited_unresponsive {
            return RendererGoneOutcome::UserExited;
        }
        if is_active {
            RendererGoneOutcome::ReloadCrashed
        } else {
            self.crashed = true;
            RendererGoneOutcome::MarkBackgroundCrashed
        }
    }

    fn clear_exited_unresponsive(&mut self) {
        self.exited_unresponsive = false;
    }

    /// Whether the page played sound, for the log lines that say why a tab was frozen or unloaded.
    fn sound(&self, now_ms: u64) -> String {
        match (self.audible, self.sound_stopped_ms) {
            (true, _) => "playing sound".into(),
            (false, Some(ms)) => format!("sound stopped {}s ago", now_ms.saturating_sub(ms) / 1000),
            (false, None) => "no sound".into(),
        }
    }

    /// Which site the tab shows, for the log: the host only, and nothing of a private tab's.
    fn site(&self) -> String {
        if self.private {
            "private".into()
        } else if self.url.is_empty() {
            "new tab".into()
        } else if page_of(&self.url) != Page::Web {
            self.url.clone()
        } else {
            url_input::host_of(&self.url)
                .unwrap_or_else(|| self.url.split(':').next().unwrap_or("").to_string())
        }
    }

    fn is_resident(&self) -> bool {
        self.view.is_some() || self.creating
    }

    fn residency(&self) -> Residency {
        if !self.is_resident() {
            Residency::Discarded
        } else if self.suspended {
            Residency::Suspended
        } else {
            Residency::Live
        }
    }

    fn resume(&mut self, cause: ResumeCause) {
        if self.suspended || self.suspending {
            if let Some(view) = &self.view {
                // Cancelling a pending freeze isn't a confirmed wake.
                view.resume(self.id, self.suspended.then_some(cause));
            }
            self.suspending = false;
            self.suspended = false;
        }
    }

    fn agent_state(&self) -> AgentState {
        if self.work.busy() {
            AgentState::Running
        } else if !self.agent {
            AgentState::None
        } else if self.work.direct_cdp
            || self.work.canvas
            || !self.muted
            || self.creating
            || self.loading
        {
            AgentState::Running
        } else {
            AgentState::Idle
        }
    }

    fn background_visibility(&self) -> PageVisibility {
        // Native tools bracket their work with Begin/End. A legacy CDP client
        // drives its own pages directly, so we can't tell when it needs frames.
        if self.agent && (self.work.needs_frames() || self.work.direct_cdp) {
            PageVisibility::Covered
        } else {
            PageVisibility::Background
        }
    }
}

/// UI lists shared by all windows.
#[derive(Default)]
struct Models {
    bookmarks: Rc<VecModel<LinkData>>,
    bar: Rc<VecModel<BarItemData>>,
    history: Rc<VecModel<LinkData>>,
    top_sites: Rc<VecModel<LinkData>>,
    extensions: Rc<VecModel<ExtensionData>>,
    import_profiles: Rc<VecModel<ImportProfileData>>,
    passwords: Rc<VecModel<PasswordData>>,
    cards: Rc<VecModel<CardData>>,
    addresses: Rc<VecModel<AddressData>>,
    never_save_sites: Rc<VecModel<SharedString>>,
    notices: Rc<VecModel<NoticeData>>,
    plugins: Rc<VecModel<PluginData>>,
    notify_sites: Rc<VecModel<SiteData>>,
    protocol_sites: Rc<VecModel<ProtocolSiteData>>,
    permissions: Rc<VecModel<PermissionData>>,
}

impl Models {
    fn bind_shared(&self, ui: &AppWindow) {
        ui.set_bar_items(ModelRc::from(self.bar.clone()));
        ui.set_top_sites(ModelRc::from(self.top_sites.clone()));
        ui.set_extensions(ModelRc::from(self.extensions.clone()));
        ui.set_plugins(ModelRc::from(self.plugins.clone()));
        ui.set_import_profiles(ModelRc::from(self.import_profiles.clone()));
        ui.set_password_items(ModelRc::from(self.passwords.clone()));
        ui.set_card_items(ModelRc::from(self.cards.clone()));
        ui.set_address_items(ModelRc::from(self.addresses.clone()));
        ui.set_never_save_sites(ModelRc::from(self.never_save_sites.clone()));
        ui.set_notices(ModelRc::from(self.notices.clone()));
        ui.set_notify_sites(ModelRc::from(self.notify_sites.clone()));
        ui.set_protocol_sites(ModelRc::from(self.protocol_sites.clone()));
        ui.set_permissions(ModelRc::from(self.permissions.clone()));
    }
}

/// One browser window, whether current or parked (see `App::enter`).
struct WindowSlot {
    win: WinId,
    ui: AppWindow,
    hwnd: Option<NativeWindow>,
    tabs_model: Rc<VecModel<TabData>>,
    suggestions_model: Rc<VecModel<SuggestionData>>,
    tabs: Vec<Tab>,
    active: usize,
    suggestions_open: bool,
    address_focused: bool,
    /// The user typed into the address bar since it last showed the tab's URL.
    address_edited: bool,
    minimized: bool,
    /// Completely covered by opaque windows above it or on another virtual desktop.
    occluded: bool,
    /// When the window became minimized or completely occluded.
    hidden_since_ms: Option<u64>,
    /// The active page asked for full screen (a video player).
    page_fullscreen: bool,
    /// The user pressed F11.
    user_fullscreen: bool,
    huds: hud::Huds,
    window_state: Option<WindowState>,
    /// Last non-empty web content viewport so hidden or minimized tabs never shrink to 1x1.
    last_web_bounds: Option<Bounds>,
    /// Last native state logged, to skip repeated entries.
    logged_window_state: Option<win::WindowStateSnapshot>,
    init_attempts: u32,
    /// The docked DevTools WebView, once attached.
    devtools_view: Option<WebView>,
    devtools_creating: bool,
    devtools_generation: u64,
    pending_devtools_url: Option<String>,
    /// The tab the docked DevTools inspect.
    devtools_tab: TabId,
    /// Pointer offset in physical pixels from a torn-off window's top left until
    /// its native window can follow the pointer.
    tear_grab: Option<(i32, i32)>,
}

impl WindowSlot {
    fn new(id: WinId, ui: AppWindow) -> Self {
        let tabs_model = Rc::new(VecModel::default());
        let suggestions_model = Rc::new(VecModel::default());
        ui.set_tabs(ModelRc::from(tabs_model.clone()));
        ui.set_suggestions(ModelRc::from(suggestions_model.clone()));
        Self {
            win: id,
            ui,
            hwnd: None,
            tabs_model,
            suggestions_model,
            tabs: Vec::new(),
            active: 0,
            suggestions_open: false,
            address_focused: false,
            address_edited: false,
            minimized: false,
            occluded: false,
            hidden_since_ms: None,
            page_fullscreen: false,
            user_fullscreen: false,
            huds: hud::Huds::default(),
            window_state: None,
            last_web_bounds: None,
            logged_window_state: None,
            init_attempts: 0,
            devtools_view: None,
            devtools_creating: false,
            devtools_generation: 0,
            pending_devtools_url: None,
            devtools_tab: 0,
            tear_grab: None,
        }
    }
}

/// Where the strip draws its first tab, from the window's top-left corner (app.slint: the strip's
/// `start` plus the tab's 3px inset, and 4px down), logical pixels.
const FIRST_TAB_ORIGIN: (f32, f32) = (8.0, 4.0);

/// A setter for what every window shows alike (a page's message, the update state, a notice): App
/// sets it on all windows, so the page reads the same in each.
macro_rules! shared_property {
    ($name:ident: SharedString) => {
        fn $name(&self, value: SharedString) {
            self.each_ui(|ui| ui.$name(value.clone()));
        }
    };
    ($name:ident: bool) => {
        fn $name(&self, value: bool) {
            self.each_ui(|ui| ui.$name(value));
        }
    };
}

struct App {
    current: WindowSlot,
    parked: Vec<WindowSlot>,
    /// The window the user is in: events that name no window go there.
    focused: WinId,
    next_win: WinId,
    paths: Paths,
    cfg: Config,
    vortex: Vortex,
    theme: ThemeConfig,
    user_css_script: Option<String>,
    engine_starting: bool,
    /// The Chromium switches the running engine started with, to tell what needs a restart.
    engine_chromium: Option<std::collections::BTreeMap<String, bool>>,
    /// How many times a second pages were drawn on the fastest monitor when the engine started.
    page_hz: u32,
    models: Models,
    env: Option<CefEnvironment>,
    blocklist: Arc<Blocklist>,
    next_id: TabId,
    /// This run's first tab ID, and the IDs the run before it handed out (see `restart`).
    first_id: TabId,
    last_run: Option<std::ops::Range<TabId>>,
    /// Closed tabs for Ctrl+Shift+T, and where each was.
    closed: Vec<(SessionTab, usize)>,
    /// Recently closed agent tab IDs and their owning session, so close/read errors
    /// distinguish an already-closed tab from a stale pre-restart or unknown ID.
    closed_tabs: std::collections::VecDeque<(TabId, String)>,
    /// Session-only certificate warnings shared by ordinary tabs across windows.
    bypassed_cert_hosts: BTreeSet<String>,
    bookmarks: Bookmarks,
    history: History,
    zoom: ZoomLevels,
    /// What find in page last looked for, outside private tabs: a new find bar starts with it,
    /// as in Chrome.
    last_find: String,
    history_query: String,
    usage: memory::Usage,
    memory_sampler: memory::Sampler,
    /// Keep per-page measurements warm briefly for agents polling list_tabs.
    sample_tasks_until_ms: u64,
    started: Instant,
    last_save_ms: u64,
    session_dirty: bool,
    /// Set when the browser is quitting because its last tab was closed: the next start is blank.
    forget_session: bool,
    /// A store download is in flight; the install button stays disabled until it lands.
    extension_installing: bool,
    status_message: String,
    status_message_ms: u64,
    /// The window the status message is about.
    status_window: WinId,
    favicons: Rc<RefCell<FaviconCache>>,
    system_memory_free: u64,
    system_memory_total: u64,
    /// The browser's share of the machine's CPU over the last tick; `None` before the second.
    cpu_percent: Option<f64>,
    /// Detected browser profiles for the import page, in UI order.
    import_profiles: Vec<Profile>,
    /// Tachyon's encrypted autofill store, dropdown popup, and agent fill coordinator.
    autofill: autofill_ui::AutofillState,
    /// Tabs whose DevTools the user left open. Like Chrome they come back with the tab, but only
    /// the tab in front has a DevTools WebView: one per tab would cost a renderer each.
    devtools_tabs: HashSet<TabId>,
    /// Agent tab groups by their agent session's key, shared by every window.
    agent_groups: HashMap<String, AgentGroup>,
    canvas_archive: Option<canvas::Archive>,
    flushes: canvas::Flushes,
    pending_canvases: Vec<(String, String)>,
    /// Group chips' slot widths by label, each measured once.
    chip_widths: RefCell<HashMap<String, f32>>,
    /// The bookmark editor window, made on first use and kept, hidden, for the next one.
    bookmark_editor: Option<BookmarkEditor>,
    /// The browser window the editor was made over, which owns it.
    editor_owner: Option<NativeWindow>,
    /// The window the editor is open for.
    editor_window: WinId,
    /// The bookmark the editor shows: its index and URL as it opened, in case the list changed.
    editing_bookmark: Option<(usize, String)>,
    /// The ⋮ menu's window.
    menu: Menu,
    /// Agents' requests to use the browser, waiting for the user on screen.
    approvals: approval::Approvals,
    /// The MCP endpoint URL, when the server is running.
    mcp_url: String,
    last_tick_ms: u64,
    /// Start again once the event loop ends, so a downloaded update gets installed.
    restart: bool,
    /// An update check (and download) is running in the background.
    update_checking: bool,
    /// Restart once the running update check is done, into what it downloaded if anything.
    restart_when_checked: bool,
    /// When the last update check reported back, and the newest release it named.
    update_seen: Option<Instant>,
    latest_release: Option<String>,
    latest_release_commit: Option<String>,
    /// Commit of the downloaded release staged for the next restart, when known.
    downloaded_commit: Option<String>,
    /// When the user last closed the notice that offered "Restart now".
    update_notice_closed: Option<Instant>,
    /// How the last run ended, when it did not close.
    previous_run: Option<crash::LastRun>,
    /// The notices under the toolbar, the same in every window.
    notices: notices::Notices,
    /// What could not be saved, until it saves again.
    unsaved: problems::Unsaved,
    /// The user's answers about site notifications, and those from private tabs, kept only in memory.
    notify: crate::notifications::Decisions,
    notify_private: crate::notifications::Decisions,
    /// Saved `(origin, scheme)` external protocol allowlist, and private-tab in-memory choices.
    protocols: crate::external_protocol::Allowlist,
    protocols_private: crate::external_protocol::Allowlist,
    private_permissions: webview::permissions::Decisions,
    /// Sites whose push messages the user heard about this run.
    push_told: HashSet<String>,
    /// Why the last notification could not be shown, said once a run.
    toast_error: Option<String>,
    /// Page downloads still running, by id.
    downloads_running: HashMap<u64, downloads::Audience>,
    download_history: VecDeque<agent::Download>,
    downloads: downloads::Downloads,
    /// The MCP server's key for this run, which signs the plugins' sessions.
    mcp_key: Option<[u8; 32]>,
    plugins: crate::plugins::Host,
    /// Tabs opened since the plugins last heard, by ID.
    plugin_opened: Vec<TabId>,
    /// The plugin commands of the open ⋮ menu: plugin ID and command ID, by line.
    plugin_menu: Vec<(String, String)>,
}

// Window handlers operate on the slot selected by App::enter.
impl std::ops::Deref for App {
    type Target = WindowSlot;

    fn deref(&self) -> &WindowSlot {
        &self.current
    }
}

impl std::ops::DerefMut for App {
    fn deref_mut(&mut self) -> &mut WindowSlot {
        &mut self.current
    }
}

impl App {
    fn new(
        ui: AppWindow,
        paths: Paths,
        launch_url: Option<String>,
        config: (Config, Vec<String>),
        vortex: Vortex,
        live_restart: bool,
    ) -> Self {
        let (cfg, cfg_problems) = config;
        logging::set_level(Level::from_name(&cfg.log_level));
        let models = Models::default();
        models.bind_shared(&ui);
        // ListView requests only the rows it displays. Keep decoded icons in
        // the bounded cache, not pinned in every row of a large library.
        let favicons = Rc::new(RefCell::new(FaviconCache::new(paths.root.join("favicons"))));
        let links = |rows: &Rc<VecModel<LinkData>>| {
            use slint::ModelExt;
            let icons = favicons.clone();
            ModelRc::new(rows.clone().map(move |mut row| {
                row.favicon = icons.borrow_mut().get(&row.url).unwrap_or_default();
                row
            }))
        };
        ui.set_bookmark_items(links(&models.bookmarks));
        ui.set_history_items(links(&models.history));
        ui.set_app_version(update::VERSION.into());
        ui.set_search_hint(url_input::search_hint(&cfg.search_url).into());

        let (theme, theme_error) = match ThemeConfig::load(&paths.theme()) {
            Ok(t) => (t, None),
            Err(e) => (ThemeConfig::default(), Some(e)),
        };
        let mut unreadable = Vec::new();
        let user_css_script = theme::load_user_css_script(&paths.user_css());
        let plugins = plugin_host::host(&paths);
        let notify = crate::notifications::Decisions::load(&paths.root.join("notifications.json"));
        let protocols =
            crate::external_protocol::Allowlist::load(&paths.root.join("external-protocols.json"));
        let mut app = Self {
            bypassed_cert_hosts: BTreeSet::new(),
            blocklist: Arc::new(Blocklist::load(&paths.blocklist())),
            bookmarks: Bookmarks::load(&paths.bookmarks(), &mut unreadable),
            history: History::load(&paths.history(), &mut unreadable),
            zoom: ZoomLevels::load(&paths.zoom(), &mut unreadable),
            favicons,
            current: WindowSlot::new(FIRST_WINDOW, ui),
            parked: Vec::new(),
            focused: FIRST_WINDOW,
            next_win: FIRST_WINDOW + 1,
            paths,
            cfg,
            vortex,
            theme,
            user_css_script,
            engine_starting: false,
            engine_chromium: None,
            page_hz: 60,
            models,
            env: None,
            // Set from the saved session below, before any tab exists.
            next_id: 0,
            first_id: 0,
            last_run: None,
            closed: Vec::new(),
            closed_tabs: std::collections::VecDeque::new(),
            last_find: String::new(),
            history_query: String::new(),
            usage: memory::Usage::default(),
            memory_sampler: memory::Sampler::default(),
            sample_tasks_until_ms: 0,
            started: Instant::now(),
            last_save_ms: 0,
            session_dirty: false,
            forget_session: false,
            extension_installing: false,
            status_message: String::new(),
            status_message_ms: 0,
            status_window: FIRST_WINDOW,
            system_memory_free: 0,
            system_memory_total: 0,
            cpu_percent: None,
            import_profiles: Vec::new(),
            autofill: autofill_ui::AutofillState::default(),
            devtools_tabs: HashSet::new(),
            agent_groups: HashMap::new(),
            canvas_archive: None,
            flushes: canvas::Flushes::default(),
            pending_canvases: Vec::new(),
            chip_widths: RefCell::new(HashMap::new()),
            bookmark_editor: None,
            editor_owner: None,
            editor_window: FIRST_WINDOW,
            editing_bookmark: None,
            menu: Menu::default(),
            approvals: approval::Approvals::default(),
            mcp_url: String::new(),
            last_tick_ms: 0,
            restart: false,
            update_checking: false,
            restart_when_checked: false,
            update_seen: None,
            latest_release: None,
            latest_release_commit: None,
            downloaded_commit: None,
            update_notice_closed: None,
            previous_run: None,
            notices: notices::Notices::default(),
            unsaved: problems::Unsaved::default(),
            notify,
            notify_private: crate::notifications::Decisions::in_memory(),
            protocols,
            protocols_private: crate::external_protocol::Allowlist::in_memory(),
            private_permissions: Default::default(),
            push_told: HashSet::new(),
            toast_error: None,
            downloads_running: HashMap::new(),
            download_history: VecDeque::new(),
            downloads: Default::default(),
            mcp_key: None,
            plugins,
            plugin_opened: Vec::new(),
            plugin_menu: Vec::new(),
        };
        app.report_config(cfg_problems);
        if let Some(e) = theme_error {
            app.report_theme(e);
        }
        // Before any page opens, so each finds its site's answer.
        app.publish_notify_answers();
        webview::set_ask_where_to_save(app.cfg.ask_where_to_save);
        app.refresh_permissions();
        app.refresh_notify_sites();
        app.refresh_protocol_sites();
        app.init_autofill();
        log!(
            "live tab limit {}, memory budget {} MB, default browser: {}",
            app.cfg.max_live_tabs,
            app.cfg.memory_budget_mb,
            platform::is_default_browser()
        );

        let mut session = Session::load(&app.paths.session(), &mut unreadable);
        app.report_unreadable(unreadable);
        app.window_state = session.window.take();
        app.restore_window();
        app.last_run = restart::last_run(session.ids);
        app.first_id = restart::first_id(app.last_run.as_ref());
        app.next_id = app.first_id;
        let fresh = !app.cfg.restore_session;
        if fresh {
            // The user starts on a new tab. Tachyon's own Restart still brings back agents' tabs.
            session.only_agent_tabs(live_restart);
        } else if app.cfg.mcp_enabled {
            app.pending_canvases = std::mem::take(&mut session.canvases);
        }
        let mut restored = HashMap::new();
        app.restore_tabs(
            std::mem::take(&mut session.tabs),
            &mut session.groups,
            &mut restored,
        );
        app.settle_tabs();
        let mut active = session.active;
        // A URL from the command line opens in a fresh foreground tab.
        if let Some(url) = launch_url.and_then(|u| url_input::to_url(&u, &app.cfg.search_url)) {
            active = app.insert_tab(app.tabs.len(), url, String::new(), None);
        } else if fresh || app.tabs.is_empty() {
            active = app.insert_tab(0, String::new(), String::new(), None);
        }
        let active = active.min(app.tabs.len() - 1);
        app.ui.set_settings(app.settings_data());
        app.apply_theme();
        app.ui.set_window_maximized(app.ui.window().is_maximized());
        app.refresh_bookmarks_bar();
        app.activate(active);
        // The other windows come back too, each with its tabs and size.
        for saved in session.windows.into_iter().filter(|w| !w.tabs.is_empty()) {
            if app.new_window(saved.window, None).is_none() {
                continue;
            }
            app.restore_tabs(saved.tabs, &mut session.groups, &mut restored);
            app.settle_tabs();
            let active = saved.active.min(app.tabs.len() - 1);
            app.activate(active);
        }
        app.enter(FIRST_WINDOW);
        app.finish_restore(&restored);
        if app.cfg.auto_update {
            app.check_for_update();
        }
        app
    }

    fn apply_theme(&self) {
        self.each_ui(|ui| self.apply_theme_to(ui));
    }

    fn apply_theme_to(&self, ui: &AppWindow) {
        theme_globals(&self.theme, &ui.global::<Theme>());
    }

    fn reload_theme(&mut self) {
        match ThemeConfig::load(&self.paths.theme()) {
            Ok(t) => {
                self.theme = t;
                self.apply_theme();
            }
            Err(e) => {
                self.report_theme(e);
                return;
            }
        }
        if self.notices.close_topic(notices::Topic::Theme) {
            self.refresh_notices();
        }
        self.user_css_script = theme::load_user_css_script(&self.paths.user_css());
        let script = self
            .user_css_script
            .as_deref()
            .unwrap_or("document.getElementById('tachyon-user-css')?.remove()");
        for view in self.all_tabs().filter_map(|t| t.view.as_ref()) {
            view.apply_page_hooks(Some(script));
        }
        self.for_each_window(|app| {
            app.dismiss_huds();
            app.layout_views();
        });
        self.set_status("Theme and user.css reloaded");
    }

    fn active_cdp_port(&self) -> Option<u16> {
        self.env.as_ref().map(|env| env.cdp_port)
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn handle(&mut self, event: Event) {
        // Each event acts on one window: the one it came from or whose tab it concerns, else the
        // one the user is in.
        let target = match &event {
            Event::AuthAnswer(win, ..) => Some(*win),
            Event::Ui(_, UiEvent::BookmarkEditor(_)) => Some(self.editor_window),
            Event::Ui(_, UiEvent::Menu(_)) => Some(self.menu.over),
            Event::Ui(win, _) if *win != ANY_WINDOW => Some(*win),
            Event::Engine(tab, _) | Event::ViewCreated { tab, .. } => self.window_of_tab(*tab),
            Event::Toast(
                crate::notifications::toast::Feedback::Clicked(tab, _)
                | crate::notifications::toast::Feedback::Closed(tab, _),
            ) => self.window_of_tab(*tab),
            Event::InitNative => Some(FIRST_WINDOW),
            Event::WindowNative(win)
            | Event::DevtoolsTarget(win, ..)
            | Event::DevtoolsViewCreated(win, ..) => Some(*win),
            Event::RepaintAll(hwnd)
            | Event::HomePaused(hwnd, _)
            | Event::WindowMoved(hwnd)
            | Event::WindowActivated(hwnd)
            | Event::WindowDeactivated(hwnd)
            | Event::WindowShortcut(hwnd, _)
            | Event::DropTab(hwnd, ..) => Some(self.window_of_hwnd(*hwnd).unwrap_or(ANY_WINDOW)),
            _ => None,
        };
        let focused = self.focused;
        if !self.enter(target.unwrap_or(focused)) && target.is_some() {
            // The window closed while this was on its way.
            return;
        }
        match event {
            Event::Ui(_, e) => self.handle_ui(e),
            Event::AuthAnswer(_, id, credentials) => self.answer_auth(id, credentials),
            Event::Engine(tab, e) => self.handle_engine(tab, e),
            Event::InitNative | Event::WindowNative(_) => self.on_window_native(),
            Event::WindowActivated(_) => {
                self.focused = self.win;
                if self.minimized && !self.ui.window().is_minimized() {
                    self.set_minimized(false);
                }
                self.set_occluded(false);
                #[cfg(windows)]
                self.ui.set_home_paused(false);
                self.update_power_throttling();
            }
            Event::WindowMoved(_) => self.place_huds(),
            Event::WindowDeactivated(_) => {
                self.dismiss_huds();
                #[cfg(windows)]
                if self.page() == Page::NewTab && self.home_animation_settled() {
                    self.ui.set_home_paused(true);
                }
                self.refresh_occlusion();
                self.update_power_throttling();
            }
            Event::DesktopReveal => {
                self.for_each_window(|app| {
                    if !app.minimized {
                        app.set_occluded(false);
                    }
                });
                self.update_power_throttling();
            }
            Event::DesktopOcclusionCheck => {
                self.for_each_window(Self::refresh_occlusion);
                self.update_power_throttling();
            }
            Event::DropTab(_, tab, target, at) => self.drop_tab(tab, target, at),
            Event::EnvironmentReady(result) => self.on_environment(result),
            Event::ViewCreated {
                tab,
                requested,
                result,
            } => self.on_view_created(tab, requested, result),
            Event::ExtensionsListed(result) => self.on_extensions_listed(result),
            Event::ExtensionDownloaded(result) => self.on_extension_downloaded(result),
            Event::ExtensionChanged(result) => self.on_extension_changed(result),
            Event::DevtoolsTarget(_, generation, result) => {
                if generation == self.devtools_generation {
                    self.attach_devtools(result);
                }
            }
            Event::DevtoolsViewCreated(_, generation, result) => {
                if generation == self.devtools_generation {
                    self.on_devtools_view_created(result);
                }
            }
            Event::Download(update) => self.on_download(update),
            Event::Update(step) => self.on_update(step),
            Event::LastRun(last) => self.show_last_run(last),
            Event::Problem(problem) => self.report(problem),
            Event::RepaintAll(_) => self.ui.set_repaint(!self.ui.get_repaint()),
            Event::HomePaused(_, paused) => {
                self.ui.set_home_paused(paused);
                // On Windows this is WM_SIZE, so the CEF child can stop
                // painting immediately and reappear as soon as we restore.
                #[cfg(windows)]
                self.set_minimized(paused);
            }
            Event::WindowShortcut(_, s) => self.run_shortcut(s),
            Event::LoadPlugins => self.load_plugins(),
            Event::PluginTabsOpened => self.flush_opened_tabs(),
            Event::PluginExited(id, generation, exit) => self.plugin_exited(id, generation, exit),
            Event::CancelPendingCdp(tab, cdp_id) => self.cancel_pending_cdp(tab, cdp_id),
            Event::Toast(feedback) => self.on_toast(feedback),
            Event::Tick => self.tick(),
        }
    }

    // Windows

    /// Shows a notice under the toolbar of every window; see `notices`.
    /// Shows what was wrong in config.toml and which values Tachyon replaced.
    fn report_config(&mut self, problems: Vec<String>) {
        if !problems.is_empty() {
            let text = problems.join(" ");
            log!("{text}");
            self.show_notice(notices::Topic::Config, text, None);
        }
    }

    fn show_notice(
        &mut self,
        topic: notices::Topic,
        text: impl Into<String>,
        details: Option<String>,
    ) {
        self.notices.show(topic, text.into(), details);
        self.refresh_notices();
    }

    fn refresh_notices(&self) {
        let rows: Vec<NoticeData> = self
            .notices
            .iter()
            .map(|n| NoticeData {
                id: n.id,
                text: notices::on_screen(&n.text).into(),
                restart: n.topic == notices::Topic::Update,
                details: n.details.is_some(),
            })
            .collect();
        self.models.notices.set_vec(rows);
    }

    shared_property!(set_update_checking: bool);
    shared_property!(set_restarting: bool);
    shared_property!(set_update_status: SharedString);
    shared_property!(set_update_downloaded: SharedString);
    shared_property!(set_extensions_message: SharedString);
    shared_property!(set_extension_installing: bool);
    shared_property!(set_import_message: SharedString);
    shared_property!(set_passwords_message: SharedString);
    shared_property!(set_other_folder: SharedString);

    /// Selects the current window. Returns false if it has closed.
    fn enter(&mut self, id: WinId) -> bool {
        if self.win == id {
            return true;
        }
        let Some(i) = self.parked.iter().position(|s| s.win == id) else {
            return false;
        };
        let mut slot = self.parked.swap_remove(i);
        std::mem::swap(&mut self.current, &mut slot);
        self.parked.push(slot);
        true
    }

    /// The current window first, then the parked windows.
    fn windows(&self) -> impl Iterator<Item = &WindowSlot> {
        std::iter::once(&self.current).chain(&self.parked)
    }

    /// Every window's id, oldest first.
    fn window_ids(&self) -> Vec<WinId> {
        let mut ids: Vec<WinId> = self.windows().map(|slot| slot.win).collect();
        ids.sort_unstable();
        ids
    }

    /// Runs `f` with each window in hand in turn, oldest first, then comes back to this one.
    fn for_each_window(&mut self, mut f: impl FnMut(&mut Self)) {
        let home = self.win;
        for id in self.window_ids() {
            if self.enter(id) {
                f(self);
            }
        }
        self.enter(home);
    }

    /// Sets something on every window's UI.
    fn each_ui(&self, f: impl Fn(&AppWindow)) {
        for slot in self.windows() {
            f(&slot.ui);
        }
    }

    /// Every window's tabs: this window's first, then the others'.
    fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.windows().flat_map(|slot| &slot.tabs)
    }

    /// `all_tabs`, in the same order, to change.
    fn all_tabs_mut(&mut self) -> impl Iterator<Item = &mut Tab> {
        self.current
            .tabs
            .iter_mut()
            .chain(self.parked.iter_mut().flat_map(|s| s.tabs.iter_mut()))
    }

    fn window_of_tab(&self, id: TabId) -> Option<WinId> {
        self.windows()
            .find(|s| s.tabs.iter().any(|t| t.id == id))
            .map(|s| s.win)
    }

    fn window_of_hwnd(&self, hwnd: NativeWindow) -> Option<WinId> {
        self.windows().find(|s| s.hwnd == Some(hwnd)).map(|s| s.win)
    }

    /// Gives a new window's UI the lists and the state every window shows alike, as this
    /// window's UI has them.
    fn init_window_ui(&self, ui: &AppWindow) {
        self.models.bind_shared(ui);
        ui.set_bookmark_items(self.ui.get_bookmark_items());
        ui.set_history_items(self.ui.get_history_items());
        let from = &self.ui;
        ui.set_app_version(from.get_app_version());
        ui.set_search_hint(from.get_search_hint());
        ui.set_settings(from.get_settings());
        ui.set_mcp_url(from.get_mcp_url());
        ui.set_mcp_port_note(from.get_mcp_port_note());
        ui.set_update_status(from.get_update_status());
        ui.set_update_checking(from.get_update_checking());
        ui.set_restarting(from.get_restarting());
        ui.set_update_downloaded(from.get_update_downloaded());
        ui.set_extensions_message(from.get_extensions_message());
        ui.set_extension_installing(from.get_extension_installing());
        ui.set_import_message(from.get_import_message());
        ui.set_passwords_message(from.get_passwords_message());
        ui.set_other_folder(from.get_other_folder());
        ui.set_downloads_visible(from.get_downloads_visible());
        ui.set_downloading(from.get_downloading());
        ui.set_download_done(from.get_download_done());
        ui.set_memory_text(from.get_memory_text());
        ui.set_memory_over(from.get_memory_over());
        ui.set_default_browser(from.get_default_browser());
        ui.set_reduced_motion(from.get_reduced_motion());
        self.apply_theme_to(ui);
    }

    /// Opens another browser window, empty, and leaves it in hand: `state` sizes it, `at` puts
    /// its top-left corner there (screen pixels), else Windows places it. Its native window
    /// comes a moment later (`on_window_native`); until then its pages stay hidden.
    fn new_window(&mut self, state: Option<WindowState>, at: Option<(i32, i32)>) -> Option<WinId> {
        let ui = match win::make_unowned(AppWindow::new) {
            Ok(ui) => ui,
            Err(e) => {
                log!("cannot create another window: {e}");
                return None;
            }
        };
        let id = self.next_win;
        self.next_win += 1;
        wire_callbacks(&ui, id, &self.vortex);
        self.init_window_ui(&ui);
        let from = self.win;
        self.parked.push(WindowSlot::new(id, ui));
        self.enter(id);
        self.window_state = state;
        // Size and place it before it is shown: Slint makes the native window so. `at` is where its
        // contents start: on Windows its resize border goes round them (`win::prepare_main_window`).
        self.restore_window();
        if let Some((x, y)) = at {
            self.ui
                .window()
                .set_position(slint::PhysicalPosition::new(x, y));
        }
        if let Err(e) = self.ui.show() {
            log!("cannot show another window: {e}");
            self.enter(from);
            self.parked.retain(|s| s.win != id);
            return None;
        }
        self.ui
            .set_window_maximized(self.ui.window().is_maximized());
        slint::Timer::single_shot(Duration::ZERO, move || post(Event::WindowNative(id)));
        self.session_dirty = true;
        log!("window {id}: opened ({} windows)", self.parked.len() + 1);
        Some(id)
    }

    /// A tab pulled out of the strip comes off into a window of its own, under the pointer and
    /// following it, its page live, as in Chrome. The window's only tab carries the window instead.
    /// (`grab_x`, `grab_y`): where the pointer holds the tab, logical pixels from its corner.
    fn tear_off_tab(&mut self, idx: usize, grab_x: f32, grab_y: f32) {
        if idx >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            self.start_window_drag();
            return;
        }
        // The strip still holds the press; from here on the new window has the pointer.
        self.release_pointer();
        let scale = self.ui.window().scale_factor();
        let grab = (
            ((FIRST_TAB_ORIGIN.0 + grab_x) * scale).round() as i32,
            ((FIRST_TAB_ORIGIN.1 + grab_y) * scale).round() as i32,
        );
        self.move_to_new_window(idx, Some(grab));
    }

    /// Moves a tab into a new window of its own, the size of this one when not maximized. With
    /// `grab` the tab is being dragged, held that far (physical pixels) from the new window's
    /// corner: the window opens under the pointer and follows it.
    fn move_to_new_window(&mut self, idx: usize, grab: Option<(i32, i32)>) {
        let (width, height) = self.restored_size();
        let at = grab.map(|(gx, gy)| {
            let (x, y) = win::cursor_pos();
            (x - gx, y - gy)
        });
        let from = self.win;
        let state = WindowState {
            width,
            height,
            maximized: false,
        };
        let Some(id) = self.new_window(Some(state), at) else {
            return;
        };
        self.enter(from);
        let tab = self.detach_tab(idx);
        log!("tab {}: moved to window {id}", tab.id);
        self.enter(id);
        let idx = self.adopt_tab(0, tab);
        self.tear_grab = grab;
        self.focused = id;
        self.activate_for(idx, ResumeCause::UserInput);
    }

    /// Takes a tab out of this window, page and all, for another window to take in.
    fn detach_tab(&mut self, idx: usize) -> Tab {
        let selected = idx == self.active;
        let next = if selected { self.successor(idx) } else { None };
        let tab = self.tabs.remove(idx);
        if let Some(view) = &tab.view {
            view.set_visibility(PageVisibility::Covered);
        }
        self.pass_on_openers(tab.id, tab.strip_opener);
        self.session_dirty = true;
        if !self.tabs.is_empty() {
            if idx < self.active {
                self.active -= 1;
            } else if selected {
                self.active = next.unwrap_or(idx.min(self.tabs.len() - 1));
            }
            let active = self.active;
            self.activate_for(
                active,
                if selected {
                    ResumeCause::UserInput
                } else {
                    ResumeCause::Activation
                },
            );
        }
        tab
    }

    /// Inserts a tab after transferring its page (or before the new native window is ready).
    /// An agent's tab joins its group when it lands beside it.
    fn adopt_tab(&mut self, at: usize, mut tab: Tab) -> usize {
        let id = tab.id;
        // Its opener stayed behind in the other window.
        tab.strip_opener = None;
        tab.opener_until_switch = false;
        // It goes where it was dropped; fix_membership then puts it in its group or not.
        tab.loose = tab.agent && !tab.pinned;
        let at = self.fit(at, &tab);
        self.tabs.insert(at, tab);
        if at <= self.active && self.tabs.len() > 1 {
            self.active += 1;
        }
        self.fix_membership(at);
        self.session_dirty = true;
        self.settle_tabs();
        self.index_of(id).unwrap_or(at)
    }

    /// The button may already be up by the time the new native window is ready.
    fn follow_pointer(&mut self, grab: (i32, i32)) {
        let (x, y) = win::cursor_pos();
        let window = self.ui.window();
        // `grab` is from the corner of the contents. On Windows the window's own corner lies
        // outside them, past its resize border.
        #[cfg(windows)]
        let (x, y) = match self.hwnd {
            Some(hwnd) => {
                let corner = window.position();
                let ((left, top), _) = win::client_origin_and_width(hwnd);
                (x - (left - corner.x), y - (top - corner.y))
            }
            None => (x, y),
        };
        window.set_position(slint::PhysicalPosition::new(x - grab.0, y - grab.1));
        self.start_window_drag();
    }

    /// Ends the press the strip holds, as if the button came up: the pointer has left for
    /// another window, which hears the real release.
    fn release_pointer(&self) {
        let Some(hwnd) = self.hwnd else { return };
        let scale = self.ui.window().scale_factor();
        let ((ox, oy), _) = win::client_origin_and_width(hwnd);
        let (x, y) = win::cursor_pos();
        self.ui
            .window()
            .dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(
                    (x - ox) as f32 / scale,
                    (y - oy) as f32 / scale,
                ),
                button: slint::platform::PointerEventButton::Left,
            });
    }

    /// Picks a surviving window for a migrated agent tab: a window that already holds tabs of its
    /// group, else a non-Canvas window (preferring `fallback` and windows with a native handle),
    /// else `fallback`.
    fn migration_target(&self, tab: &Tab, fallback: WinId) -> WinId {
        let is_canvas_only =
            |s: &WindowSlot| !s.tabs.is_empty() && s.tabs.iter().all(|t| t.work.canvas);
        let pick = |iter: &mut dyn Iterator<Item = &WindowSlot>| -> Option<WinId> {
            iter.min_by_key(|s| (is_canvas_only(s), s.win != fallback, s.hwnd.is_none()))
                .map(|s| s.win)
        };
        if !tab.loose && !tab.pinned {
            let group = tab.group.as_str();
            let mut matching = self
                .parked
                .iter()
                .filter(|s| s.tabs.iter().any(|t| t.lane() == Lane::Group(group)));
            if let Some(win) = pick(&mut matching) {
                return win;
            }
        }
        pick(&mut self.parked.iter()).unwrap_or(fallback)
    }

    /// Places an agent tab migrated from a closing window into this window's strip without
    /// changing its active tab, group membership, or live page state.
    fn adopt_migrated_tab(&mut self, mut tab: Tab) {
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        tab.strip_opener = tab
            .strip_opener
            .filter(|opener| self.index_of(*opener).is_some());
        tab.opener_until_switch = false;
        let at = if let Lane::Group(key) = tab.lane() {
            self.run_of(key).map_or(self.tabs.len(), |run| run.end)
        } else {
            self.tabs.len()
        };
        let at = self.fit(at, &tab);
        self.tabs.insert(at, tab);
        if let Some(active_id) = active_id {
            self.active = self.index_of(active_id).unwrap_or(0);
        }
        self.settle_tabs();
        if let Some(active_id) = active_id {
            self.active = self.index_of(active_id).unwrap_or(0);
        }
        self.session_dirty = true;
    }

    /// Moves agent tabs out of the closing window into surviving windows before the closing
    /// window is torn down, reparenting their live views so active agent sessions never notice.
    /// A window holding only Canvas tabs closes them instead of relocating them.
    fn migrate_agent_tabs(&mut self) -> Vec<WinId> {
        let Some(fallback) = self
            .parked
            .iter()
            .map(|s| s.win)
            .find(|&id| id == self.focused)
            .or_else(|| self.parked.first().map(|s| s.win))
        else {
            return Vec::new();
        };
        if self.tabs.is_empty() || self.tabs.iter().all(|t| t.work.canvas) {
            return Vec::new();
        }
        let closing = self.win;
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        let now = self.now_ms();
        let mut remaining = Vec::with_capacity(self.tabs.len());
        let mut migrated = Vec::new();
        for mut tab in std::mem::take(&mut self.tabs) {
            if !tab.agent {
                remaining.push(tab);
                continue;
            }
            let target = self.migration_target(&tab, fallback);
            let target_hwnd = self
                .parked
                .iter()
                .find(|s| s.win == target)
                .and_then(|s| s.hwnd);
            if let Some(view) = &tab.view {
                view.set_visibility(tab.background_visibility());
                if let Some(hwnd) = target_hwnd {
                    if let Err(e) = view.set_parent(hwnd) {
                        log!("tab {}: cannot migrate into window {target}: {e}", tab.id);
                        remaining.push(tab);
                        continue;
                    }
                }
            }
            if active_id == Some(tab.id) {
                tab.last_active_ms = now;
            }
            log!("tab {}: migrated to window {target}", tab.id);
            migrated.push((target, tab));
        }
        self.tabs = remaining;
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        let mut touched = Vec::new();
        for (target, tab) in migrated {
            if self.enter(target) {
                self.adopt_migrated_tab(tab);
                if !touched.contains(&target) {
                    touched.push(target);
                }
            }
        }
        self.enter(closing);
        touched
    }

    /// The window's close button, or Alt+F4: closes this window and its user tabs, which
    /// Ctrl+Shift+T brings back one by one, while migrating agent tabs silently into a surviving
    /// window. A Canvas-only window closes its Canvases, and the last window quits the browser.
    fn close_window(&mut self, reason: &str) {
        if self.parked.is_empty() {
            self.quit(reason);
            return;
        }
        let closing = self.win;
        let touched = self.migrate_agent_tabs();
        let migrated = !touched.is_empty();
        log!(
            "window {closing}: closed with {} tabs ({reason})",
            self.tabs.len()
        );
        for (at, tab) in self.current.tabs.iter().enumerate() {
            Self::remember_closed(&mut self.closed, tab, at);
        }
        for idx in 0..self.tabs.len() {
            self.plugin_tab_closing(idx);
        }
        self.drop_window();
        if migrated {
            let home = self.win;
            for win in touched {
                if self.enter(win) {
                    self.ensure_waiting_agent_views();
                    self.layout_views();
                    self.refresh_tabs();
                }
            }
            self.enter(home);
            self.update_power_throttling();
        }
    }

    /// Takes the window in hand away, with whatever it still holds, while another window stays,
    /// and leaves that one in hand.
    fn drop_window(&mut self) {
        let Some(next) = self
            .parked
            .iter()
            .map(|s| s.win)
            .find(|&id| id == self.focused)
            .or_else(|| self.parked.first().map(|s| s.win))
        else {
            return;
        };
        self.dismiss_huds();
        let closing = self.win;
        self.release_page_list();
        if let Some(hwnd) = self.hwnd {
            // Windows destroys a window's owned windows with it: let Slint close the editor first.
            if self.editor_owner == Some(hwnd) {
                self.bookmark_editor = None;
                self.editor_owner = None;
                self.editing_bookmark = None;
            }
            self.close_downloads();
            self.menu.forget_owner(hwnd);
            win::forget_window(hwnd);
        }
        // Hide the native window immediately but keep its handle valid until
        // all of its CEF children have closed or moved into another window.
        self.devtools_view = None;
        for tab in &self.current.tabs {
            Self::record_closed_tab(&mut self.closed_tabs, tab);
        }
        let canvases: Vec<_> = (self.tabs.iter())
            .map(|tab| self.canvas_geometry(tab))
            .collect();
        for (tab, canvas) in std::mem::take(&mut self.tabs).into_iter().zip(canvases) {
            self.dispose_tab(tab, canvas);
        }
        self.forget_private_downloads();
        if let Some(hwnd) = self.hwnd {
            use slint::winit_030::WinitWindowAccessor;
            self.ui
                .window()
                .with_winit_window(|window| window.set_visible(false));
            let ui = self.ui.clone_strong();
            webview::after_children_close(hwnd, move || {
                let _ = ui.hide();
            });
        } else {
            let _ = self.ui.hide();
        }
        self.enter(next);
        self.parked.retain(|s| s.win != closing);
        self.focused = next;
        if win::dialog_owner().is_none() {
            if let Some(hwnd) = self.hwnd {
                win::own_later_windows(hwnd);
            }
        }
        self.session_dirty = true;
    }

    // Startup / shutdown

    /// Takes up the native window of the window in hand once Windows has made it: the window's
    /// WebViews can only live in it from then on.
    fn on_window_native(&mut self) {
        if self.hwnd.is_some() {
            return;
        }
        let Some(hwnd) = win::window_of(self.ui.window()) else {
            // The native window appears after the first event loop iterations.
            self.init_attempts += 1;
            if self.init_attempts < 400 {
                let id = self.win;
                // A torn-off window is under the user's pointer: look again soon.
                let delay = if self.tear_grab.is_some() { 5 } else { 50 };
                slint::Timer::single_shot(Duration::from_millis(delay), move || {
                    post(Event::WindowNative(id))
                });
            } else {
                log!("window {}: no native window handle", self.win);
            }
            return;
        };
        self.hwnd = Some(hwnd);
        win::prepare_main_window(
            hwnd,
            FIRST_TAB_ORIGIN.1,
            self.ui.get_caption_buttons_width(),
        );
        #[cfg(unix)]
        win::watch_window(self.ui.window(), hwnd);
        if self.win == FIRST_WINDOW {
            win::own_later_windows(hwnd);
            win::install_occlusion_hooks();
            self.restore_canvases();
        }
        // The pages that came along with a torn-off tab go on in this window, as they were.
        for view in self
            .tabs
            .iter()
            .filter_map(|t| t.view.as_ref())
            .chain(&self.devtools_view)
        {
            if let Err(e) = view.set_parent(hwnd) {
                log!("cannot move page to new window {}: {e}", self.win);
            }
        }
        let active = self.active;
        self.activate(active);
        self.ensure_waiting_agent_views();
        if let Some(grab) = self.tear_grab.take() {
            self.follow_pointer(grab);
        }
    }

    // A request can arrive as soon as the endpoint is published, before the native
    // parent or environment exists. Start only pages requested in that gap.
    fn ensure_waiting_agent_views(&mut self) {
        for i in 0..self.tabs.len() {
            if self.tabs[i].agent && self.tabs[i].loading {
                self.ensure_view(i);
            }
        }
    }

    fn create_environment(&mut self) {
        if self.hwnd.is_none() || self.env.is_some() || self.engine_starting {
            return;
        }
        self.engine_starting = true;
        self.engine_chromium = Some(self.cfg.chromium.clone());
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut args = self.cfg.browser_args();
        #[cfg(windows)]
        {
            let (limit, hz) = (self.cfg.frame_rate_limit, win::fastest_monitor_hz());
            if hz > 1 {
                self.page_hz = hz;
            }
            match crate::config::frame_rate_switch(limit, hz) {
                Some(_) if self.cfg.disable_gpu => {
                    log!("frame rate limit {limit} has no effect while the GPU is off");
                }
                Some(switch) => {
                    log!("pages draw at most about {limit} frames a second (fastest monitor {hz} Hz)");
                    self.page_hz = limit;
                    // First, so the same switch in extra_browser_args wins.
                    args = format!("{switch} {args}");
                }
                None => log!("pages draw at the monitor's rate ({hz} Hz, limit {limit})"),
            }
        }
        let extensions = webview::enabled_extension_paths(&self.paths.extensions_dir())
            .unwrap_or_else(|e| {
                self.report(Problem::new(
                    notices::Topic::Extensions,
                    problems::NO_EXTENSIONS,
                    e,
                ));
                Vec::new()
            });
        log!("initializing CEF Alloy engine");
        let result = webview::create_environment(
            &self.paths.webview_data(),
            args,
            self.cfg.cdp_port,
            self.cfg.dark_mode,
            &extensions,
            |result| {
                post(Event::EnvironmentReady(result));
            },
        );
        if let Err(e) = result {
            self.on_environment(Err(e));
        }
    }

    fn on_environment(&mut self, result: Result<CefEnvironment, String>) {
        self.engine_starting = false;
        match result {
            Ok(env) => {
                log!(
                    "CEF engine ready, runtime {}",
                    webview::browser_version(&env)
                );
                let port = env.cdp_port;
                self.env = Some(env);
                self.memory_sampler.invalidate();
                if let Err(e) =
                    crate::paths::write_atomic(&self.paths.cdp_port(), port.to_string().as_bytes())
                {
                    self.report(Problem::new(
                        notices::Topic::Agents,
                        problems::CDP_NOT_PUBLISHED,
                        format!("{}: {e}", self.paths.cdp_port().display()),
                    ));
                }
                log!("CDP listening on loopback port {port}");
                // Every window with a native window gets its page; the one the user is in last,
                // so it keeps the focus.
                let mut ids = self.window_ids();
                ids.sort_by_key(|&id| id == self.focused);
                let home = self.win;
                for id in ids {
                    if self.enter(id) && self.hwnd.is_some() {
                        let active = self.active;
                        self.ensure_view(active);
                        self.ensure_waiting_agent_views();
                    }
                }
                self.enter(home);
            }
            Err(e) => {
                log!("CEF engine initialization failed: {e}");
                self.show_notice(
                    notices::Topic::Engine,
                    format!("Could not start Tachyon's Chromium (CEF) engine: {e}"),
                    None,
                );
            }
        }
    }

    fn shutdown(&mut self) {
        self.save_all();
        // Plugins end before the engine: none outlives Tachyon or acts on it as it closes.
        self.plugins.stop_all();
        let _ = std::fs::remove_file(self.paths.cdp_port());
        let _ = std::fs::remove_file(self.paths.mcp_url());
        let _ = std::fs::remove_file(self.paths.root.join("mcp-session.key"));
        self.downloads = Default::default();
        // Dropping the WebViews closes their CEF browsers.
        self.for_each_window(|app| {
            app.devtools_view = None;
            app.tabs.clear();
            if let Some(hwnd) = app.hwnd {
                win::forget_window(hwnd);
            }
        });
        self.flushes = canvas::Flushes::default();
        // A click on a site's notification could no longer reach its page.
        crate::notifications::toast::clear();
        // Release the process-wide CEF task observer before cef_shutdown.
        self.env = None;
        self.memory_sampler.clear();
        win::remove_occlusion_hooks();
        win::set_power_throttling(false);
    }

    fn save_all(&mut self) {
        self.save_bookmarks();
        self.save_history();
        self.save_zoom();
        self.save_session();
        self.last_save_ms = self.now_ms();
    }

    fn saved_size(&self) -> (f32, f32) {
        match &self.window_state {
            Some(s) if s.width >= 400.0 && s.height >= 300.0 => (s.width, s.height),
            _ => (1280.0, 820.0),
        }
    }

    /// First start: maximized (VDI screens are small). Later: as the user left it. Before the
    /// window is shown, for Slint to make it so.
    fn restore_window(&self) {
        let window = self.ui.window();
        let size = self.saved_size();
        let maximized = self.window_state.as_ref().is_none_or(|s| s.maximized);
        // Always give an explicit size: without one Slint resizes the window to its preferred
        // size when it is first shown, and that resize takes it out of the maximized state.
        window.set_size(slint::LogicalSize::new(size.0, size.1));
        window.set_maximized(maximized);
    }

    fn capture_window_state(&mut self) {
        let window = self.ui.window();
        if window.is_minimized() {
            return;
        }
        let maximized = window.is_maximized();
        let (width, height) = self.restored_size();
        self.window_state = Some(WindowState {
            width,
            height,
            maximized,
        });
    }

    /// The size the window has when it is not maximized, logical pixels.
    fn restored_size(&self) -> (f32, f32) {
        let window = self.ui.window();
        if window.is_maximized() || window.is_fullscreen() || window.is_minimized() {
            self.saved_size()
        } else {
            let size = window.size().to_logical(window.scale_factor());
            (size.width, size.height)
        }
    }

    /// The window in hand as the session keeps it. New tab pages come back too, like Chrome's,
    /// and agents' tabs to their agents; private tabs never do (see `Tab::kept`).
    fn session_window(&self) -> SessionWindow {
        SessionWindow {
            tabs: self.tabs.iter().filter_map(Tab::saved).collect(),
            active: self
                .tabs
                .iter()
                .take(self.active)
                .filter(|t| t.kept())
                .count(),
            window: self.window_state.clone(),
        }
    }

    fn save_session(&mut self) {
        let mut windows = Vec::new();
        self.for_each_window(|app| {
            app.capture_window_state();
            windows.push(app.session_window());
        });
        // The oldest window keeps the first window's place; one left with nothing to restore is
        // not kept.
        let first_window = windows.first().and_then(|w| w.window.clone());
        let mut kept: Vec<SessionWindow> =
            windows.into_iter().filter(|w| !w.tabs.is_empty()).collect();
        if self.forget_session {
            kept.clear();
        }
        let groups = self.saved_groups(&kept);
        let first = if kept.is_empty() {
            SessionWindow {
                window: first_window,
                ..SessionWindow::default()
            }
        } else {
            kept.remove(0)
        };
        let saved = Session {
            groups,
            ids: Some((self.first_id, self.next_id)),
            tabs: first.tabs,
            canvases: self
                .all_tabs()
                .filter_map(|tab| {
                    let board = tab.work.board.as_ref()?;
                    let owner = tab.work.owner.as_ref()?;
                    (board.kept && tab.work.canvas && !self.forget_session)
                        .then(|| (owner.session.clone(), board.id.clone()))
                })
                .collect(),
            active: first.active,
            window: first.window,
            windows: kept,
        }
        .save(&self.paths.session());
        // A failed save stays due, so the next tick tries again.
        self.session_dirty = saved.is_err();
        self.saved("open tabs", saved);
    }

    // UI events

    fn log_ui_event(&self, event: &UiEvent) {
        if !logging::enabled(Level::Debug) || matches!(event, UiEvent::NavigationReady(..)) {
            return;
        }
        let text = || {
            let private = self
                .tabs
                .get(self.active)
                .is_some_and(|t| t.private || t.agent);
            Self::ui_event_text(event, logging::enabled(Level::Trace) && !private)
        };
        match event {
            // One per keystroke, one per resize step.
            UiEvent::AddressEdited(_)
            | UiEvent::AutofillPromptUsername(_)
            | UiEvent::FindEdited(_)
            | UiEvent::GeometryChanged => trace!("ui {}", text()),
            _ => debug!("ui {}", text()),
        }
    }

    fn ui_event_text(event: &UiEvent, trace_details: bool) -> String {
        // What the user typed or which page they asked for: only at trace, never in private.
        let personal = matches!(
            event,
            UiEvent::Navigate(_)
                | UiEvent::NavigateWith { .. }
                | UiEvent::OpenUrl(_)
                | UiEvent::OpenUrlNewTab(..)
                | UiEvent::AddressEdited(_)
                | UiEvent::AutofillPromptUsername(_)
                | UiEvent::FindEdited(_)
                | UiEvent::HistorySearch(_)
                | UiEvent::PasswordSearch(_)
                | UiEvent::RemoveHistory(_)
                | UiEvent::SaveBookmark { .. }
                | UiEvent::OpenUrlFromOtherInstance(_)
        );
        // Even trace logs must not contain login names from the save bar.
        describe(
            event,
            !personal || (trace_details && !matches!(event, UiEvent::AutofillPromptUsername(_))),
        )
    }

    fn handle_ui(&mut self, event: UiEvent) {
        self.log_ui_event(&event);
        match event {
            UiEvent::Downloads(action) => self.download_action(action),
            UiEvent::Command(s) => self.run_shortcut(s),
            UiEvent::ToggleZoom => {
                if self.ui.get_zoom_open() {
                    self.dismiss_transient();
                } else {
                    self.show_zoom();
                }
            }
            UiEvent::PlaceHuds => self.place_huds(),
            UiEvent::HudTimeout => self.hud_timeout(),
            UiEvent::SelectTab(i) => self.select_by_user(i),
            UiEvent::MoveTab(from, to) => {
                self.move_tab(from, to);
                // The strip kept the dragged look until the rows were in their new order.
                self.ui.invoke_end_tab_drag();
            }
            UiEvent::TearOffTab(idx, x, y) => self.tear_off_tab(idx, x, y),
            UiEvent::CloseTab(i) => self.close_tab_for(i, ResumeCause::UserInput),
            UiEvent::TabContextMenu(i) => self.tab_context_menu(i),
            UiEvent::ToggleMute(i) => self.toggle_mute(i),
            UiEvent::ToggleGroup(i) => self.toggle_group(i),
            UiEvent::GroupContextMenu(i) => self.group_context_menu(i),
            UiEvent::MainMenu(x, y) => self.main_menu(x, y),
            UiEvent::Approval(id, answer) => self.approval_answered(id, answer),
            UiEvent::PlaceApprovals => self.place_approvals(),
            UiEvent::Menu(input) => match self.menu.input(input) {
                Outcome::Picked { id, new_tab } => self.menu_picked(id, new_tab),
                Outcome::Closed => self.ui.set_menu_open(false),
                Outcome::Nothing => {}
            },
            UiEvent::AddressMenu => self.address_menu(),
            UiEvent::Navigate(text) => {
                if let Some(url) =
                    url_input::to_url_with_bangs(&text, &self.cfg.search_url, &self.cfg.bangs)
                {
                    self.open_url(url);
                }
            }
            UiEvent::NavigateWith {
                text,
                ctrl,
                shift,
                alt,
            } => self.navigate_with(text, ctrl, shift, alt),
            UiEvent::OpenUrl(url) => self.open_url(url),
            UiEvent::OpenUrlNewTab(url, link) => {
                if link {
                    let (at, from) = (
                        self.link_index(self.active, false),
                        self.tabs[self.active].id,
                    );
                    self.insert_tab(at, url, String::new(), Some(from));
                } else {
                    self.push_tab(url, String::new());
                }
                self.refresh_tabs();
                self.refresh_status();
            }
            UiEvent::SwitchToTab(id) => {
                if self.index_of(id).is_none() {
                    // The tab is in another window: this one's address bar shows its page again,
                    // and that window comes up.
                    self.reset_address();
                    if let Some(win) = self.window_of_tab(id) {
                        self.enter(win);
                        self.focused = win;
                        if let Some(hwnd) = self.hwnd {
                            win::bring_to_front(hwnd);
                        }
                    }
                }
                if let Some(idx) = self.index_of(id) {
                    self.select_by_user(idx);
                }
            }
            UiEvent::NavigationMenu(forward) => {
                let Some(tab) = self.tabs.get(self.active) else {
                    return;
                };
                let (win, id, point) = (self.win, tab.id, win::cursor_pos());
                self.with_active_view(|view| {
                    view.agent_cdp(
                        "Page.getNavigationHistory",
                        serde_json::json!({}),
                        move |result| match result {
                            Ok(history) => {
                                let entries = menu::navigation_entries(&history, forward);
                                post(Event::Ui(win, UiEvent::NavigationReady(id, point, entries)));
                            }
                            Err(err) => log!("Could not read tab history: {err}"),
                        },
                    );
                });
            }
            UiEvent::NavigationReady(id, point, entries) => {
                if entries.len() > 1
                    && self.tabs.get(self.active).is_some_and(|t| t.id == id)
                    && !self.menu.is_open()
                {
                    self.open_menu(
                        MenuKind::Navigation(id),
                        Anchor::Pointer(point),
                        Line::flat(entries),
                    );
                }
            }
            UiEvent::AddressEdited(text) => {
                self.user_touch_reason(self.active, "address_edited");
                self.on_address_edited(text);
            }
            UiEvent::FindEdited(text) => self.find_edited(text),
            UiEvent::FindStep(forward) => self.find_step(forward),
            UiEvent::CloseFind => self.close_find(),
            UiEvent::AddressFocus(focused) => {
                if focused && self.ui.get_zoom_open() {
                    self.dismiss_transient();
                }
                self.address_focused = focused;
                // No SetFocus here: clicks on the bar already take focus (win.rs), and when the
                // window is re-activated Slint re-focuses the bar on its own, so taking focus
                // here stole a click that had just landed in the page.
                if !focused && self.suggestions_open {
                    self.set_suggestions_open(false);
                }
                // Left without typing (Ctrl+K empties it): the page's address again.
                if !focused && !self.address_edited {
                    self.sync_address();
                }
            }
            UiEvent::CloseSuggestions => {
                self.reset_address();
                if self.page() == Page::Web {
                    self.with_active_view(WebView::focus);
                }
            }
            UiEvent::ShowPage(page) => self.show_page(page),
            UiEvent::RemoveBookmark(i) => {
                self.bookmarks.remove(i);
                self.save_bookmarks();
                self.refresh_bookmarks();
                self.refresh_toolbar();
            }
            UiEvent::SaveBookmark {
                index,
                title,
                url,
                folder,
            } => {
                self.bookmarks.update(index, &title, &url, &folder);
                self.save_bookmarks();
                self.refresh_bookmarks();
                self.refresh_toolbar();
            }
            UiEvent::BookmarkMenu(i) => self.bookmark_menu(i),
            UiEvent::BookmarkFolderMenu(path, at) => self.bookmark_folder_menu(path, at),
            UiEvent::BookmarkOverflowMenu(first, at) => self.bookmark_overflow_menu(first, at),
            UiEvent::BookmarkFolderContextMenu(path) => self.bookmark_folder_context_menu(&path),
            UiEvent::MoveBarItem(from, to) => self.move_bar_item(from, to),
            UiEvent::BookmarkEditor(action) => self.on_bookmark_editor(action),
            UiEvent::HistorySearch(q) => {
                self.history_query = q;
                self.refresh_history();
            }
            UiEvent::RemoveHistory(url) => {
                self.history.remove_url(&url);
                self.refresh_history();
                self.refresh_top_sites();
            }
            UiEvent::ClearHistory => {
                self.history.clear();
                self.save_history();
                self.refresh_history();
                self.refresh_top_sites();
            }
            UiEvent::InstallExtension(url) => self.install_from_store(&url),
            UiEvent::ToggleExtension(id, enabled) => {
                self.change_extension(id, ExtensionChange::Enable(enabled))
            }
            UiEvent::RemoveExtension(id) => self.change_extension(id, ExtensionChange::Remove),
            UiEvent::OpenExtensionsFolder => win::shell_open(&self.paths.extensions_dir()),
            UiEvent::TogglePlugin(id, on) => self.toggle_plugin(id, on),
            UiEvent::OpenPluginFolder(id) => self.open_plugin_folder(id),
            UiEvent::ReloadPlugins => self.reload_plugins(),
            UiEvent::ReloadExtensions => self.on_extension_changed(Ok(())),
            UiEvent::OpenDataFolder => win::shell_open(&self.paths.root),
            UiEvent::OpenLogFile => self.open_in_notepad(&self.paths.log()),
            UiEvent::EditBlocklist => self.open_in_notepad(&self.paths.blocklist()),
            UiEvent::SetChromiumFeature(key, on) => self.set_chromium_feature(&key, on),
            UiEvent::OpenBlockedOnce => self.open_blocked_once(),
            UiEvent::AlwaysAllowBlocked => self.always_allow_blocked(),
            UiEvent::CertErrorGoBack => self.cert_error_go_back(),
            UiEvent::CertErrorProceed => self.cert_error_proceed(),
            UiEvent::PageInfo(at) => self.page_info_menu(at),
            UiEvent::EditTheme => {
                let path = self.paths.theme();
                self.edit_file(&path, |app| app.theme.save(&path));
            }
            UiEvent::EditUserCss => {
                let path = self.paths.user_css();
                self.edit_file(&path, |_| {
                    theme::load_user_css_script(&path);
                    std::fs::metadata(&path).map(|_| ())
                });
            }
            UiEvent::MakeDefaultBrowser => {
                let result = std::env::current_exe()
                    .map_err(|e| e.to_string())
                    .and_then(|exe| platform::make_default_browser(&exe));
                match result {
                    Ok(()) => {
                        log!("registered as a browser; opened Windows' Default apps");
                        if self.notices.close_topic(notices::Topic::DefaultBrowser) {
                            self.refresh_notices();
                        }
                    }
                    Err(e) => self.report(Problem::new(
                        notices::Topic::DefaultBrowser,
                        "Tachyon could not make itself your default browser.",
                        e,
                    )),
                }
            }
            UiEvent::SaveSettings(s) => self.save_settings(s),
            UiEvent::RestartApp => self.restart_app(),
            UiEvent::CheckUpdate => self.check_for_update(),
            UiEvent::DismissNotice(id) => {
                let closed = self.notices.close(id);
                if closed.is_some_and(|n| n.topic == notices::Topic::Update) {
                    self.update_notice_closed = Some(Instant::now());
                }
                self.refresh_notices();
            }
            UiEvent::CopyNoticeDetails(id) => self.copy_notice_details(id),
            UiEvent::AnswerUnresponsive(terminate) => self.answer_unresponsive(terminate),
            UiEvent::SitePrompt(id, answer) => self.answer_site_prompt(id, answer),
            UiEvent::SetPermission(row, answer) => self.edit_permission(row, false, answer),
            UiEvent::ProtocolPrompt(id, answer) => self.answer_protocol_prompt(id, answer),
            UiEvent::RemoveProtocolAllow(origin, scheme) => {
                self.remove_protocol_allow(&origin, &scheme)
            }
            UiEvent::ClearProtocolAllows => self.clear_protocol_allows(),
            UiEvent::SiteNotifications(origin, allowed) => {
                let decision = allowed.map(|on| {
                    if on {
                        crate::notifications::Decision::Allow
                    } else {
                        crate::notifications::Decision::Block
                    }
                });
                self.decide_site(&origin, false, decision);
            }
            UiEvent::GeometryChanged => {
                self.close_autofill_popup();
                self.layout_views();
            }
            UiEvent::DockDevtools(side) => self.set_devtools_side(devtools_dock(side)),
            UiEvent::MinimizeWindow => self.ui.window().set_minimized(true),
            UiEvent::ToggleMaximizeWindow => {
                let maximized = !self.ui.window().is_maximized();
                self.ui.window().set_maximized(maximized);
                self.ui.set_window_maximized(maximized);
            }
            UiEvent::CloseWindow => self.close_window("the window's close button"),
            UiEvent::SystemCloseWindow => self.close_window(
                "the window was closed by the system (Alt+F4, taskbar or Task Manager)",
            ),
            #[cfg(target_os = "macos")]
            UiEvent::QuitApplication => self.quit("macOS Quit"),
            UiEvent::RefreshImport => self.refresh_import(),
            UiEvent::ImportRun { bookmarks, history } => self.run_import(bookmarks, history),
            UiEvent::ImportPasswordsCsv => self.import_passwords_csv(),
            UiEvent::AutofillTabChanged(tab) => self.set_autofill_tab(tab),
            UiEvent::PasswordSearch(q) => self.set_autofill_search(q),
            UiEvent::ToggleReveal(id) => self.toggle_autofill_reveal(id),
            UiEvent::CopyPassword(id) => {
                self.copy_autofill_secret(crate::autofill::EntryKind::Password, id)
            }
            UiEvent::CopyCard(id) => {
                self.copy_autofill_secret(crate::autofill::EntryKind::Card, id)
            }
            UiEvent::CopyAddress(id) => {
                self.copy_autofill_secret(crate::autofill::EntryKind::Address, id)
            }
            UiEvent::ToggleAutofillTier(id) => self.toggle_autofill_tier(id),
            UiEvent::DeleteAutofillEntry(id) => self.delete_autofill_entry(id),
            UiEvent::StartAutofillAdd => self.start_autofill_add(),
            UiEvent::StartAutofillEdit(id) => self.start_autofill_edit(id),
            UiEvent::SaveAutofillEdit => self.save_autofill_edit(),
            UiEvent::CancelAutofillEdit => self.cancel_autofill_edit(),
            UiEvent::RemoveNeverSaveSite(site) => self.remove_never_save_site(site),
            UiEvent::AutofillPrompt(answer) => self.answer_autofill_prompt(answer),
            UiEvent::AutofillPromptUsername(name) => self.edit_autofill_prompt_username(&name),
            UiEvent::PasswordsMenu(at) => self.passwords_menu(at),
            UiEvent::AutofillPopupPick(row) => self.pick_autofill_suggestion(row),
            UiEvent::AutofillPopupPlace => self.place_autofill_popup(),
            UiEvent::AutofillFillTimeout(req_id) => self.finish_agent_fill(req_id),
            UiEvent::OpenUrlFromOtherInstance(url) => {
                // A link clicked in another app: the window comes up front, like Chrome's.
                if let Some(hwnd) = self.hwnd {
                    // Users start Tachyon again when they cannot find its window, so this is
                    // where a "vanished" window shows what state it was really in.
                    let before = win::window_state(hwnd);
                    let foreground = win::bring_to_front(hwnd);
                    win::focus_main_window(hwnd);
                    log!(
                        "another launch{}: window was {before}; foreground {}; now {}",
                        if url.is_empty() {
                            String::new()
                        } else {
                            " opened a URL".into()
                        },
                        if foreground { "granted" } else { "refused" },
                        win::window_state(hwnd)
                    );
                }
                // A link from another app opens at the end of the strip, as in Chrome.
                if let Some(url) = url_input::to_url(&url, &self.cfg.search_url) {
                    let idx = self.push_tab(url, String::new());
                    self.activate(idx);
                }
            }
        }
    }

    fn run_shortcut(&mut self, shortcut: Shortcut) {
        if shortcut == Shortcut::Escape && self.ui.get_zoom_open() {
            self.dismiss_transient();
            return;
        }
        let count = self.tabs.len();
        match shortcut {
            // Switching tabs counts in activate_for, and Home in open_url.
            Shortcut::Back | Shortcut::Forward | Shortcut::Reload | Shortcut::HardReload => {
                self.user_navigation(self.active)
            }
            Shortcut::Stop | Shortcut::Escape => {
                self.user_touch_reason(self.active, "user_stopped")
            }
            _ => {}
        }
        match shortcut {
            Shortcut::Plugin(chord) => self.run_plugin_shortcut(chord),
            Shortcut::NewTab | Shortcut::NewPrivateTab => {
                let private = shortcut == Shortcut::NewPrivateTab;
                let idx = self.open_at_end(String::new());
                self.tabs[idx].private = private;
                self.activate(idx);
                if private {
                    self.set_status("Private tab: cookies, history, and cache are not saved");
                }
            }
            Shortcut::CloseTab => self.close_tab_for(self.active, ResumeCause::UserInput),
            Shortcut::ReopenClosedTab => {
                if let Some((t, at)) = self.closed.pop() {
                    // Back where it was, as in Chrome.
                    let idx = self.insert_tab(at, t.url, t.title, None);
                    let id = self.tabs[idx].id;
                    self.tabs[idx].pinned = t.pinned;
                    self.settle_tabs();
                    if let Some(idx) = self.index_of(id) {
                        self.activate(idx);
                    }
                }
            }
            // Chrome's Ctrl+Tab passes over the tabs of a folded group.
            Shortcut::NextTab | Shortcut::PrevTab => {
                let step = if shortcut == Shortcut::NextTab {
                    1
                } else {
                    count - 1
                };
                if let Some(i) = (1..count)
                    .map(|k| (self.active + k * step) % count)
                    .find(|&i| !self.is_folded(&self.tabs[i]))
                {
                    self.select_by_user(i);
                }
            }
            Shortcut::SelectTab(i) => {
                if i < count {
                    self.select_by_user(i);
                }
            }
            Shortcut::LastTab => self.select_by_user(count - 1),
            Shortcut::FocusAddress => self.focus_address(),
            Shortcut::ToggleBookmark => {
                let tab = &self.current.tabs[self.current.active];
                if storage::is_recordable(&tab.url) {
                    let added = self.bookmarks.toggle(&tab.url, &tab.title);
                    self.save_bookmarks();
                    self.set_status(if added {
                        "Bookmark added"
                    } else {
                        "Bookmark removed"
                    });
                    self.refresh_bookmarks();
                    self.refresh_toolbar();
                }
            }
            Shortcut::ShowBookmarks => self.show_page(Page::Bookmarks),
            Shortcut::ShowHistory => self.show_page(Page::History),
            Shortcut::ShowDownloads => self.toggle_downloads(false),
            Shortcut::Reload => self.reload_active(),
            Shortcut::ToggleFullScreen => {
                self.user_fullscreen = !self.user_fullscreen;
                self.apply_fullscreen();
            }
            Shortcut::ExitFullScreen => {
                if self.user_fullscreen {
                    self.user_fullscreen = false;
                    self.apply_fullscreen();
                }
            }
            Shortcut::ToggleDevtools => self.toggle_devtools(),
            Shortcut::ReloadTheme => self.reload_theme(),
            Shortcut::NewWindow => self.open_window(String::new(), false),
            Shortcut::CloseWindow => self.close_window("Ctrl+Shift+W"),
            Shortcut::MoveTabLeft | Shortcut::MoveTabRight => {
                if let Some(to) = self.step_target(self.active, shortcut == Shortcut::MoveTabRight)
                {
                    self.move_tab(self.active, to);
                }
            }
            Shortcut::FocusSearch => {
                self.focus_address();
                self.ui.set_address(SharedString::new());
            }
            Shortcut::Back => self.go_back(),
            Shortcut::Forward => self.with_active_view(WebView::go_forward),
            Shortcut::Home => self.open_url(String::new()),
            Shortcut::HardReload => match self.page() {
                Page::Web => self.reload_tab(self.active, true),
                _ => self.reload_active(),
            },
            Shortcut::Stop => self.with_active_view(WebView::stop),
            // Chrome's Esc: the find bar closes first, then a loading page stops.
            Shortcut::Escape => {
                if self.ui.get_auth_id() != 0 {
                    self.answer_auth(self.ui.get_auth_id(), None);
                } else if self.tabs[self.active].find.is_some() {
                    self.close_find();
                } else if self.tabs[self.active].loading {
                    self.with_active_view(WebView::stop);
                }
            }
            Shortcut::Find => self.open_find(),
            Shortcut::FindNext => self.find_step(true),
            Shortcut::FindPrevious => self.find_step(false),
            Shortcut::ToggleBookmarksBar => self.toggle_bookmarks_bar(),
            Shortcut::ClearBrowsingData => self.show_page(Page::History),
            Shortcut::OpenFile => self.open_file(),
            Shortcut::SavePage => {
                let url = self.tabs[self.active].url.clone();
                if self.page() == Page::Web && storage::is_recordable(&url) {
                    self.with_active_view(|view| view.download(&url));
                }
            }
            Shortcut::Print => {
                if self.page() == Page::Web {
                    self.with_active_view(WebView::print);
                }
            }
            Shortcut::ViewSource => {
                let (id, url) = (self.tabs[self.active].id, &self.tabs[self.active].url);
                if self.page() == Page::Web && storage::is_recordable(url) {
                    let url = format!("view-source:{url}");
                    self.forget_openers();
                    let idx = self.insert_tab(self.active + 1, url, String::new(), Some(id));
                    // Like Alt+Enter: The user's own tab, even beside an agent's.
                    self.user_touch(idx);
                    self.activate(idx);
                }
            }
            Shortcut::ZoomIn | Shortcut::ZoomOut | Shortcut::ResetZoom => {
                if let Some(view) = &self.tabs[self.active].view {
                    let factor = if shortcut == Shortcut::ResetZoom {
                        1.0
                    } else {
                        shortcuts::zoom_step(view.zoom(), shortcut == Shortcut::ZoomIn)
                    };
                    self.set_site_zoom(self.active, factor);
                    self.show_zoom();
                }
            }
            Shortcut::OpenDevtools => {
                if self.devtools_view.is_none() && !self.devtools_creating {
                    self.toggle_devtools();
                }
            }
            Shortcut::OpenMainMenu => self.ui.invoke_open_main_menu(),
        }
    }

    /// Ctrl+N: a new window the size of this one, with one tab on `url` (the new tab page when
    /// empty). Its tabs open, close and move like any window's.
    fn open_window(&mut self, url: String, private: bool) {
        let (width, height) = self.restored_size();
        let state = WindowState {
            width,
            height,
            maximized: self.ui.window().is_maximized(),
        };
        let Some(id) = self.new_window(Some(state), None) else {
            return;
        };
        let idx = self.push_tab(url, String::new());
        self.tabs[idx].private = private;
        self.focused = id;
        self.activate(idx);
    }

    /// Enter in the address bar with a modifier, as in Chrome: Ctrl adds www. and .com to a bare
    /// name, Alt opens the page in a new tab beside this one, Shift in a new window.
    fn navigate_with(&mut self, text: String, ctrl: bool, shift: bool, alt: bool) {
        let text = if ctrl {
            url_input::with_www_com(&text)
        } else {
            text
        };
        let Some(url) = url_input::to_url_with_bangs(&text, &self.cfg.search_url, &self.cfg.bangs)
        else {
            return;
        };
        if !shift && !alt {
            self.open_url(url);
            return;
        }
        // This tab's bar shows its own page again.
        self.reset_address();
        if shift {
            let private = self.tabs[self.active].private;
            self.open_window(url, private);
        } else {
            // At the end of the strip, as Chrome's Alt+Enter, or of the group of the agent tab it
            // was typed in: it joins that group, but the user opened it.
            let opener = self.tabs[self.active].id;
            self.forget_openers();
            let idx = self.insert_tab(self.tabs.len(), url, String::new(), Some(opener));
            self.tabs[idx].opener_until_switch = true;
            self.user_touch(idx);
            self.activate(idx);
        }
    }

    /// Ctrl+O: a file from disk, in this tab.
    fn open_file(&mut self) {
        let Some(hwnd) = self.hwnd else { return };
        let Some(path) = platform::open_file_dialog(hwnd) else {
            return;
        };
        if let Some(url) = url_input::to_url(&path.to_string_lossy(), &self.cfg.search_url) {
            self.open_url(url);
        }
    }

    /// Ctrl+F: the find bar over this tab, its text selected to type over. It starts with what
    /// was looked for last, whose matches light up again, as in Chrome.
    fn open_find(&mut self) {
        if self.page() != Page::Web {
            return;
        }
        let last = self.last_find.clone();
        let tab = &mut self.current.tabs[self.current.active];
        let opening = tab.find.is_none();
        let text = tab.find.get_or_insert(last).clone();
        if opening {
            // Never what is looked for: that is the user's.
            log!("tab {}: find in page opened", tab.id);
            self.show_find_text();
        }
        self.refresh_toolbar();
        if let Some(hwnd) = self.hwnd {
            win::focus_main_window(hwnd);
        }
        self.ui.invoke_focus_find();
        if opening && !text.is_empty() {
            self.with_active_view(|view| view.find(&text, true, false));
        }
    }

    /// F3, Ctrl+G, Enter in the find bar: the next match, or the previous one. With the bar
    /// closed, F3 opens it as Ctrl+F does.
    fn find_step(&mut self, forward: bool) {
        if self.page() != Page::Web {
            return;
        }
        match self.tabs[self.active].find.clone() {
            None => self.open_find(),
            Some(text) if !text.is_empty() => {
                self.with_active_view(|view| view.find(&text, forward, true))
            }
            Some(_) => {}
        }
    }

    /// What the find bar looks for changed: a new search, from the top.
    fn find_edited(&mut self, text: String) {
        let Some(tab) = self.current.tabs.get_mut(self.current.active) else {
            return;
        };
        if tab.find.is_none() {
            return; // closed while the keystroke was on its way
        }
        tab.find = Some(text.clone());
        if !tab.private {
            self.last_find = text.clone();
        }
        if text.is_empty() {
            tab.find_count = -1;
            self.with_active_view(|view| view.stop_finding(true));
            self.refresh_toolbar();
        } else {
            self.with_active_view(|view| view.find(&text, true, false));
        }
    }

    /// Esc or the bar's close button. The search ends the way Chrome's find bar ends it (keeping
    /// the selection rather than clearing it), and the keys go back to the page.
    fn close_find(&mut self) {
        let Some(tab) = self.current.tabs.get_mut(self.current.active) else {
            return;
        };
        if tab.find.take().is_none() {
            return;
        }
        match tab.find_count {
            ..0 => log!("tab {}: find in page closed, nothing looked for", tab.id),
            n => log!("tab {}: find in page closed, {n} matches", tab.id),
        }
        tab.find_count = -1;
        self.with_active_view(|view| view.stop_finding(false));
        self.refresh_toolbar();
        // The bar's field is gone: Slint would be left with nothing focused.
        self.ui.invoke_focus_shortcuts();
        if self.page() == Page::Web {
            self.with_active_view(WebView::focus);
        }
    }

    /// Ctrl+Shift+B and the ⋮ menu's switch.
    fn toggle_bookmarks_bar(&mut self) {
        let mut s = self.settings_data();
        s.show_bookmarks_bar = !self.cfg.show_bookmarks_bar;
        self.save_settings(s);
    }

    fn reload_active(&mut self) {
        match self.page() {
            Page::Web => self.reload_tab(self.active, false),
            Page::History => self.refresh_history(),
            Page::Extensions => self.request_extension_list(),
            Page::Passwords => self.load_autofill_page(),
            _ => {}
        }
    }

    fn reload_tab(&mut self, idx: usize, bypass_cache: bool) {
        self.tabs[idx].clear_exited_unresponsive();
        // The blocked site or certificate warning is what the tab shows, so reload it.
        if let Some(url) = self.tabs[idx]
            .cert_error
            .as_ref()
            .map(|c| c.info.url.clone())
            .or_else(|| self.tabs[idx].blocked.as_ref().map(|s| s.url.clone()))
        {
            self.load(idx, url);
            return;
        }
        self.wake_agent_page(idx, ResumeCause::Navigation);
        let tab = &self.tabs[idx];
        let Some(view) = &tab.view else {
            self.ensure_view(idx);
            return;
        };
        if tab.work.canvas {
            // The outer document owns the agent connection, pending updates and
            // feedback. Reload just the visible document from its in-memory source.
            view.execute_script("window.__tachyonReload()", |result| {
                if let Err(e) = result {
                    log!("Canvas reload failed: {e}");
                }
            });
        } else if bypass_cache {
            view.reload_ignore_cache();
        } else {
            view.reload();
        }
    }

    /// Back leaves a certificate warning or blocked page before going back in history.
    fn go_back(&mut self) {
        if !self.leave_cert_error() && !self.leave_blocked() {
            self.with_active_view(WebView::go_back);
        }
    }

    fn with_active_view(&self, f: impl FnOnce(&WebView)) {
        if let Some(view) = self.tabs.get(self.active).and_then(|t| t.view.as_ref()) {
            f(view);
        }
    }

    fn edit_file(&mut self, path: &Path, create: impl FnOnce(&Self) -> std::io::Result<()>) {
        let ready = match path.metadata() {
            Ok(info) if info.is_file() => Ok(()),
            Ok(_) => Err(std::io::Error::other("Expected a regular file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => create(self),
            Err(e) => Err(e),
        };
        match ready {
            Ok(()) => self.open_in_notepad(path),
            Err(e) => self.report(Problem::new(
                notices::Topic::Theme,
                format!(
                    "Could not open {} for editing. Check folder permissions and try again.",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
                format!("{}: {e}", path.display()),
            )),
        }
    }

    fn open_in_notepad(&self, path: &Path) {
        #[cfg(windows)]
        {
            if std::process::Command::new("notepad.exe")
                .arg(path)
                .spawn()
                .is_err()
            {
                win::shell_open(&self.paths.root);
            }
        }
        #[cfg(not(windows))]
        {
            win::shell_open(path);
        }
    }

    fn focus_address(&mut self) {
        if let Some(hwnd) = self.hwnd {
            win::focus_main_window(hwnd);
        }
        self.ui.invoke_focus_address();
    }

    /// Says a copy worked, and takes down an earlier failure's notice.
    fn copied(&mut self, message: &str) {
        self.set_status(message);
        if self.notices.close_topic(notices::Topic::Clipboard) {
            self.refresh_notices();
        }
    }

    fn clipboard_failed(&mut self) {
        self.show_notice(
            notices::Topic::Clipboard,
            "Could not copy. Another app may have the clipboard open; try again.",
            None,
        );
    }

    fn set_status(&mut self, message: &str) {
        self.status_message = message.to_string();
        self.status_message_ms = self.now_ms();
        self.status_window = self.win;
        self.refresh_status();
    }

    // Tabs

    fn push_tab(&mut self, url: String, title: String) -> usize {
        let at = self.tabs.len();
        self.insert_tab(at, url, title, None)
    }

    /// A new tab of the user's at the end of the strip, as Ctrl+T opens it. Like Chrome it remembers
    /// the tab it came from until another tab comes up, so closing it right away goes back.
    fn open_at_end(&mut self, url: String) -> usize {
        let from = self.tabs.get(self.active).map(|t| t.id);
        self.forget_openers();
        let idx = self.push_tab(url, String::new());
        let tab = &mut self.tabs[idx];
        tab.strip_opener = from;
        tab.opener_until_switch = true;
        idx
    }

    fn insert_tab(
        &mut self,
        at: usize,
        url: String,
        title: String,
        opener: Option<TabId>,
    ) -> usize {
        let idx = self.insert_unsettled(at, url, title, opener);
        let id = self.tabs[idx].id;
        self.settle_tabs();
        self.index_of(id).unwrap_or(idx)
    }

    /// An agent's new tab goes at the end of its group, as Chrome's "New tab in group", and the
    /// group's first tab at the end of the strip, where a new tab opens.
    fn insert_agent_tab(
        &mut self,
        url: String,
        owner: mcp::agent::Identity,
        group: Option<&str>,
    ) -> usize {
        let key = group.unwrap_or(&owner.session).to_string();
        let at = self.run_of(&key).map_or(self.tabs.len(), |run| run.end);
        let idx = self.insert_unsettled(at, url, String::new(), None);
        let idx = self.join_group(idx, &key, Some(&owner.label));
        self.tabs[idx].work.owner = Some(owner);
        idx
    }

    fn insert_unsettled(
        &mut self,
        at: usize,
        url: String,
        title: String,
        opener: Option<TabId>,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = Tab::new(id, url, title);
        // A popup must never escape a private or agent session.
        if let Some(parent) = opener.and_then(|id| self.index_of(id)) {
            let parent = &self.tabs[parent];
            tab.private = parent.private;
            tab.agent = parent.agent;
            tab.group = parent.group.clone();
            tab.loose = parent.loose;
            tab.work = parent.work.popup();
            tab.muted = parent.muted;
        }
        tab.opener = opener;
        tab.strip_opener = opener;
        tab.last_active_ms = self.now_ms();
        tab.favicon = self.favicons.borrow_mut().get(&tab.url).unwrap_or_default();
        let at = self.fit(at, &tab);
        self.plugin_tab_opened(id);
        self.tabs.insert(at, tab);
        if at <= self.active && self.tabs.len() > 1 {
            self.active += 1;
        }
        self.fix_membership(at);
        self.session_dirty = true;
        at
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// What the active tab shows.
    fn page(&self) -> Page {
        self.tabs
            .get(self.active)
            .map_or(Page::NewTab, |t| page_of(&t.url))
    }

    fn activate(&mut self, idx: usize) {
        self.activate_for(idx, ResumeCause::Activation);
    }

    fn activate_for(&mut self, idx: usize, cause: ResumeCause) {
        if idx >= self.tabs.len() {
            return;
        }
        self.dismiss_huds();
        if matches!(cause, ResumeCause::UserInput) && !self.tabs[idx].agent {
            self.user_touch(idx);
        }
        let now = self.now_ms();
        if idx != self.active {
            self.remember_zoom(self.active);
            if let Some(old) = self.current.tabs.get_mut(self.current.active) {
                old.last_active_ms = now;
                if page_of(&old.url) == Page::Settings
                    && self.current.ui.get_page() == Page::Settings
                {
                    old.pending_section = Some(self.current.ui.get_settings_section());
                }
                if std::mem::take(&mut old.opener_until_switch) {
                    old.strip_opener = None;
                }
            }
            self.active = idx;
            log!(
                "tab {}: switched to ({}, {} tabs)",
                self.tabs[idx].id,
                self.tabs[idx].site(),
                self.tabs.len()
            );
            // A video that was playing full screen is no longer the tab on screen.
            if self.page_fullscreen {
                self.page_fullscreen = false;
                self.apply_fullscreen();
            }
        }
        let page = self.page();
        // Docked DevTools inspect one tab's page; left open they would show it over another tab.
        let inspected = self.tabs[idx].id == self.devtools_tab && page == Page::Web;
        if !inspected && (self.devtools_view.is_some() || self.devtools_creating) {
            self.close_devtools();
        }
        self.suggestions_open = false;
        self.address_edited = false;
        if std::mem::take(&mut self.tabs[idx].crashed) {
            self.say_crashed(idx, true);
        }
        self.close_autofill_popup();
        self.sync_download_button();
        let tab = &mut self.tabs[idx];
        tab.last_active_ms = now;
        tab.resume(cause);
        // An internal page loads its data as it comes on screen, when its fields start out empty.
        let desk_slot = desk::slot(&tab.url);
        if page == Page::Settings {
            if let Some(section) = tab.pending_section.take() {
                self.ui.set_settings_section(section);
            }
        }
        if page != self.ui.get_page() || desk_slot.is_some_and(|n| n != self.ui.get_desk_slot()) {
            self.release_page_list();
            if self.ui.get_page() == Page::Passwords {
                self.forget_autofill_page();
            }
            if self.ui.get_page() == Page::Desk {
                desk::hide(&self.ui);
            }
            self.ui.set_page(page);
            match page {
                Page::Desk => {
                    let number = desk_slot.unwrap_or(1);
                    self.ui.set_desk_slot(number);
                    self.ui.set_desk_error(SharedString::new());
                    self.ui.set_desk_name(desk::saved_name(number));
                    if !self.minimized {
                        self.ui.invoke_desk_action("view".into(), 0., 0., "".into());
                    }
                }
                Page::Bookmarks => self.refresh_bookmarks_page(),
                Page::History => {
                    self.history_query.clear();
                    self.refresh_history();
                }
                Page::Extensions => {
                    self.set_extensions_message(SharedString::new());
                    self.request_extension_list();
                }
                Page::Settings => {
                    let settings = self.settings_data();
                    self.each_ui(|ui| ui.set_settings(settings.clone()));
                    self.refresh_chromium();
                    self.ui.set_default_browser(platform::is_default_browser());
                }
                Page::Import => {
                    if self.import_profiles.is_empty() {
                        self.refresh_import();
                    }
                }
                Page::Passwords => self.load_autofill_page(),
                Page::NewTab | Page::Web => {}
            }
        }
        self.ensure_view(idx);
        self.layout_views();
        match page {
            Page::NewTab => {
                self.refresh_top_sites();
                self.focus_address();
            }
            // A window still waiting for its native window has no page to focus yet.
            Page::Web if self.hwnd.is_none() => {}
            Page::Web => self.with_active_view(WebView::focus),
            // Keys belong to the page on screen, not to a WebView hidden behind it.
            _ => {
                if let Some(hwnd) = self.hwnd {
                    win::focus_main_window(hwnd);
                }
                self.ui.invoke_focus_shortcuts();
            }
        }
        self.reopen_devtools();
        self.session_dirty = true;
        self.show_find_text();
        self.refresh_all();
        self.apply_policy(false);
    }

    /// Puts the active tab's find text in the bar, when it opens or another tab comes up. Never
    /// while it is open on the same tab: the field is ahead of the keystrokes still queued here.
    fn show_find_text(&self) {
        if let Some(text) = self.tabs.get(self.active).and_then(|t| t.find.as_deref()) {
            self.ui.set_find_text(text.into());
        }
    }

    fn close_tab(&mut self, idx: usize) {
        self.close_tab_for(idx, ResumeCause::Activation);
    }

    /// An agent's close never quits the browser: its last tab gets a blank
    /// tab first. That personal tab sorts ahead of agent tabs, so find the
    /// closing tab again by ID.
    fn close_agent_tab(&mut self, idx: usize) {
        let id = self.tabs[idx].id;
        if self.tabs.len() == 1 && self.parked.is_empty() {
            self.push_tab(String::new(), String::new());
        }
        if let Some(idx) = self.index_of(id) {
            self.close_tab(idx);
        }
    }

    fn close_tab_for(&mut self, idx: usize, cause: ResumeCause) {
        if idx >= self.tabs.len() {
            return;
        }
        // Closing the last tab closes the browser (like Chrome). Quitting this way means the user
        // finished with those tabs, so the next start is blank; closing the window with X restores.
        if self.tabs.len() == 1 && self.parked.is_empty() {
            self.forget_session = true;
            self.quit("the last tab was closed");
            return;
        }
        let selected = idx == self.active;
        let next = if selected { self.successor(idx) } else { None };
        self.plugin_tab_closing(idx);
        let canvas = self.canvas_geometry(&self.tabs[idx]);
        let tab = self.tabs.remove(idx);
        if tab.private {
            self.forget_private_downloads();
        }
        Self::record_closed_tab(&mut self.closed_tabs, &tab);
        log!("tab {}: closed ({})", tab.id, tab.site());
        Self::remember_closed(&mut self.closed, &tab, idx);
        if self.tabs.is_empty() {
            // Its window goes with it; the other windows stay.
            self.dispose_tab(tab, canvas);
            self.drop_window();
            return;
        }
        self.pass_on_openers(tab.id, tab.strip_opener);
        let had_view = tab.view.is_some();
        self.dispose_tab(tab, canvas);
        if had_view {
            self.memory_sampler.invalidate();
        }
        self.session_dirty = true;

        if idx < self.active {
            self.active -= 1;
        } else if selected {
            // As in Chrome: a tab it opened, else its opener's other tabs or its opener (back to
            // the page after a login popup), else its neighbour.
            self.active = next.unwrap_or(idx.min(self.tabs.len() - 1));
        }
        let active = self.active;
        self.activate_for(
            active,
            if selected {
                cause
            } else {
                ResumeCause::Activation
            },
        );
    }

    /// Records a closed agent tab's ID and owning session (capped at 256 entries).
    fn record_closed_tab(closed_tabs: &mut std::collections::VecDeque<(TabId, String)>, tab: &Tab) {
        let Some(owner) = &tab.work.owner else {
            return;
        };
        if closed_tabs.len() >= 256 {
            closed_tabs.pop_front();
        }
        closed_tabs.push_back((tab.id, owner.session.clone()));
    }

    /// Keeps a closed tab for Ctrl+Shift+T, with the place it had on the strip.
    fn remember_closed(closed: &mut Vec<(SessionTab, usize)>, tab: &Tab, at: usize) {
        if !tab.url.is_empty() && !tab.private {
            closed.push((
                SessionTab {
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    pinned: tab.pinned,
                    agent: None,
                },
                at,
            ));
            if closed.len() > 25 {
                closed.remove(0);
            }
        }
    }

    fn navigate_active(&mut self, url: String) {
        let idx = self.active;
        self.load(idx, url);
        self.activate(idx);
    }

    /// Opens a URL from the bookmarks bar, a suggestion or an internal page, in the active tab like
    /// Chrome's history and bookmarks pages do.
    fn open_url(&mut self, url: String) {
        self.user_navigation(self.active);
        // Typing an address or picking a bookmark starts something new, as Chrome sees it,
        // unless it fills a new tab just opened at the end of the strip.
        if !(self.page() == Page::NewTab && self.active + 1 == self.tabs.len()) {
            self.forget_openers();
        }
        self.navigate_active(url);
    }

    /// Points a tab at `url`. A web page loads in the tab's WebView; an internal page lets go of it.
    fn load(&mut self, idx: usize, url: String) {
        self.tabs[idx].clear_exited_unresponsive();
        self.wake_agent_page(idx, ResumeCause::Navigation);
        let page = page_of(&url);
        let tab = &mut self.current.tabs[idx];
        if tab.work.canvas {
            if url == mcp::agent::canvas::URL {
                self.reload_tab(idx, false);
                return;
            }
            // The address bar updates tab.url before SourceChanged arrives.
            tab.work.canvas = false;
        }
        // An internal page's title is not the web page's, which brings its own once it loads.
        if page_of(&tab.url) != Page::Web {
            tab.title.clear();
        }
        if let Some(state) = tab.cert_error.take() {
            if let Some(view) = &tab.view {
                view.cancel_cert_error();
            }
            tab.work.load_error = None;
            tab.title = state.title().to_string();
        }
        if let Some(site) = tab.blocked.take() {
            tab.work.load_error = None;
            tab.title = site.title;
        }
        tab.protocol_prompt = None;
        tab.pending_section = settings_section(&url);
        tab.url = url;
        self.session_dirty = true;
        if page != Page::Web {
            tab.title = INTERNAL_PAGES
                .iter()
                .find(|p| p.0 == page)
                .map_or("", |p| p.2)
                .to_string();
            tab.favicon = Image::default();
            tab.drop_view();
            // A WebView still on its way is closed when it arrives (on_view_created).
            tab.creating = false;
            return;
        }
        tab.loading = true;
        if tab.view.is_some() {
            tab.navigate_view();
        } else {
            self.ensure_view(idx);
        }
    }

    /// Creates the WebView for a tab that shows a web page but has none yet.
    fn ensure_view(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        if !tab.can_ensure_view() {
            return;
        }
        let (Some(_), Some(hwnd)) = (&self.env, self.hwnd) else {
            if tab.agent {
                self.tabs[idx].loading = true;
            }
            self.create_environment();
            return;
        };
        let id = tab.id;
        // Apply mute before the first navigation can play audio.
        let defer_load = tab.muted;
        let requested = if defer_load {
            String::new()
        } else {
            tab.url.clone()
        };
        let profile = webview::Profile::for_tab(tab.private);
        self.tabs[idx].creating = true;
        self.tabs[idx].loading = true;
        let bounds = self.effective_web_view_bounds();
        let blocklist = self.cfg.adblock.then(|| self.blocklist.clone());
        let initial_url = if defer_load { "" } else { &self.tabs[idx].url };
        let started = webview::create_view(
            initial_url,
            hwnd,
            bounds,
            profile,
            id,
            self.tabs[idx].agent,
            u32::from(self.cfg.hold_stepped_animations) * self.page_hz,
            self.cfg.rest_unseen_animations,
            blocklist,
            self.tabs[idx].blocks.clone(),
            move |result| {
                post(Event::ViewCreated {
                    tab: id,
                    requested,
                    result,
                });
            },
        );
        if let Err(e) = started {
            log!("CEF create_view failed: {e}");
            self.tabs[idx].creating = false;
            self.tabs[idx].loading = false;
            self.show_view_error(&e);
        }
    }

    fn show_view_error(&mut self, error: &str) {
        self.show_notice(
            notices::Topic::Page,
            format!("Tachyon could not open a page: {error}"),
            None,
        );
    }

    fn on_view_created(&mut self, id: TabId, requested: String, result: Result<WebView, String>) {
        let Some(idx) = self
            .index_of(id)
            .filter(|&i| page_of(&self.tabs[i].url) == Page::Web)
        else {
            // Tab closed, or turned into an internal page, while its WebView was being created.
            drop(result);
            return;
        };
        self.tabs[idx].creating = false;
        let result = result.and_then(|view| {
            let tab = &self.tabs[idx];
            if tab.muted {
                view.set_muted(true, tab.agent)?;
            }
            Ok(view)
        });
        match result {
            Ok(view) => {
                log!("tab {id}: page view created ({})", self.tabs[idx].site());
                // An agent reloading a crashed background tab clears its mark.
                self.tabs[idx].crashed = false;
                self.tabs[idx].clear_exited_unresponsive();
                // The tab may have moved to another window while its page was being made.
                if let Some(hwnd) = self.hwnd {
                    if idx != self.active {
                        view.set_visibility(self.tabs[idx].background_visibility());
                    }
                    if let Err(e) = view.set_parent(hwnd) {
                        log!(
                            "tab {id}: cannot attach new page to window {}: {e}",
                            self.win
                        );
                    }
                }
                if !self.tabs[idx].private && logging::enabled(Level::Debug) {
                    view.set_page_log(true);
                }
                if self.tabs[idx].agent || self.tabs[idx].work.busy() {
                    view.observe_dialogs();
                }
                if self.tabs[idx].agent {
                    view.set_agent(true);
                }
                let auto_download = self.tabs[idx].agent
                    && (!self.tabs[idx].work.important || self.tabs[idx].work.canvas);
                view.set_agent_auto_download(auto_download);
                if auto_download {
                    view.set_download_targets(
                        self.tabs[idx].work.next_download_target.clone(),
                        self.tabs[idx].work.tab_download_dir.clone(),
                    );
                }
                view.set_look(self.look(&self.tabs[idx].url));
                let tab = &mut self.tabs[idx];
                // Navigate deferred tabs for the first time here. Other tabs only
                // need this when the URL changed while creating the view.
                tab.view = Some(view);
                if tab.url != requested {
                    tab.navigate_view();
                }
                tab.suspended = false;
                self.resolve_permissions(idx);
                self.memory_sampler.invalidate();
                self.apply_zoom(idx);
                self.layout_views();
                // Focus the page unless the user has started typing a new address meanwhile.
                if idx == self.active && !self.address_edited {
                    self.with_active_view(WebView::focus);
                }
            }
            Err(e) => {
                log!("tab {id}: cannot create WebView: {e}");
                self.tabs[idx].loading = false;
                self.show_view_error(&e);
                self.tabs[idx].work.load_error = Some(e);
            }
        }
        self.refresh_all();
        self.apply_policy(false);
    }

    fn web_shown(&self) -> bool {
        self.page() == Page::Web
            && self
                .tabs
                .get(self.active)
                .is_some_and(|t| t.blocked.is_none() && t.cert_error.is_none())
            && !self.suggestions_open
            && !self.minimized
            && !self.occluded
            && self.hwnd.is_some()
    }

    fn active_occluded_visibility(&self) -> PageVisibility {
        let needs_frames = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.work.needs_frames() || (t.agent && t.work.direct_cdp));
        if needs_frames {
            PageVisibility::Covered
        } else {
            PageVisibility::Background
        }
    }

    /// Shows the active tab's WebView over the page area (or hides it when a Slint page or the
    /// suggestion list needs that space), hides the others, and positions the DevTools view.
    fn layout_views(&mut self) {
        let show = self.web_shown();
        if !show && !self.user_fullscreen {
            self.dismiss_huds();
        } else {
            self.place_huds();
        }
        let visibility = if show {
            PageVisibility::Shown
        } else if self.minimized {
            PageVisibility::Background
        } else if self.occluded {
            self.active_occluded_visibility()
        } else {
            PageVisibility::Covered
        };
        let bounds = self.measure_web_view();
        let mut active_host = None;
        for (i, tab) in self.tabs.iter().enumerate() {
            let Some(view) = &tab.view else { continue };
            if i == self.active {
                trace!(
                    "layout: tab {} at {:?}, shown={show}",
                    tab.id,
                    (bounds.left, bounds.top, bounds.right, bounds.bottom)
                );
                if !self.minimized {
                    view.set_bounds(bounds);
                }
                view.set_visibility(visibility);
                active_host = view.host();
            } else {
                view.set_visibility(tab.background_visibility());
            }
        }
        if let Some(hwnd) = self.hwnd {
            win::set_active_host(hwnd, active_host);
        }

        if let Some(view) = &self.devtools_view {
            if !self.minimized {
                view.set_bounds(self.devtools_bounds());
            }
            view.set_visibility(visibility);
        }
    }

    /// Hides every piece of chrome and gives the page the whole window, or puts it all back.
    fn apply_fullscreen(&mut self) {
        let on = self.page_fullscreen || self.user_fullscreen;
        // Esc is only taken from the page while *we* are the ones holding full screen; a page's
        // own full screen leaves on Esc by itself.
        webview::set_browser_fullscreen(self.user_fullscreen && !self.page_fullscreen);
        if on == self.ui.get_fullscreen() {
            self.fullscreen_hint();
            return;
        }
        self.ui.set_fullscreen(on);
        self.ui.window().set_fullscreen(on);
        // The omnibox is hidden now; if it had the focus, F11 would no longer reach us.
        if on {
            self.ui.invoke_focus_shortcuts();
        }
        self.fullscreen_hint();
        // The chrome is gone, so `web-slot` has grown. Slint reports that through
        // `content-geometry-changed`, but move the native views now so there is no blank frame.
        self.layout_views();
        if win::is_software_renderer() {
            if let Some(hwnd) = self.hwnd {
                win::repaint_all(hwnd);
            }
        }
    }

    fn rect_from(&self, x: f32, y: f32, w: f32, h: f32) -> Bounds {
        let scale = self.ui.window().scale_factor();
        let (x, y, w, h) = (x * scale, y * scale, w * scale, h * scale);
        Bounds {
            left: x.round() as i32,
            top: y.round() as i32,
            right: (x + w).round() as i32,
            bottom: (y + h).round() as i32,
        }
    }

    fn web_view_bounds(&self) -> Bounds {
        self.rect_from(
            self.ui.get_web_view_x(),
            self.ui.get_web_view_y(),
            self.ui.get_web_view_width(),
            self.ui.get_web_view_height(),
        )
    }

    fn measure_web_view(&mut self) -> Bounds {
        let current = self.web_view_bounds();
        if current.width() > 1 && current.height() > 1 {
            self.last_web_bounds = Some(current);
        }
        current
    }

    /// Current web viewport when laid out, otherwise the last known non-empty viewport (or a
    /// standard desktop default) so hidden/minimized tabs are never created at 1x1 px.
    fn effective_web_view_bounds(&mut self) -> Bounds {
        self.measure_web_view();
        self.last_web_bounds.unwrap_or(Bounds {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 800,
        })
    }

    fn devtools_bounds(&self) -> Bounds {
        self.rect_from(
            self.ui.get_devtools_x(),
            self.ui.get_devtools_y(),
            self.ui.get_devtools_width(),
            self.ui.get_devtools_height(),
        )
    }

    fn discard(&mut self, id: TabId) {
        let Some(idx) = self.index_of(id) else { return };
        let tab = &self.tabs[idx];
        if idx == self.active || tab.creating || tab.view.is_none() {
            return;
        }
        // Enough to tell which rule fired (idle time, the tab cap or the budget), and whether the
        // page's sound should have kept it.
        let now = self.now_ms();
        let idle_s = now.saturating_sub(tab.last_active_ms) / 1000;
        let resident = self
            .all_tabs()
            .filter(|t| t.residency() != Residency::Discarded)
            .count();
        self.ensure_usage();
        let tab = &mut self.current.tabs[idx];
        log!(
            "tab {id}: discarded ({}, {} MB, idle {idle_s}s, {}; {resident} tabs hold pages, browser {} MB, {} MB free)",
            tab.site(),
            tab.bytes >> 20,
            tab.sound(now),
            self.usage.bytes >> 20,
            self.system_memory_free >> 20
        );
        tab.drop_view();
        self.memory_sampler.invalidate();
    }

    fn suspend(&mut self, id: TabId) {
        let Some(idx) = self.index_of(id) else { return };
        let now = self.now_ms();
        let hidden = self.minimized || self.occluded;
        let tab = &mut self.current.tabs[idx];
        if (idx == self.current.active && !hidden) || tab.suspended || tab.suspending {
            return;
        }
        if let Some(view) = &tab.view {
            log!(
                "tab {id}: requesting freeze ({}, {})",
                tab.site(),
                tab.sound(now)
            );
            view.set_visibility(PageVisibility::Background);
            view.try_suspend(id);
            tab.suspending = true;
        }
    }

    /// How the page at `url` is asked to look.
    fn look(&self, url: &str) -> webview::Look {
        webview::Look {
            dark: self.cfg.dark_mode,
            reduced_motion: !self.cfg.reduced_motion_sites.is_empty()
                && crate::notifications::origin_of(url)
                    .is_some_and(|site| self.cfg.reduced_motion_sites.contains(&site)),
        }
    }

    fn apply_looks(&self) {
        for tab in self.all_tabs() {
            if let Some(view) = &tab.view {
                view.set_look(self.look(&tab.url));
            }
        }
    }

    /// Puts the tab's page at the zoom its site was last left at.
    fn apply_zoom(&self, idx: usize) {
        let Some(view) = self.tabs.get(idx).and_then(|t| t.view.as_ref()) else {
            return;
        };
        let target =
            url_input::host_of(&self.tabs[idx].url).map_or(1.0, |host| self.zoom.get(&host));
        if (view.zoom() - target).abs() > 0.001 {
            view.set_zoom(target);
        }
    }

    /// Capture engine zoom even if the page scale event has not arrived before leaving.
    fn remember_zoom(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        let (Some(view), Some(host)) = (&tab.view, url_input::host_of(&tab.url)) else {
            return;
        };
        let factor = view.zoom();
        if (factor - self.zoom.get(&host)).abs() > 0.001 {
            self.set_site_zoom(idx, factor);
        }
    }

    /// Makes `factor` the zoom of the tab's site: remembered, and the site's other tabs follow,
    /// like Chrome.
    fn set_site_zoom(&mut self, idx: usize, factor: f64) {
        let tab = &self.tabs[idx];
        if let Some(view) = &tab.view {
            view.set_zoom(factor);
        }
        // A private tab follows the sites' zoom but leaves no record of its visits.
        let Some(host) = url_input::host_of(&tab.url).filter(|_| !tab.private) else {
            return;
        };
        self.zoom.set(&host, factor);
        let home = self.win;
        for win in self.window_ids() {
            self.enter(win);
            for i in 0..self.tabs.len() {
                if (win != home || i != idx)
                    && url_input::host_of(&self.tabs[i].url).as_deref() == Some(host.as_str())
                {
                    self.apply_zoom(i);
                    if i == self.active {
                        self.refresh_zoom();
                    }
                }
            }
        }
        self.enter(home);
    }

    fn ensure_usage(&mut self) {
        if self.usage.at == 0 {
            self.sample_usage();
        }
    }

    fn any_window_visible(&self) -> bool {
        self.windows().any(|slot| !slot.minimized && !slot.occluded)
    }

    pub(super) fn update_power_throttling(&self) {
        let any_agent_busy = self.all_tabs().any(|t| t.work.busy());
        win::set_power_throttling(!self.any_window_visible() && !any_agent_busy);
    }

    fn sample_usage(&mut self) {
        let usage = self.memory_sampler.sample();
        self.cpu_percent = memory::cpu_percent(&self.usage, &usage, memory::cpu_count());
        self.usage = usage;
        let sys = platform::system_memory();
        self.system_memory_free = sys.free_bytes;
        self.system_memory_total = sys.total_bytes;
    }

    fn periodic_memory(
        &mut self,
        snapshots: &mut [TabSnapshot],
        now: u64,
        policy: &Policy,
    ) -> Option<MemoryState> {
        let budget = tabs::needs_budget(snapshots, now, policy, TICK_MS);
        let reporting = now < self.sample_tasks_until_ms;
        let status_visible = self.cfg.show_status_bar && self.any_window_visible();
        if budget || reporting || status_visible || logging::enabled(Level::Trace) {
            self.sample_usage();
            trace!(
                "memory: browser {} MB in {} processes, CPU {:.2} ms/s, free {} MB; tabs {}",
                self.usage.bytes >> 20,
                self.usage.processes,
                self.cpu_percent.unwrap_or_default() * f64::from(memory::cpu_count()) * 10.0,
                self.system_memory_free >> 20,
                self.all_tabs()
                    .map(|t| format!("{}:{:?}:{}MB", t.id, t.residency(), t.bytes >> 20))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        } else {
            // Invalidate the previous interval and release cached process handles.
            // A one-off report or discard can still get a fresh measurement on demand.
            self.usage = memory::Usage::default();
            self.memory_sampler.clear();
        }

        let env = self.env.as_mut()?;
        let usage = MemoryState {
            browser_bytes: self.usage.bytes,
        };
        let rank = budget && tabs::needs_task_sizes(snapshots, now, usage, policy);
        // A single page only needs the process-tree totals for list_tabs.
        let track = rank || (reporting && snapshots.len() > 1);
        if env.track_tasks(track) && rank {
            // Give the cold sampler one tick before picking the largest page.
            // The tab cap and timers still run now.
            return None;
        }
        if track {
            let pages = self
                .current
                .tabs
                .iter_mut()
                .chain(self.parked.iter_mut().flat_map(|slot| &mut slot.tabs))
                .filter(|t| t.is_resident());
            for (tab, snapshot) in pages.zip(snapshots) {
                debug_assert_eq!(tab.id, snapshot.id);
                if let Some(view) = &tab.view {
                    tab.bytes = view.task_memory(env).unwrap_or(tab.bytes);
                    snapshot.bytes = tab.bytes;
                }
            }
        }
        budget.then_some(usage)
    }

    fn apply_policy(&mut self, periodic: bool) {
        let now = self.now_ms();
        let policy = Policy::from_config(&self.cfg);
        // One budget for every window; each window's tab on screen counts as active.
        let windows = self
            .windows()
            .map(|s| (&s.tabs, s.active, s.hidden_since_ms));
        let app = &*self;
        let mut snapshots: Vec<TabSnapshot> = windows
            .flat_map(|(list, active, hidden_since)| {
                list.iter()
                    .enumerate()
                    .filter(|(_, t)| t.is_resident())
                    .map(move |(i, t)| TabSnapshot {
                        id: t.id,
                        residency: t.residency(),
                        active: i == active,
                        pinned: t.pinned,
                        agent: t.agent_state(),
                        notifies: app.keeps_notifying(t),
                        unsaved: t.unsaved,
                        // Muting is how the user says the sound may go.
                        audible: t.audible && !t.muted,
                        sound_stopped_ms: t.sound_stopped_ms.filter(|_| !t.muted),
                        last_active_ms: t.last_active_ms,
                        window_hidden_since_ms: (i == active).then_some(hidden_since).flatten(),
                        bytes: t.bytes,
                    })
            })
            .collect();
        let memory = if periodic {
            self.periodic_memory(&mut snapshots, now, &policy)
        } else {
            None
        };
        if snapshots
            .iter()
            .all(|t| t.active && t.window_hidden_since_ms.is_none())
        {
            return;
        }
        let actions = tabs::plan(&snapshots, now, memory, &policy);
        if actions.is_empty() {
            return;
        }
        let home = self.win;
        let mut affected = Vec::new();
        for action in actions {
            let (Action::Suspend(id) | Action::Discard(id)) = action;
            let Some(win) = self.window_of_tab(id) else {
                continue;
            };
            self.enter(win);
            match action {
                Action::Suspend(id) => self.suspend(id),
                Action::Discard(id) => self.discard(id),
            }
            if !affected.contains(&win) {
                affected.push(win);
            }
        }
        for win in affected {
            self.enter(win);
            self.refresh_tabs();
            if !periodic {
                // A periodic tick refreshes status in every window after applying policy.
                self.refresh_status();
            }
        }
        self.enter(home);
    }

    // CEF events

    fn handle_engine(&mut self, id: TabId, event: EngineEvent) {
        let Some(idx) = self.index_of(id) else {
            match event {
                // The docked DevTools view is not a tab (id 0), but its keys still drive the
                // browser — F12 there must close it.
                EngineEvent::Shortcut(s) => self.run_shortcut(s),
                EngineEvent::ProcessFailed(detail) => {
                    log!("view {id} (not a tab): CEF {detail}")
                }
                // A closed Canvas still saves its last change.
                EngineEvent::CanvasStore(message) => self.keep_canvas(id, message),
                EngineEvent::CanvasSaved(n, error, kept) => self.canvas_saved(id, n, error, kept),
                EngineEvent::CanvasFlushed(problem) => self.canvas_flushed(id, &problem),
                _ => {}
            }
            return;
        };
        let is_active = idx == self.active;
        match event {
            EngineEvent::StatusMessage(message) => {
                if is_active {
                    self.hover_url(message);
                }
            }
            EngineEvent::ScaleChanged => {
                if is_active {
                    self.scale_changed();
                }
            }
            EngineEvent::AuthChanged => {
                if is_active {
                    self.refresh_auth();
                    self.layout_views();
                }
            }
            EngineEvent::TitleChanged(title) => {
                trace!("tab {id}: title changed");
                let tab = &mut self.current.tabs[idx];
                tab.title = title;
                if !tab.private {
                    self.history.update_title(&tab.url, &tab.title);
                }
                self.session_dirty = true;
                self.refresh_tabs();
                if is_active {
                    self.refresh_title();
                }
            }
            EngineEvent::SourceChanged(url) => {
                if is_active {
                    self.dismiss_on_source_change();
                }
                if let Some(state) = self.tabs[idx].cert_error.as_mut() {
                    state.under = Some(url);
                    return;
                }
                if let Some(site) = self.tabs[idx].blocked.as_mut() {
                    site.under = Some(url);
                    return;
                }
                // Within a site, the zoom the page has now is the user's (Ctrl+wheel): keep it
                // rather than putting the site's old one back below.
                if url_input::host_of(&self.tabs[idx].url) == url_input::host_of(&url) {
                    self.remember_zoom(idx);
                }
                let tab = &mut self.tabs[idx];
                if tab.url != url {
                    tab.canvas_source_changed(&url);
                    if tab.agent && !tab.work.important {
                        tab.work.note_url_change(&url);
                    }
                    tab.url = url;
                    debug!("tab {id}: now on {}", tab.site());
                    tab.favicon = Image::default();
                    self.session_dirty = true;
                    // Show a cached icon immediately; a fresh one may arrive via FaviconChanged.
                    self.set_tab_favicon_from_cache(idx);
                }
                // The page's zoom carries across navigations, so each site gets its own here. On
                // every change, not only when the URL differs: the omnibox and MCP set the tab's
                // URL before the page loads.
                self.apply_zoom(idx);
                if let Some(view) = &self.tabs[idx].view {
                    view.set_look(self.look(&self.tabs[idx].url));
                }
                let tab = &mut self.current.tabs[idx];
                let had_prompt = tab.autofill.shown().is_some();
                tab.autofill.moved_to(&tab.url);
                let lost_prompt = had_prompt && tab.autofill.shown().is_none();
                if tab.recorded_url != tab.url && !tab.private {
                    tab.recorded_url = tab.url.clone();
                    self.history
                        .record(&tab.url, &tab.title, storage::now_secs());
                }
                self.refresh_tabs();
                if is_active {
                    self.sync_address();
                    self.refresh_toolbar();
                    if lost_prompt {
                        self.layout_views();
                    }
                }
            }
            EngineEvent::CanvasStore(message) => self.keep_canvas(id, message),
            EngineEvent::PermissionChanged => self.resolve_permissions(idx),
            EngineEvent::Notify(payload) => self.on_notify_call(idx, &payload),
            EngineEvent::AutofillEvent { frame_id, payload } => {
                self.on_autofill_event(idx, frame_id, &payload)
            }
            EngineEvent::AutofillFillDone { req_id, payload } => {
                self.on_autofill_fill_done(req_id, &payload)
            }
            EngineEvent::AutofillFrameRect { seq, payload } => {
                self.on_autofill_frame_rect(idx, seq, &payload)
            }
            EngineEvent::CanvasSaved(n, error, kept) => self.canvas_saved(id, n, error, kept),
            EngineEvent::CanvasFlushed(problem) => self.canvas_flushed(id, &problem),
            EngineEvent::AgentInput => self.tabs[idx].work.input_confirmed(),
            EngineEvent::HumanInput => {
                if is_active && self.focused == self.win {
                    if self.ui.get_zoom_open() {
                        self.dismiss_transient();
                    }
                    self.user_touch(idx);
                }
            }
            EngineEvent::HttpStatus(code) => {
                self.tabs[idx].http_status = Some(code);
            }
            EngineEvent::SocketNotConnected { ticket, error } => {
                let Some(view) = self.tabs[idx].view.as_ref() else {
                    return;
                };
                match view.retry_navigation(ticket) {
                    RetryOutcome::Started => {
                        log!(
                            "tab {id}: retrying once after {error} ({})",
                            self.tabs[idx].site()
                        );
                        self.tabs[idx].loading = true;
                        self.tabs[idx].http_status = None;
                        self.tabs[idx].work.load_error = None;
                    }
                    RetryOutcome::Superseded => {}
                    RetryOutcome::NoFrame => {
                        self.handle_engine(id, EngineEvent::NavigationCompleted(Some(error)));
                    }
                }
            }
            EngineEvent::UserNavigation => {
                self.tabs[idx].autofill.note_user_navigation();
            }
            EngineEvent::NavigationStarting { reload } => {
                if is_active {
                    self.dismiss_huds();
                }
                self.tabs[idx].work.load_error = None;
                self.tabs[idx].http_status = None;
                // The page underneath moved on by itself: it is what the tab shows now.
                if let Some(state) = self.tabs[idx].cert_error.take() {
                    let tab = &mut self.tabs[idx];
                    tab.title = state.title().to_string();
                    if let Some(url) = state.under {
                        tab.url = url;
                    }
                    if is_active {
                        self.sync_address();
                        self.refresh_toolbar();
                        self.layout_views();
                    }
                }
                if let Some(site) = self.tabs[idx].blocked.take() {
                    let tab = &mut self.tabs[idx];
                    tab.title = site.title;
                    if let Some(url) = site.under {
                        tab.url = url;
                    }
                    if is_active {
                        self.sync_address();
                        self.refresh_toolbar();
                        self.layout_views();
                    }
                }
                // A new page ends the find, as Chrome closes its bar; a reload only loses the
                // matches.
                let tab = &mut self.tabs[idx];
                tab.find_count = -1;
                if !reload {
                    tab.find = None;
                }
                if let Some(view) = &self.tabs[idx].view {
                    view.apply_page_hooks(self.user_css_script.as_deref());
                }
                self.hold_media_end(idx);
                debug!("tab {id}: navigation starting");
                self.tabs[idx].loading = true;
                // The new document starts without the old one's typing, or its question.
                self.tabs[idx].unsaved = false;
                self.tabs[idx].notify_ask = None;
                let cleared_protocol = self.tabs[idx].protocol_prompt.take().is_some();
                self.tabs[idx].autofill.login_page = None;
                self.tabs[idx].unresponsive = false;
                self.tabs[idx].audible = false;
                self.tabs[idx].sound_stopped_ms = None;
                self.refresh_tabs();
                if is_active {
                    self.close_autofill_popup();
                    self.refresh_toolbar();
                    if cleared_protocol {
                        self.layout_views();
                    }
                }
            }
            EngineEvent::NavigationCompleted(error) => {
                match error {
                    Some(error) => {
                        log!(
                            "tab {id}: page failed to load ({}): {error}",
                            self.tabs[idx].site()
                        );
                        self.tabs[idx].work.load_error = Some(error);
                    }
                    None => {
                        if let Some(view) = &self.tabs[idx].view {
                            if let Some(board) = self.tabs[idx]
                                .work
                                .board
                                .as_ref()
                                .filter(|_| self.tabs[idx].work.canvas)
                            {
                                view.agent_cdp(
                                    "Runtime.addBinding",
                                    serde_json::json!({"name":"__tachyonCanvasStore"}),
                                    |result| {
                                        if let Err(e) = result {
                                            log!("Canvas storage unavailable: {e}");
                                        }
                                    },
                                );
                                view.execute_script(
                                    &mcp::agent::canvas::shell(&self.theme, &board.token),
                                    |result| {
                                        if let Err(e) = result {
                                            log!("Canvas initialization failed: {e}");
                                        }
                                    },
                                );
                            }
                            view.apply_page_hooks(self.user_css_script.as_deref());
                        }
                        self.hold_media_end(idx);
                        debug!("tab {id}: page loaded ({})", self.tabs[idx].site());
                        self.plugin_page_loaded(idx);
                    }
                }
                self.tabs[idx].loading = false;
                if self.tabs[idx].agent {
                    // A wait=false open or a popup can finish long after its command.
                    self.tabs[idx].last_active_ms = self.now_ms();
                }
                self.refresh_tabs();
                if is_active {
                    self.refresh_toolbar();
                    self.reopen_devtools();
                }
            }
            EngineEvent::HistoryChanged {
                can_back,
                can_forward,
            } => {
                trace!("tab {id}: history back={can_back} forward={can_forward}");
                self.tabs[idx].can_back = can_back;
                self.tabs[idx].can_forward = can_forward;
                if is_active {
                    self.close_autofill_popup();
                    self.refresh_toolbar();
                }
            }
            EngineEvent::NewWindow(req) => {
                debug!(
                    "tab {id}: the page opens a window{}",
                    if req.background {
                        " (background tab)"
                    } else {
                        ""
                    }
                );
                self.on_new_window(idx, req)
            }
            EngineEvent::CloseRequested => {
                log!("tab {id}: the page closed itself (window.close)");
                self.close_tab(idx);
            }
            EngineEvent::ProcessFailed(detail) => {
                let tab = &self.tabs[idx];
                if tab.exited_unresponsive {
                    log!(
                        "tab {id} ({}): renderer exited after user closed unresponsive page ({detail})",
                        tab.site()
                    );
                    return;
                }
                log!("tab {id} ({}): CEF {detail}", tab.site());
            }
            EngineEvent::RendererGone => {
                let outcome = self.tabs[idx].on_renderer_gone(is_active);
                self.memory_sampler.invalidate();
                match outcome {
                    RendererGoneOutcome::UserExited => {
                        log!("tab {id}: unresponsive page exited by user; stopped");
                        if is_active {
                            let msg = if self.tabs[idx].private {
                                "Unresponsive page exited. Reload to open it again.".to_string()
                            } else {
                                format!(
                                    "Exited unresponsive page ({}). Reload to open it again.",
                                    self.tabs[idx].site()
                                )
                            };
                            self.set_status(&msg);
                        }
                    }
                    RendererGoneOutcome::ReloadCrashed => {
                        log!("tab {id}: page renderer gone; reloading");
                        self.say_crashed(idx, false);
                        self.ensure_view(idx);
                    }
                    RendererGoneOutcome::MarkBackgroundCrashed => {
                        log!("tab {id}: page renderer gone; discarded");
                    }
                }
                self.refresh_all();
            }
            EngineEvent::PageUnresponsive(unresponsive) => {
                if unresponsive && self.tabs[idx].exited_unresponsive {
                    debug!("tab {id}: ignoring unresponsive event after user exit");
                    return;
                }
                if unresponsive && self.tabs[idx].agent {
                    debug!("tab {id}: suppressing unresponsive prompt for agent tab");
                    if let Some(view) = &self.tabs[idx].view {
                        let _ = view.answer_unresponsive(false);
                    }
                    return;
                }
                if self.tabs[idx].unresponsive == unresponsive {
                    return;
                }
                self.tabs[idx].unresponsive = unresponsive;
                if unresponsive {
                    debug!("tab {id}: page unresponsive ({})", self.tabs[idx].site());
                } else {
                    debug!(
                        "tab {id}: page responsive again ({})",
                        self.tabs[idx].site()
                    );
                }
                if is_active {
                    self.refresh_unresponsive_prompt();
                    self.layout_views();
                }
            }
            EngineEvent::Shortcut(s) => {
                debug!("tab {id}: shortcut {s:?}");
                self.run_shortcut(s)
            }
            EngineEvent::Resumed(resume) => self.tabs[idx].last_resume = Some(resume),
            EngineEvent::SuspendFinished(ok) => {
                let hidden = self.minimized || self.occluded;
                let tab = &mut self.tabs[idx];
                if !tab.suspending || (is_active && !hidden) {
                    return;
                }
                tab.suspending = false;
                tab.suspended = ok;
                debug!("tab {id}: frozen={ok}");
                // A short gap between agent calls is no reason to force a full GC.
                if ok && !tab.agent {
                    if let Some(view) = &tab.view {
                        view.trim_memory();
                    }
                }
                self.refresh_tabs();
            }
            EngineEvent::UnsavedInput(unsaved) => {
                // Explains in the log why a tab stays loaded past its discard time.
                if self.tabs[idx].unsaved != unsaved {
                    log!(
                        "tab {id}: {}",
                        if unsaved {
                            "holds unsent input"
                        } else {
                            "unsent input gone"
                        }
                    );
                }
                self.tabs[idx].unsaved = unsaved;
            }
            EngineEvent::FindResult { count, active } => {
                let tab = &mut self.tabs[idx];
                if tab.find.is_some() {
                    tab.find_count = count;
                    // Counting still under way reports no selected match yet: keep the last one.
                    if active > 0 || count == 0 {
                        tab.find_active = active.max(0);
                    }
                    if is_active {
                        self.refresh_toolbar();
                    }
                }
            }
            EngineEvent::Audible(playing) => {
                trace!("tab {id}: audible={playing}");
                let now = self.now_ms();
                let tab = &mut self.tabs[idx];
                if tab.audible && !playing {
                    tab.sound_stopped_ms = Some(now);
                }
                tab.audible = playing;
                self.refresh_tabs();
            }
            EngineEvent::Blocked { url, host, rule } => {
                if self.tabs[idx].cert_error.take().is_some() {
                    if let Some(view) = &self.tabs[idx].view {
                        view.cancel_cert_error();
                    }
                }
                self.on_blocked(idx, url, host, rule);
            }
            EngineEvent::ExternalProtocol { url, origin } => {
                self.on_external_protocol(idx, url, origin)
            }
            EngineEvent::CertError(info) => self.on_cert_error(idx, info),
            EngineEvent::FullScreen(on) => {
                debug!("tab {id}: page full screen {on}");
                // A background tab's video must not take over the window.
                if idx == self.active {
                    self.page_fullscreen = on;
                    self.apply_fullscreen();
                }
            }
            EngineEvent::Favicon(bytes) => {
                trace!("tab {id}: favicon, {} bytes", bytes.len());
                // The new page has no icon: drop the previous page's from the tab, cache nothing.
                if bytes.is_empty() {
                    self.tabs[idx].favicon = Image::default();
                    self.refresh_tabs();
                    return;
                }
                // The disk cache would record a private visit, so a private tab's icon lives
                // only on that tab.
                if self.tabs[idx].private {
                    if let Some(image) = favicon::decode_png(&bytes) {
                        self.tabs[idx].favicon = image;
                        self.refresh_tabs();
                    }
                    return;
                }
                let url = &self.tabs[idx].url;
                let image = self.favicons.borrow_mut().store(url, &bytes);
                if let Some(image) = image {
                    // Apply to every tab on the same host, in every window.
                    let host = url_input::host_of(url);
                    for tab in self.all_tabs_mut() {
                        if url_input::host_of(&tab.url) == host {
                            tab.favicon = image.clone();
                        }
                    }
                    self.for_each_window(|app| app.refresh_tabs());
                    // Notify only matching rows. The list models fetch their new
                    // icon from the cache the next time Slint reads the row.
                    for model in [&self.models.bookmarks, &self.models.history] {
                        for (i, row) in model.iter().enumerate() {
                            if url_input::host_of(&row.url) == host {
                                model.set_row_data(i, row);
                            }
                        }
                    }
                    for (i, mut row) in self.models.bar.iter().enumerate() {
                        if !row.folder && url_input::host_of(&row.url) == host {
                            row.favicon = image.clone();
                            self.models.bar.set_row_data(i, row);
                        }
                    }
                    if self.page() == Page::NewTab {
                        self.refresh_top_sites();
                    }
                }
            }
        }
    }

    fn on_new_window(&mut self, opener_idx: usize, req: NewWindowRequest) {
        let opener = &self.tabs[opener_idx];
        let (id, agent) = (opener.id, opener.agent);
        let url = if req.uri.is_empty() {
            "about:blank".into()
        } else {
            req.uri
        };
        // Shift+click opens a window of its own, private if the opener is. An agent's popups
        // stay among its tabs.
        if req.new_window && !agent {
            let private = self.tabs[opener_idx].private;
            self.open_window(url, private);
            return;
        }
        // Where Chrome puts a tab opened by a link: right after its tab, or after the tabs that
        // tab opened before. insert_tab keeps it in the opener's private or agent session.
        let foreground = !req.background && !agent;
        let at = self.link_index(opener_idx, foreground);
        if foreground {
            self.forget_openers();
        }
        let idx = self.insert_tab(at, url, String::new(), Some(id));
        if !foreground {
            if agent {
                self.ensure_view(idx);
            }
            self.refresh_all();
        } else {
            self.activate(idx);
        }
    }

    // Address bar and pages

    fn on_address_edited(&mut self, text: String) {
        self.address_edited = true;
        if text.trim().is_empty() {
            self.set_suggestions_open(false);
            return;
        }
        // Private tabs stay out, as in Chrome, where they live in a window of their own. Tabs in
        // the other windows are offered too.
        let current = self.tabs.get(self.active).map(|t| t.id);
        let open: Vec<(TabId, &str, &str)> = self
            .all_tabs()
            .filter(|t| Some(t.id) != current && !t.private && !t.url.is_empty())
            .map(|t| (t.id, t.title.as_str(), t.url.as_str()))
            .collect();
        let items = Self::address_suggestions(
            &self.ui,
            &text,
            &open,
            &self.bookmarks,
            &self.history,
            &self.cfg.search_url,
        );
        self.suggestions_model.set_vec(items);
        self.ui.set_selected_suggestion(-1);
        self.set_suggestions_open(true);
    }

    fn address_suggestions(
        ui: &AppWindow,
        text: &str,
        open: &[(TabId, &str, &str)],
        bookmarks: &Bookmarks,
        history: &History,
        search_url: &str,
    ) -> Vec<SuggestionData> {
        if ui.get_completion_request() == text {
            if let Some(suffix) = storage::inline_suffix(text, open, bookmarks, history) {
                ui.invoke_complete_address(suffix.into());
            }
        }
        // Keep the dropdown (especially its search action) based on just what was typed.
        storage::suggestions(text, open, bookmarks, history, search_url, 8)
            .into_iter()
            .map(|s| SuggestionData {
                title: s.title.into(),
                url: s.url.into(),
                kind: match s.kind {
                    SuggestionKind::Search => "search",
                    SuggestionKind::Url => "url",
                    SuggestionKind::Bookmark => "bookmark",
                    SuggestionKind::History => "history",
                    SuggestionKind::Tab(_) => "tab",
                }
                .into(),
                tab_id: if let SuggestionKind::Tab(id) = s.kind {
                    id as i32
                } else {
                    -1
                },
            })
            .collect()
    }

    fn set_suggestions_open(&mut self, open: bool) {
        if self.suggestions_open != open {
            self.suggestions_open = open;
            self.ui.set_suggestions_open(open);
            self.layout_views();
        }
    }

    fn reset_address(&mut self) {
        self.address_edited = false;
        self.set_suggestions_open(false);
        self.sync_address();
    }

    fn sync_address(&mut self) {
        if self.address_focused && self.address_edited {
            return; // don't overwrite what the user is typing
        }
        self.address_edited = false;
        let active = self.tabs.get(self.active);
        let url = active.map(|t| t.url.as_str()).unwrap_or_default();
        let kind = if active.is_some_and(|t| t.cert_error.is_some() || self.bypassed_certificate(t))
        {
            "cert-error"
        } else if url.starts_with("https://") {
            "secure"
        } else if url.starts_with("http://") {
            "insecure"
        } else {
            ""
        };
        self.ui.set_site_kind(kind.into());
        self.ui.set_display_address(url_input::display(url).into());
        let url = SharedString::from(url);
        self.ui.set_page_url(url.clone());
        self.ui.set_address(url);
    }

    /// Switches to the internal page's tab, opening one if there is none. A blank new tab is left
    /// as it is: the user opened it for something else.
    fn show_page(&mut self, page: Page) {
        let Some(url) = internal_url(page) else {
            return;
        };
        let existing = self.tabs.iter().position(|t| {
            t.url == url || (page == Page::Settings && settings_section(&t.url).is_some())
        });
        let idx = match existing {
            Some(idx) => idx,
            None => {
                let idx = self.push_tab(String::new(), String::new());
                self.load(idx, url.to_string());
                idx
            }
        };
        self.activate_for(idx, ResumeCause::UserInput);
    }

    fn settings_data(&self) -> SettingsData {
        SettingsData {
            max_live_tabs: whole(self.cfg.max_live_tabs as u64),
            suspend_after_secs: whole(self.cfg.suspend_after_secs),
            unload_idle_tabs: self.cfg.unload_idle_tabs,
            unload_after_mins: whole(self.cfg.unload_after_mins),
            memory_budget_mb: whole(self.cfg.memory_budget_mb),
            adblock: self.cfg.adblock,
            disable_gpu: self.cfg.disable_gpu,
            frame_rate_limit: whole(u64::from(self.cfg.frame_rate_limit)),
            restore_session: self.cfg.restore_session,
            ask_where_to_save: self.cfg.ask_where_to_save,
            show_bookmarks_bar: self.cfg.show_bookmarks_bar,
            show_status_bar: self.cfg.show_status_bar,
            minimal_new_tab: self.cfg.minimal_new_tab,
            home_animation: self.cfg.home_animation,
            search_url: self.cfg.search_url.as_str().into(),
            devtools_dock: dock_side(self.cfg.devtools_dock),
            auto_update: self.cfg.auto_update,
            mcp_enabled: self.cfg.mcp_enabled,
            mcp_host: self.cfg.mcp_host.as_str().into(),
            mcp_port: self.cfg.mcp_port as i32,
            cdp_port: self.cfg.cdp_port as i32,
            dark_mode: self.cfg.dark_mode,
            log_level: Level::from_name(&self.cfg.log_level) as i32,
            notify_in_background: self.cfg.notify_in_background,
        }
    }

    fn save_settings(&mut self, s: SettingsData) {
        let mut cfg = Config {
            max_live_tabs: s.max_live_tabs.max(1) as usize,
            suspend_after_secs: s.suspend_after_secs.max(0) as u64,
            unload_idle_tabs: s.unload_idle_tabs,
            unload_after_mins: s.unload_after_mins.max(0) as u64,
            memory_budget_mb: s.memory_budget_mb.max(0) as u64,
            adblock: s.adblock,
            disable_gpu: s.disable_gpu,
            frame_rate_limit: s.frame_rate_limit.max(0) as u32,
            restore_session: s.restore_session,
            ask_where_to_save: s.ask_where_to_save,
            show_bookmarks_bar: s.show_bookmarks_bar,
            show_status_bar: s.show_status_bar,
            minimal_new_tab: s.minimal_new_tab,
            home_animation: s.home_animation,
            search_url: s.search_url.to_string(),
            devtools_dock: devtools_dock(s.devtools_dock),
            auto_update: s.auto_update,
            mcp_enabled: s.mcp_enabled,
            mcp_host: s.mcp_host.to_string(),
            mcp_port: s.mcp_port.clamp(0, u16::MAX as i32) as u16,
            cdp_port: s.cdp_port.clamp(0, u16::MAX as i32) as u16,
            dark_mode: s.dark_mode,
            notify_in_background: s.notify_in_background,
            log_level: match s.log_level {
                1 => Level::Debug,
                2 => Level::Trace,
                _ => Level::Info,
            }
            .name()
            .into(),
            ..self.cfg.clone()
        };
        let problems = cfg.sanitize();
        let old = std::mem::replace(&mut self.cfg, cfg);
        webview::set_ask_where_to_save(self.cfg.ask_where_to_save);
        self.report_config(problems);
        let written = self.save_config();
        let settings = self.settings_data();
        let hint = url_input::search_hint(&self.cfg.search_url);
        self.each_ui(|ui| {
            ui.set_settings(settings.clone());
            ui.set_search_hint(hint.clone().into());
        });
        if old.show_bookmarks_bar != self.cfg.show_bookmarks_bar {
            self.refresh_bookmarks_bar();
        }
        if old.minimal_new_tab != self.cfg.minimal_new_tab {
            if self.cfg.minimal_new_tab {
                self.models.top_sites.set_vec(Vec::new());
            } else {
                self.refresh_top_sites();
            }
        }
        if !old.show_status_bar && self.cfg.show_status_bar {
            self.ensure_usage();
            self.for_each_window(|app| app.refresh_status());
        }
        if old.log_level != self.cfg.log_level {
            let was_debug = logging::enabled(Level::Debug);
            logging::set_level(Level::from_name(&self.cfg.log_level));
            log!("log level is now {}", self.cfg.log_level);
            let debug = logging::enabled(Level::Debug);
            if debug != was_debug {
                for view in self
                    .all_tabs()
                    .filter(|t| !t.private)
                    .filter_map(|t| t.view.as_ref())
                {
                    view.set_page_log(debug);
                }
            }
        }
        self.for_each_window(Self::layout_views);
        // The browser's own chrome is always black; the setting only asks websites for their
        // dark color scheme.
        if old.dark_mode != self.cfg.dark_mode {
            self.apply_looks();
        }
        let needs_restart = old.disable_gpu != self.cfg.disable_gpu
            || old.frame_rate_limit != self.cfg.frame_rate_limit
            || old.adblock != self.cfg.adblock
            || old.mcp_enabled != self.cfg.mcp_enabled
            || old.mcp_host != self.cfg.mcp_host
            || old.mcp_port != self.cfg.mcp_port
            || old.cdp_port != self.cfg.cdp_port;
        self.set_status(match (written, needs_restart) {
            (false, _) => "Could not write config.toml",
            (true, true) => {
                "Settings saved (restart Tachyon for GPU, frame rate, adblock, MCP, or CDP changes)"
            }
            (true, false) => "Settings saved",
        });
        self.apply_policy(false);
    }

    // Extensions

    fn on_extension_changed(&mut self, result: Result<(), String>) {
        self.set_extensions_message(match result {
            Ok(()) => "Restart Tachyon to apply extension changes.".into(),
            Err(e) => format!("Operation failed: {e}").into(),
        });
        self.request_extension_list();
    }

    fn request_extension_list(&mut self) {
        if self.page() != Page::Extensions {
            return;
        }
        let result = webview::list_extensions(&self.paths.extensions_dir());
        post(Event::ExtensionsListed(result));
    }

    fn on_extensions_listed(&mut self, result: Result<Vec<ExtensionInfo>, String>) {
        match result {
            Ok(list) => {
                if list.is_empty() && self.ui.get_extensions_message().is_empty() {
                    self.set_extensions_message("No extensions installed.".into());
                }
                self.models.extensions.set_vec(
                    list.into_iter()
                        .map(|e| ExtensionData {
                            id: e.id.into(),
                            name: e.name.into(),
                            enabled: e.enabled,
                        })
                        .collect::<Vec<_>>(),
                );
            }
            Err(e) => self.set_extensions_message(format!("Could not read extensions: {e}").into()),
        }
    }

    /// Downloads an extension from the Chrome or Edge store and installs what comes out of it.
    fn install_from_store(&mut self, input: &str) {
        if self.extension_installing {
            return;
        }
        let Some((id, stores)) = crx::parse_store_url(input) else {
            self.set_extensions_message(
                "Could not find an extension ID. Paste a Chrome Web Store or Edge Add-ons URL, or a 32-character extension ID."
                    .into(),
            );
            return;
        };
        self.extension_installing = true;
        self.set_extension_installing(true);
        self.set_extensions_message(format!("Downloading {id}...").into());

        let dir = self.paths.extensions_dir();
        std::thread::spawn(move || {
            let result = crx::install(&id, stores, &dir);
            let _ = slint::invoke_from_event_loop(move || post(Event::ExtensionDownloaded(result)));
        });
    }

    fn on_extension_downloaded(&mut self, result: Result<String, String>) {
        self.extension_installing = false;
        self.set_extension_installing(false);
        let folder = match result {
            Ok(folder) => folder,
            Err(e) => {
                log!("store install failed: {e}");
                self.set_extensions_message(format!("Download failed: {e}").into());
                return;
            }
        };
        self.change_extension(folder, ExtensionChange::Enable(true));
    }

    fn change_extension(&mut self, id: String, change: ExtensionChange) {
        let result = webview::update_extension(&self.paths.extensions_dir(), id, change);
        post(Event::ExtensionChanged(result));
    }

    // Updates

    /// Looks for a newer release in the background and stages it for the next start: at startup
    /// when auto_update is on, and whenever the settings page asks.
    fn check_for_update(&mut self) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.set_update_checking(true);
        self.set_update_status("Checking...".into());
        let root = self.paths.root.clone();
        std::thread::spawn(move || {
            let report = |step: UpdateStep| {
                let _ = slint::invoke_from_event_loop(move || post(Event::Update(step)));
            };
            let pending = update::pending_version(&root);
            let current = pending
                .as_deref()
                .filter(|v| update::is_newer(v, update::VERSION))
                .unwrap_or(update::VERSION);
            match update::check(current) {
                Ok(update::Checked {
                    update: Some(release),
                    ..
                }) => {
                    log!("update available: {}", release.version);
                    report(UpdateStep::Downloading {
                        version: release.version.clone(),
                        commit: release.commit.clone(),
                    });
                    match update::download(&release, &root) {
                        Ok(()) => {
                            log!("update {} downloaded", release.version);
                            report(UpdateStep::Ready {
                                version: release.version,
                                commit: release.commit,
                            });
                        }
                        Err(e) => {
                            log!("update download failed: {e}");
                            report(UpdateStep::Failed(format!("Download failed: {e}")));
                        }
                    }
                }
                Ok(update::Checked {
                    latest,
                    latest_commit,
                    update: None,
                }) => {
                    log!("no update available");
                    report(UpdateStep::UpToDate {
                        latest,
                        commit: latest_commit,
                    });
                }
                Err(e) => {
                    log!("update check failed: {e}");
                    report(UpdateStep::Failed(format!("Check failed: {e}")));
                }
            }
        });
    }

    /// Restart, in settings and the ⋮ menu: Tachyon reopens on the newest build of main. A build
    /// already downloaded is installed as it starts; otherwise it looks for one first, and
    /// restarts whatever the check finds, so a failed check still restarts the build that runs.
    fn restart_app(&mut self) {
        if !self.update_checking && update::pending_version(&self.paths.root).is_some() {
            self.restart_now("restarting to install the downloaded update");
            return;
        }
        log!("restart asked for: looking for a newer build first");
        self.restart_when_checked = true;
        self.set_restarting(true);
        // A check already running restarts when it ends.
        self.check_for_update();
    }

    fn restart_now(&mut self, reason: &str) {
        self.restart = true;
        self.quit(reason);
    }

    fn on_update(&mut self, step: UpdateStep) {
        self.update_seen = Some(Instant::now());
        let status = match step {
            UpdateStep::Downloading { version, commit } => {
                self.set_update_status(format!("Downloading {version}...").into());
                self.latest_release = Some(version);
                self.latest_release_commit = commit;
                return;
            }
            UpdateStep::Ready { version, commit } => {
                self.offer_update_restart(&version);
                self.set_update_downloaded(version.clone().into());
                self.downloaded_commit = commit;
                format!("Downloaded {version}, restart to install")
            }
            UpdateStep::UpToDate { latest, commit } => {
                if latest.is_some() {
                    self.latest_release = latest;
                    self.latest_release_commit = commit;
                }
                let version = update::pending_version(&self.paths.root).unwrap_or_default();
                let status = restart::refreshed_download_status(
                    self.ui.get_update_downloaded().as_str(),
                    &version,
                    &mut self.downloaded_commit,
                );
                self.set_update_downloaded(version.into());
                status
            }
            UpdateStep::Failed(e) => e,
        };
        self.set_update_status(status.into());
        self.update_checking = false;
        self.set_update_checking(false);
        if self.restart_when_checked {
            let installing = !self.ui.get_update_downloaded().is_empty();
            self.restart_now(if installing {
                "restarting into the build just downloaded"
            } else {
                "restarting; no newer build to install"
            });
        }
    }

    // Periodic work

    fn tick(&mut self) {
        // Ticks come every 2 s; a long gap means the UI thread was stuck (or a menu was open, or
        // the PC slept). A stuck window is what Windows grays out or drops from its lists.
        let now = self.now_ms();
        if self.last_tick_ms > 0 && now - self.last_tick_ms > 10_000 {
            log!(
                "no tick for {} s (UI thread busy, a menu open, or the PC asleep)",
                (now - self.last_tick_ms) / 1000
            );
        }
        self.last_tick_ms = now;
        self.vortex.trim_idle();
        self.for_each_window(Self::tick_window);
        self.update_power_throttling();

        self.apply_policy(true);
        // Every message is a one-off notice ("bookmark added", "private tab: …"); left up, it
        // goes on describing a tab or an action that is long gone.
        if !self.status_message.is_empty()
            && self.now_ms().saturating_sub(self.status_message_ms) > 8_000
        {
            self.status_message.clear();
        }
        self.for_each_window(|app| {
            app.refresh_status();
            // The choice is made in Windows' Settings, so the page catches up when the user comes
            // back.
            if app.page() == Page::Settings {
                app.ui.set_default_browser(platform::is_default_browser());
            }
        });

        let now = self.now_ms();
        if now.saturating_sub(self.last_save_ms) > 30_000 {
            self.save_bookmarks();
            self.save_history();
            self.save_zoom();
            if self.session_dirty {
                self.save_session();
            }
            self.last_save_ms = now;
        }
    }

    /// The window in hand's part of `tick`: what Windows did to it since.
    fn tick_window(&mut self) {
        if let Some(hwnd) = self.hwnd {
            let state = win::window_state(hwnd);
            if self.logged_window_state != Some(state) {
                log!("window {}: {state}", self.win);
                self.logged_window_state = Some(state);
                // Reuse the existing window change check. A move between
                // equal-DPI displays doesn't fire a resize in the renderer.
                if self.canvas_archive.is_some() && !self.ui.window().is_minimized() {
                    for tab in self.tabs.iter().filter(|tab| tab.work.canvas) {
                        if let Some(view) = &tab.view {
                            view.execute_script("window.__tachyonMoved?.()", |_| {});
                        }
                    }
                }
            }
        }

        let minimized = self.ui.window().is_minimized();
        let (_foreground, occluded) = self.window_visibility(minimized);
        // Let the opening finish on a second monitor, then stop drawing
        // the continuous orbit until Windows activates this window again.
        #[cfg(windows)]
        if self.page() == Page::NewTab {
            self.ui.set_home_paused(
                minimized || occluded || (!_foreground && self.home_animation_settled()),
            );
        }
        self.set_minimized(minimized);
        self.set_occluded(occluded);

        let maximized = self.ui.window().is_maximized();
        if maximized != self.ui.get_window_maximized() {
            self.ui.set_window_maximized(maximized);
        }
    }

    #[cfg(windows)]
    fn home_animation_settled(&self) -> bool {
        self.tabs
            .get(self.active)
            .is_some_and(|t| self.now_ms().saturating_sub(t.last_active_ms) >= 2_000)
    }

    fn window_visibility(&self, minimized: bool) -> (bool, bool) {
        let foreground = self
            .hwnd
            .is_some_and(|hwnd| hwnd == win::foreground_window());
        let occluded = !minimized && !foreground && self.hwnd.is_some_and(win::is_window_occluded);
        (foreground, occluded)
    }

    fn refresh_occlusion(&mut self) {
        let (_, occluded) = self.window_visibility(self.minimized);
        self.set_occluded(occluded);
    }

    fn sync_window_hidden(&mut self) {
        let hidden = self.minimized || self.occluded;
        self.ui.set_window_hidden(hidden);
        if hidden {
            self.dismiss_huds();
            if self.hidden_since_ms.is_none() {
                self.hidden_since_ms = Some(self.now_ms());
            }
        } else {
            self.hidden_since_ms = None;
            if let Some(tab) = self.current.tabs.get_mut(self.current.active) {
                if tab.suspended || tab.suspending {
                    tab.resume(ResumeCause::Activation);
                    self.refresh_tabs();
                }
            }
        }
    }

    fn set_occluded(&mut self, occluded: bool) {
        if occluded != self.occluded {
            self.occluded = occluded;
            self.sync_window_hidden();
            #[cfg(windows)]
            if self.page() == Page::NewTab && occluded {
                self.ui.set_home_paused(true);
            }
            self.layout_views();
            if !occluded && !self.minimized {
                if self.cfg.show_status_bar {
                    self.ensure_usage();
                }
                self.refresh_status();
            }
        }
    }

    fn set_minimized(&mut self, minimized: bool) {
        if minimized != self.minimized {
            self.minimized = minimized;
            if minimized {
                self.occluded = false;
            }
            self.sync_window_hidden();
            if self.ui.get_page() == Page::Desk {
                if minimized {
                    desk::hide(&self.ui);
                } else {
                    self.ui.invoke_desk_action("view".into(), 0., 0., "".into());
                }
            }
            #[cfg(unix)]
            self.ui.set_home_paused(minimized);
            // A minimized browser lets the visible page trim its memory too.
            if let Some(view) = self.tabs.get(self.active).and_then(|t| t.view.as_ref()) {
                if minimized {
                    view.trim_memory();
                }
            }
            self.layout_views();
            if !minimized {
                // The software renderer can come back from minimize with stale chrome (the toolbar
                // area goes blank), so force a full repaint.
                self.ui.window().request_redraw();
                if let Some(hwnd) = self.hwnd {
                    if win::is_software_renderer() {
                        win::repaint_all(hwnd);
                    }
                    win::restore_page_focus(hwnd);
                }
                if self.cfg.show_status_bar {
                    self.ensure_usage();
                }
                self.refresh_status();
            }
            self.update_power_throttling();
        }
    }

    // Pushing state to the UI

    fn refresh_all(&mut self) {
        // Native menus match the black chrome. (A no-op after the first call.)
        platform::set_dark_menus(true);
        self.ui.set_suggestions_open(self.suggestions_open);
        self.refresh_tabs();
        self.refresh_toolbar();
        self.refresh_title();
        self.sync_address();
        self.refresh_status();
    }

    fn refresh_tabs(&self) {
        let (slots, totals) = self.group_slots();
        let mut data: Vec<TabData> = self
            .tabs
            .iter()
            .zip(slots)
            .map(|(t, slot)| TabData {
                id: t.id as i32,
                title: if let Some(number) = desk::slot(&t.url) {
                    desk::saved_name(number)
                } else {
                    t.title.clone().into()
                },
                url: t.url.clone().into(),
                loading: t.loading && t.is_resident(),
                discarded: t.residency() == Residency::Discarded && page_of(&t.url) == Page::Web,
                pinned: t.pinned,
                favicon: t.favicon.clone(),
                private: t.private,
                agent: t.agent,
                agent_summary: t.work.summary(t.agent, &self.task_of(t)).into(),
                agent_detail: t.work.detail(t.muted).into(),
                group_id: if t.agent {
                    agent_groups::group_id(&t.group)
                } else {
                    0
                },
                audible: t.audible,
                muted: t.muted,
                crashed: t.crashed,
                page: page_of(&t.url),
                ..slot_fields(slot, || self.group_label(&t.group).into())
            })
            .collect();
        let any_loading = data.iter().any(|t| t.loading);
        // Rows are updated in place, and a tab that came, went or moved is added, taken out or
        // moved on its own: the other tabs keep their items, so they slide to their new places,
        // and a tab being dragged is not dropped by any title or loading change. Resetting the
        // model would rebuild every tab item.
        let model = &self.tabs_model;
        let old: Vec<TabData> = model.iter().collect();
        let ids = |rows: &[TabData]| rows.iter().map(|r| r.id).collect::<Vec<_>>();
        let change = row_change(&ids(&old), &ids(&data));
        let reshaped = |a: &TabData, b: &TabData| {
            (a.pinned, a.folded, a.grouped, a.chip_w) != (b.pinned, b.folded, b.grouped, b.chip_w)
        };
        if change != RowChange::Same
            || self.ui.get_active_tab() != self.active as i32
            || old.iter().zip(&data).any(|(a, b)| reshaped(a, b))
        {
            self.ui.invoke_slide_tabs();
        }
        match change {
            RowChange::Same => {}
            RowChange::Remove(at) => {
                model.remove(at);
            }
            RowChange::Insert(at) => model.insert(at, data[at].clone()),
            RowChange::Move(from, to) => {
                let row = model.remove(from);
                model.insert(to, row);
            }
            RowChange::Reset => model.set_vec(std::mem::take(&mut data)),
        }
        if change != RowChange::Same {
            self.ui.invoke_end_tab_drag();
        }
        for (i, row) in data.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&row) {
                model.set_row_data(i, row);
            }
        }
        self.ui.set_any_loading(any_loading);
        self.ui.set_active_tab(self.active as i32);
        self.ui.set_pinned_count(self.pinned_count() as i32);
        self.ui.set_folded_count(totals.folded as i32);
        self.ui.set_chips_width(totals.chips);
    }

    fn refresh_auth(&self) {
        let prompt = self
            .tabs
            .get(self.active)
            .filter(|tab| !tab.agent && tab.blocked.is_none() && tab.cert_error.is_none())
            .and_then(|tab| tab.view.as_ref())
            .and_then(WebView::auth_prompt);
        let id = prompt.as_ref().map_or(0, |p| p.id);
        if self.ui.get_auth_id() == id {
            return;
        }
        self.ui.set_auth_id(id);
        if let Some(prompt) = prompt {
            self.ui.set_auth_title(prompt.title.into());
            self.ui.set_auth_realm(prompt.realm.into());
            if self.win == self.focused {
                if let Some(hwnd) = self.hwnd {
                    win::focus_main_window(hwnd);
                }
            }
        } else {
            self.ui.set_auth_title(SharedString::new());
            self.ui.set_auth_realm(SharedString::new());
        }
    }

    fn answer_auth(&mut self, id: i32, credentials: Option<(String, String)>) {
        if id == 0 || self.ui.get_auth_id() != id {
            return;
        }
        if let Some(view) = self.tabs.get(self.active).and_then(|t| t.view.as_ref()) {
            view.answer_auth(id, credentials);
        }
        self.refresh_auth();
        self.layout_views();
        if self.ui.get_auth_id() == 0 {
            self.ui.invoke_focus_shortcuts();
            self.with_active_view(WebView::focus);
        }
    }

    fn refresh_toolbar(&self) {
        self.refresh_auth();
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let web = self.page() == Page::Web;
        self.refresh_zoom();
        self.ui.set_can_go_back(
            web && (tab.cert_error.is_some()
                || tab.blocked.is_some()
                || (tab.view.is_some() && tab.can_back)),
        );
        self.ui
            .set_can_go_forward(web && tab.view.is_some() && tab.can_forward);
        self.ui.set_loading(web && tab.loading);
        self.ui
            .set_bookmarked(web && self.bookmarks.contains(&tab.url));
        // The find bar belongs to the tab: it comes and goes with it. Its text is the field's
        // own while it is open (show_find_text).
        self.ui.set_find_open(web && tab.find.is_some());
        self.ui.set_find_count(tab.find_count);
        self.ui.set_find_active(tab.find_active);
        self.refresh_unresponsive_prompt();
        self.refresh_site_prompt();
        self.refresh_protocol_prompt();
        self.refresh_autofill_prompt();
        self.refresh_blocked();
        self.refresh_cert_error();
    }

    fn refresh_unresponsive_prompt(&self) {
        let text = self
            .tabs
            .get(self.active)
            .filter(|t| self.page() == Page::Web && t.unresponsive && !t.agent)
            .map(|t| unresponsive_label(&t.url, &t.title))
            .unwrap_or_default();
        self.ui.set_unresponsive_prompt(text.into());
    }

    fn answer_unresponsive(&mut self, terminate: bool) {
        let idx = self.active;
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        if !std::mem::replace(&mut tab.unresponsive, false) {
            return;
        }
        let id = tab.id;
        let site = tab.site();
        self.refresh_unresponsive_prompt();
        self.layout_views();
        if terminate {
            log!("tab {id}: exiting unresponsive page ({site})");
            self.tabs[idx].exited_unresponsive = true;
            let terminated = self.tabs[idx]
                .view
                .as_ref()
                .is_some_and(|view| view.answer_unresponsive(true));
            if !terminated {
                self.tabs[idx].exited_unresponsive = false;
            }
        } else {
            debug!("tab {id}: waiting on unresponsive page ({site})");
            if let Some(view) = &self.tabs[idx].view {
                let _ = view.answer_unresponsive(false);
            }
        }
    }

    fn refresh_title(&self) {
        let title = self
            .tabs
            .get(self.active)
            .map(|t| t.title.as_str())
            .unwrap_or("");
        // App name first so Task Manager shows "Tachyon" even when idle.
        let title = if title.is_empty() {
            "Tachyon".to_string()
        } else {
            format!("Tachyon - {title}")
        };
        self.ui.set_window_title(title.into());
    }

    fn refresh_status(&self) {
        if !self.cfg.show_status_bar || self.minimized || self.occluded {
            return;
        }
        let resident = self
            .tabs
            .iter()
            .filter(|t| t.residency() != Residency::Discarded)
            .count();
        let mut status = format!("Tabs {} ({resident} live)", self.tabs.len());
        let blocked = webview::blocked_requests();
        if blocked > 0 {
            status.push_str(&format!(", {blocked} blocked"));
        }
        if !self.status_message.is_empty() && self.status_window == self.win {
            status.push_str(" - ");
            status.push_str(&self.status_message);
        }
        self.ui.set_status_text(status.into());

        if self.usage.bytes > 0 {
            let text =
                memory::status_text(self.cpu_percent, self.usage.bytes, self.system_memory_total);
            self.ui.set_memory_text(text.into());
            // Over the memory budget, background tabs are being unloaded.
            self.ui
                .set_memory_over(self.usage.bytes >> 20 > self.cfg.memory_budget_mb);
        }
    }

    /// The lists are shared. Keep them while another window still uses them.
    fn release_page_list(&self) {
        let page = self.ui.get_page();
        let model = match page {
            Page::Bookmarks => &self.models.bookmarks,
            Page::History => &self.models.history,
            _ => return,
        };
        if !self.parked.iter().any(|slot| slot.ui.get_page() == page) {
            model.set_vec(Vec::new());
        }
    }

    fn refresh_bookmarks(&self) {
        if self.ui.get_page() == Page::Bookmarks
            || self
                .parked
                .iter()
                .any(|slot| slot.ui.get_page() == Page::Bookmarks)
        {
            self.refresh_bookmarks_page();
        }
        self.refresh_bookmarks_bar();
    }

    fn refresh_bookmarks_page(&self) {
        let items: Vec<_> = self
            .bookmarks
            .items()
            .iter()
            .map(|b| LinkData {
                title: b.title.as_str().into(),
                url: b.url.as_str().into(),
                detail: b.folder.as_str().into(),
                ..Default::default()
            })
            .collect();
        self.models.bookmarks.set_vec(items);
    }

    fn refresh_bookmarks_bar(&self) {
        if !self.cfg.show_bookmarks_bar {
            self.models.bar.set_vec(Vec::new());
            self.set_other_folder(SharedString::new());
            return;
        }
        let (entries, other) = self.bar_entries();
        let bar: Vec<_> = entries
            .into_iter()
            .map(|entry| match entry {
                FolderEntry::Bookmark(i) => {
                    let b = &self.bookmarks.items()[i];
                    BarItemData {
                        title: b.title.as_str().into(),
                        url: b.url.as_str().into(),
                        favicon: self.favicons.borrow_mut().get(&b.url).unwrap_or_default(),
                        index: i as i32,
                        folder: false,
                    }
                }
                FolderEntry::Folder(path, name) => BarItemData {
                    title: name.into(),
                    url: path.into(),
                    favicon: Image::default(),
                    index: -1,
                    folder: true,
                },
            })
            .collect();
        self.models.bar.set_vec(bar);
        self.set_other_folder(if other {
            OTHER_FOLDER.into()
        } else {
            SharedString::new()
        });
    }

    /// The bookmarks bar's chips in order: the top level, minus "Other Bookmarks", which has its
    /// own place at the bar's right end.
    fn bar_entries(&self) -> (Vec<FolderEntry>, bool) {
        let mut entries = self.bookmarks.folder_entries("");
        let count = entries.len();
        entries.retain(|e| !matches!(e, FolderEntry::Folder(path, _) if path == OTHER_FOLDER));
        let other = entries.len() < count;
        (entries, other)
    }

    fn refresh_history(&mut self) {
        let now = storage::now_secs();
        let entries: Vec<_> = if self.history_query.trim().is_empty() {
            self.history.items().iter().take(300).collect()
        } else {
            self.history.search(&self.history_query, 300)
        };
        let items: Vec<_> = entries
            .into_iter()
            .map(|h| LinkData {
                title: if h.title.is_empty() { &h.url } else { &h.title }
                    .as_str()
                    .into(),
                detail: storage::relative_time(h.last_visit, now).into(),
                url: h.url.as_str().into(),
                ..Default::default()
            })
            .collect();
        self.models.history.set_vec(items);
    }

    fn refresh_top_sites(&mut self) {
        if self.cfg.minimal_new_tab {
            return;
        }
        let mut top: Vec<(String, String)> = self
            .history
            .top_sites(TOP_SITE_COUNT)
            .into_iter()
            .map(|h| (h.url.clone(), h.title.clone()))
            .collect();
        // Until there is any history, the new tab page's tiles show the first bookmarks instead.
        if top.is_empty() {
            top = self
                .bookmarks
                .items()
                .iter()
                .take(TOP_SITE_COUNT)
                .map(|b| (b.url.clone(), b.title.clone()))
                .collect();
        }
        let items: Vec<LinkData> = top
            .into_iter()
            .map(|(url, title)| LinkData {
                title: if title.is_empty() {
                    url.clone().into()
                } else {
                    title.into()
                },
                detail: SharedString::new(),
                favicon: self.favicons.borrow_mut().get(&url).unwrap_or_default(),
                url: url.into(),
            })
            .collect();
        self.models.top_sites.set_vec(items);
    }

    // Tab management: pinning, duplicate, context menu, reordering

    fn set_tab_favicon_from_cache(&mut self, idx: usize) {
        if let Some(tab) = self.current.tabs.get_mut(idx) {
            if let Some(image) = self.favicons.borrow_mut().get(&tab.url) {
                tab.favicon = image;
            }
        }
    }

    fn tab_context_menu(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        // The size the measurement put on this tab, so the user can see what releasing it buys.
        let discard = match (tab.bytes >> 20, tab.unsaved) {
            (0, false) => "Discard tab".to_string(),
            (0, true) => "Discard tab (unsaved input)".to_string(),
            (mb, false) => format!("Discard tab ({mb} MB)"),
            (mb, true) => format!("Discard tab ({mb} MB, unsaved input)"),
        };
        let entries = menu::tab_menu_entries(&menu::TabMenu {
            pinned: tab.pinned,
            muted: tab.muted,
            discard,
            can_discard: idx != self.active
                && tab.view.is_some()
                && !tab.creating
                && !tab.work.canvas,
            can_move_left: self.step_target(idx, false).is_some(),
            can_move_right: self.step_target(idx, true).is_some(),
            tabs_to_right: idx + 1 < self.tabs.len(),
            others: self.tabs.len() > 1,
            can_reopen: !self.closed.is_empty(),
            can_keep: tab.agent && !tab.work.important && !tab.work.canvas,
            agent_busy: tab.work.busy(),
            agent_tabs: self.all_tabs().filter(|t| t.agent).count(),
        });
        let anchor = Anchor::Pointer(win::cursor_pos());
        self.open_menu(MenuKind::Tab(tab.id), anchor, Line::flat(entries));
    }

    fn tab_menu_picked(&mut self, tab: TabId, action: TabAction) {
        let Some(idx) = self.index_of(tab) else {
            return;
        };
        match action {
            TabAction::KeepTab => {
                self.tabs[idx].work.user_kept = true;
                self.user_touch_reason(idx, "user_kept");
            }
            TabAction::StopAgent => {
                self.tabs[idx].work.user_kept = true;
                let busy = self.tabs[idx].work.busy();
                self.user_touch_reason(idx, "user_stopped");
                let tab = &mut self.tabs[idx];
                if busy {
                    if let Some(view) = &tab.view {
                        view.cancel_capture();
                        if tab.loading {
                            view.stop();
                        }
                    }
                    self.refresh_agent_activity(idx);
                }
            }
            TabAction::Pin => self.toggle_pin(idx),
            TabAction::Duplicate => self.duplicate_tab(idx),
            TabAction::NewPrivateTab => self.run_shortcut(Shortcut::NewPrivateTab),
            TabAction::Reload => {
                self.user_navigation(idx);
                self.reload_tab(idx, false);
            }
            TabAction::Mute => self.toggle_mute(idx),
            TabAction::Discard => {
                self.discard(tab);
                self.refresh_tabs();
                self.refresh_status();
            }
            TabAction::MoveLeft | TabAction::MoveRight => {
                if let Some(to) = self.step_target(idx, action == TabAction::MoveRight) {
                    self.move_tab(idx, to);
                }
            }
            TabAction::MoveToNewWindow if self.tabs.len() > 1 => self.move_to_new_window(idx, None),
            TabAction::MoveToNewWindow => {}
            TabAction::Close => self.close_tab_for(idx, ResumeCause::UserInput),
            TabAction::CloseOthers => self.close_unpinned_tabs(|i| i != idx),
            TabAction::CloseToRight => self.close_unpinned_tabs(|i| i > idx),
            TabAction::ReopenClosed => self.run_shortcut(Shortcut::ReopenClosedTab),
            TabAction::CloseAgentTabs => {
                let closed = self.close_agent_tabs(None);
                self.set_status(&format!("Closed {closed} agent tab(s)"));
            }
        }
    }

    /// Closes the agent tabs of every window, or only the tabs of one agent's group; a window left
    /// with nothing closes too.
    fn close_agent_tabs(&mut self, group: Option<&str>) -> usize {
        self.close_agent_tabs_matching(group, None)
    }

    fn close_agent_tabs_matching(
        &mut self,
        group: Option<&str>,
        who: Option<&mcp::agent::Identity>,
    ) -> usize {
        let cause = if who.is_none() {
            ResumeCause::UserInput
        } else {
            ResumeCause::Activation
        };
        let home = self.win;
        let mut closed = 0;
        for win in self.window_ids() {
            if !self.enter(win) {
                continue;
            }
            let ids: Vec<TabId> = self
                .tabs
                .iter()
                .filter(|t| {
                    // The user's "Close group" closes the tabs in the group; an agent closing its
                    // group closes its tabs dragged out of it too.
                    t.agent
                        && who.is_none_or(|owner| t.work.cleanup(owner))
                        && group.is_none_or(|key| match who {
                            Some(_) => t.group == key,
                            None => t.lane() == Lane::Group(key),
                        })
                })
                .map(|t| t.id)
                .collect();
            if ids.is_empty() {
                continue;
            }
            // Never quit the browser if every open tab is an agent tab; leave a blank tab open
            // instead.
            if ids.len() >= self.tabs.len() && self.parked.is_empty() {
                self.push_tab(String::new(), String::new());
            }
            closed += self.close_tabs_by_id(ids, cause);
        }
        // That window may have closed with its tabs: then the one the user is in now.
        if !self.enter(home) {
            let focused = self.focused;
            self.enter(focused);
        }
        closed
    }

    fn toggle_mute(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        let muted = !tab.muted;
        if let Err(message) = self.set_tab_muted(idx, muted) {
            log!("Cannot change speaker mute: {message}");
            self.set_status(&message);
        }
    }

    fn set_tab_muted(&mut self, idx: usize, muted: bool) -> Result<(), String> {
        if !muted {
            self.wake_agent_page(idx, ResumeCause::Media);
        }
        let tab = &mut self.tabs[idx];
        if let Some(view) = &tab.view {
            view.set_muted(muted, tab.agent)?;
        }
        tab.muted = muted;
        // An agent's tab comes back after a restart as muted as it was.
        self.session_dirty |= tab.agent;
        self.refresh_tabs();
        Ok(())
    }

    fn bookmark_menu(&mut self, idx: usize) {
        let Some(url) = self.bookmarks.items().get(idx).map(|b| b.url.clone()) else {
            return;
        };
        let kind = MenuKind::Bookmark { index: idx, url };
        let anchor = Anchor::Pointer(win::cursor_pos());
        self.open_menu(kind, anchor, Line::flat(menu::bookmark_menu_entries()));
    }

    // The list can change while a menu or editor is open. Prefer the original
    // index when the same URL is bookmarked more than once.
    fn bookmark_index(&self, index: usize, url: &str) -> Option<usize> {
        let items = self.bookmarks.items();
        if items.get(index).is_some_and(|b| b.url == url) {
            Some(index)
        } else {
            items.iter().position(|b| b.url == url)
        }
    }

    fn bookmark_menu_picked(&mut self, index: usize, url: String, action: BookmarkAction) {
        let idx = self.bookmark_index(index, &url);
        match (action, idx) {
            (BookmarkAction::Open, _) => self.open_url(url),
            (BookmarkAction::OpenInNewTab, _) => self.handle_ui(UiEvent::OpenUrlNewTab(url, false)),
            (BookmarkAction::Edit, Some(idx)) => self.open_bookmark_editor(idx),
            (BookmarkAction::Delete, Some(idx)) => self.handle_ui(UiEvent::RemoveBookmark(idx)),
            (BookmarkAction::SortBar, _) => self.sort_bookmarks(""),
            (BookmarkAction::Edit | BookmarkAction::Delete, None) => {}
        }
    }

    /// A bookmarks-bar folder's right-click menu.
    fn bookmark_folder_context_menu(&mut self, path: &str) {
        let name = path.rsplit('/').next().unwrap_or(path);
        let lines = Line::flat(menu::folder_menu_entries(name));
        let anchor = Anchor::Pointer(win::cursor_pos());
        self.open_menu(MenuKind::BookmarkFolder(path.to_string()), anchor, lines);
    }

    fn sort_bookmarks(&mut self, folder: &str) {
        self.bookmarks.sort_by_name(folder);
        self.save_bookmarks();
        self.refresh_bookmarks();
    }

    /// Moves a bookmarks-bar chip into the gap `to` (0 = before the first chip). "Other Bookmarks"
    /// is not on the bar's list but keeps its own place among the top-level entries.
    fn move_bar_item(&mut self, from: usize, to: usize) {
        let (mut bar, _) = self.bar_entries();
        if from >= bar.len() || to > bar.len() || to == from || to == from + 1 {
            return;
        }
        let entry = bar.remove(from);
        bar.insert(if to > from { to - 1 } else { to }, entry);
        let mut bar = bar.into_iter();
        let order: Vec<FolderEntry> = self
            .bookmarks
            .folder_entries("")
            .into_iter()
            .map(|e| match e {
                FolderEntry::Folder(ref path, _) if path == OTHER_FOLDER => e,
                _ => bar.next().unwrap_or(e),
            })
            .collect();
        self.bookmarks.reorder("", &order);
        self.save_bookmarks();
        self.refresh_bookmarks();
    }

    /// Edits a bookmark in a small window over the page, where the bookmarks bar asked for it,
    /// instead of leaving the page for the bookmarks page.
    fn open_bookmark_editor(&mut self, idx: usize) {
        let (Some(hwnd), Some(b)) = (self.hwnd, self.bookmarks.items().get(idx)) else {
            return;
        };
        // The editor belongs to the window it opens over: Windows keeps an owned window above its
        // own owner only, so one made over another window could open behind this one.
        if self.editor_owner != Some(hwnd) {
            // Left open over another window: that edit is dropped, and its window works again.
            if self.editing_bookmark.take().is_some() {
                if let Some(owner) = self.editor_owner {
                    win::set_enabled(owner, true);
                }
            }
            self.bookmark_editor = None;
        }
        let editor = match &mut self.bookmark_editor {
            Some(editor) => editor,
            None => {
                win::own_later_windows(hwnd);
                self.editor_owner = Some(hwnd);
                let editor = match BookmarkEditor::new() {
                    Ok(editor) => editor,
                    Err(e) => {
                        log!("cannot create the bookmark editor: {e}");
                        return;
                    }
                };
                let action = |a: EditorAction| {
                    move || post(Event::Ui(ANY_WINDOW, UiEvent::BookmarkEditor(a)))
                };
                editor.on_save(action(EditorAction::Save));
                editor.on_cancel(action(EditorAction::Cancel));
                editor.on_remove(action(EditorAction::Remove));
                editor.window().on_close_requested(|| {
                    post(Event::Ui(
                        ANY_WINDOW,
                        UiEvent::BookmarkEditor(EditorAction::Cancel),
                    ));
                    slint::CloseRequestResponse::KeepWindowShown
                });
                self.bookmark_editor.insert(editor)
            }
        };
        // A bookmark without a real name shows an empty field, as on the bookmarks page.
        editor.set_name_text(if b.title == b.url {
            SharedString::new()
        } else {
            b.title.as_str().into()
        });
        editor.set_url_text(b.url.as_str().into());
        editor.set_folder_text(b.folder.as_str().into());

        let parent = self.current.ui.window();
        let scale = parent.scale_factor();
        let (w, h) = ((440.0 * scale) as i32, (250.0 * scale) as i32);
        #[cfg(windows)]
        let (x, y) = {
            let ((px, py), frame) = win::cursor_and_client_rect(hwnd);
            let x = (px - (24.0 * scale) as i32)
                .min(frame.right - w - 8)
                .max(frame.left + 8);
            let y = (py + (12.0 * scale) as i32)
                .min(frame.bottom - h - 8)
                .max(frame.top + 8);
            (x, y)
        };
        #[cfg(unix)]
        let (x, y) = {
            let position = parent.position();
            let size = parent.size();
            (
                position.x + (size.width as i32 - w) / 2,
                position.y + (size.height as i32 - h) / 2,
            )
        };
        editor
            .window()
            .set_position(slint::PhysicalPosition::new(x, y));
        if let Err(e) = editor.show() {
            log!("cannot show the bookmark editor: {e}");
            return;
        }
        win::set_enabled(hwnd, false);
        editor.invoke_begin();
        self.editing_bookmark = Some((idx, b.url.clone()));
        self.editor_window = self.win;
    }

    fn on_bookmark_editor(&mut self, action: EditorAction) {
        let (Some(editor), Some((idx, url))) =
            (&self.bookmark_editor, self.editing_bookmark.take())
        else {
            return;
        };
        let idx = self.bookmark_index(idx, &url);
        match (action, idx) {
            (EditorAction::Save, Some(idx)) => {
                let (title, url, folder) = (
                    editor.get_name_text(),
                    editor.get_url_text(),
                    editor.get_folder_text(),
                );
                self.bookmarks.update(idx, &title, &url, &folder);
            }
            (EditorAction::Remove, Some(idx)) => self.bookmarks.remove(idx),
            _ => {}
        }
        if let Some(hwnd) = self.hwnd {
            win::set_enabled(hwnd, true);
        }
        let _ = editor.hide();
        self.save_bookmarks();
        self.refresh_bookmarks();
        self.refresh_toolbar();
    }

    /// A bookmarks-bar folder drops down as a menu, its subfolders opening beside it.
    fn bookmark_folder_menu(&mut self, path: String, chip: [f32; 4]) {
        let entries = self.bookmarks.folder_entries(&path);
        self.open_bookmark_menu(MenuKind::Bookmarks(path), entries, chip, false);
    }

    /// The » button lists the bar's chips from the first one that did not fit.
    fn bookmark_overflow_menu(&mut self, first: usize, button: [f32; 4]) {
        let entries = self.bar_entries().0.into_iter().skip(first).collect();
        self.open_bookmark_menu(MenuKind::Bookmarks("»".into()), entries, button, true);
    }

    /// Shows a menu of bookmark entries below the chip or button at `at` (logical pixels). A
    /// second click on the chip whose menu is open closes it.
    fn open_bookmark_menu(
        &mut self,
        kind: MenuKind,
        entries: Vec<FolderEntry>,
        at: [f32; 4],
        right_aligned: bool,
    ) {
        let Some(button) = self.screen_rect(at) else {
            return;
        };
        if self.menu.press_closed_it(self.win, &kind, button) {
            return;
        }
        let lines = self.bookmark_lines(entries);
        let anchor = Anchor::Below {
            button,
            right_aligned,
        };
        self.open_menu(kind, anchor, lines);
    }

    /// Menu lines for bookmark-folder entries, each with its icon like on the bookmarks bar, and
    /// subfolders opening beside. A line's id is its bookmark's index.
    fn bookmark_lines(&mut self, entries: Vec<FolderEntry>) -> Vec<Line> {
        if entries.is_empty() {
            let mut empty = menu::line(-1, "Empty", "", "");
            empty.enabled = false;
            return Line::flat(vec![empty]);
        }
        entries
            .into_iter()
            .map(|entry| match entry {
                FolderEntry::Bookmark(i) => {
                    let b = &self.bookmarks.items()[i];
                    let label = if b.title.is_empty() { &b.url } else { &b.title };
                    let mut line = menu::line(i as i32, label, "", "globe");
                    line.image = self.favicons.borrow_mut().get(&b.url).unwrap_or_default();
                    Line {
                        entry: line,
                        sub: Vec::new(),
                    }
                }
                FolderEntry::Folder(path, name) => {
                    let mut line = menu::line(-1, &name, "", "folder");
                    line.submenu = true;
                    let sub = self.bookmarks.folder_entries(&path);
                    Line {
                        entry: line,
                        sub: self.bookmark_lines(sub),
                    }
                }
            })
            .collect()
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.pinned).count()
    }

    /// Pinning puts a tab after the pinned ones, unpinning right after them, as in Chrome.
    fn toggle_pin(&mut self, idx: usize) {
        let active = self.tabs[self.active].id;
        let mut tab = self.tabs.remove(idx);
        let pins = self.pinned_count();
        tab.pinned = !tab.pinned;
        // An agent's tab joins its group only beside it (fix_membership).
        tab.loose = tab.agent;
        self.tabs.insert(pins, tab);
        self.fix_membership(pins);
        self.settle_tabs();
        self.active = self.index_of(active).unwrap_or(0);
        self.session_dirty = true;
        let active = self.active;
        self.activate(active);
    }

    fn duplicate_tab(&mut self, idx: usize) {
        let tab = &self.tabs[idx];
        if tab.url.is_empty() {
            return;
        }
        let (url, title) = (tab.url.clone(), tab.title.clone());
        let private = tab.private;
        let id = tab.id;
        // Right after it, as in Chrome, opened from it; past an agent's group it cannot join.
        self.forget_openers();
        let new_idx = self.insert_tab(idx + 1, url, title, None);
        self.tabs[new_idx].private = private;
        self.tabs[new_idx].strip_opener = Some(id);
        self.activate(new_idx);
    }

    /// Moves a tab to `to` among its kind: pinned tabs among the pinned, the rest anywhere after
    /// them but inside an agent's group, which only that agent's tabs join. An agent's tab that
    /// leaves its group's side becomes a plain tab of the agent's, as a tab leaving a group in
    /// Chrome.
    fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let pins = self.pinned_count();
        if self.tabs[from].pinned != (to < pins) || !self.may_land(from, to) {
            return;
        }
        let tab = self.tabs.remove(from);
        self.pass_on_openers(tab.id, tab.strip_opener);
        self.tabs.insert(to, tab);
        self.active = self.index_of_active_after_move(from, to);
        self.fix_membership(to);
        self.settle_tabs();
        self.session_dirty = true;
        self.refresh_tabs();
    }

    fn index_of_active_after_move(&self, from: usize, to: usize) -> usize {
        let a = self.active;
        if a == from {
            to
        } else if from < a && a <= to {
            a - 1
        } else if to <= a && a < from {
            a + 1
        } else {
            a
        }
    }

    fn close_unpinned_tabs(&mut self, selected: impl Fn(usize) -> bool) {
        let ids = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, tab)| !tab.pinned && selected(*i))
            .map(|(_, tab)| tab.id)
            .collect();
        self.close_tabs_by_id(ids, ResumeCause::UserInput);
    }

    fn close_tabs_by_id(&mut self, ids: Vec<TabId>, cause: ResumeCause) -> usize {
        let mut closed = 0;
        // Each close can reorder the remaining tabs.
        for id in ids {
            if let Some(i) = self.index_of(id) {
                self.close_tab_for(i, cause);
                closed += 1;
            }
        }
        closed
    }

    // Import

    fn refresh_import(&mut self) {
        self.import_profiles = import::detect_profiles();
        let rows: Vec<ImportProfileData> = self
            .import_profiles
            .iter()
            .enumerate()
            .map(|(i, p)| ImportProfileData {
                id: i as i32,
                label: p.label().into(),
                selected: true,
            })
            .collect();
        self.models.import_profiles.set_vec(rows);
        if self.import_profiles.is_empty() {
            self.set_import_message("".into());
        }
    }

    fn run_import(&mut self, want_bookmarks: bool, want_history: bool) {
        let selected: Vec<usize> = self
            .models
            .import_profiles
            .iter()
            .filter(|r| r.selected)
            .map(|r| r.id as usize)
            .filter(|&i| i < self.import_profiles.len())
            .collect();
        if selected.is_empty() {
            self.set_import_message("Select at least one profile first.".into());
            return;
        }
        let what = import::Selection {
            bookmarks: want_bookmarks,
            history: want_history,
        };
        let scratch = self.paths.root.join("import-tmp");
        let (mut n_bm, mut n_hist, mut errors, mut icons) =
            (0usize, 0usize, Vec::new(), Vec::new());
        let now = storage::now_secs();
        for i in selected {
            let data = import::read_profile(&self.import_profiles[i], what, &scratch);
            errors.extend(data.errors);
            icons.extend(data.icons);
            for b in data.bookmarks {
                if self.bookmarks.contains(&b.url) {
                    self.bookmarks.file_if_loose(&b.url, &b.folder);
                } else {
                    self.bookmarks.add(&b.url, &b.title, &b.folder);
                    n_bm += 1;
                }
            }
            for v in data.history {
                self.history.record(
                    &v.url,
                    &v.title,
                    if v.last_visit > 0 { v.last_visit } else { now },
                );
                n_hist += 1;
            }
        }
        if let Err(e) = std::fs::remove_dir_all(&scratch) {
            if e.kind() != std::io::ErrorKind::NotFound {
                errors.push(format!(
                    "Temporary copies of browsing data may remain in {}. Close any files in that folder and delete it manually. ({e})",
                    scratch.display()
                ));
            }
        }
        // Icons for what is on screen right after the import (bookmarks, new-tab tiles), so they
        // don't stay globes until each site is visited. The rest arrive as sites are visited.
        let hosts: HashSet<String> = self
            .bookmarks
            .items()
            .iter()
            .map(|b| b.url.as_str())
            .chain(
                self.history
                    .top_sites(TOP_SITE_COUNT)
                    .into_iter()
                    .map(|h| h.url.as_str()),
            )
            .filter_map(url_input::host_of)
            .collect();
        self.favicons.borrow_mut().import(&icons, &hosts);
        self.save_bookmarks();
        self.save_history();
        self.refresh_bookmarks();
        self.refresh_top_sites();
        let mut msg = format!("Imported {n_bm} bookmarks and {n_hist} history entries.");
        if !errors.is_empty() {
            msg.push('\n');
            msg.push_str(&errors.join("\n"));
        }
        self.set_import_message(msg.into());
    }

    // MCP tool calls (run on the UI thread; see `mcp_dispatch`)

    /// Resolves an optional tab id to an index, defaulting to the active tab, and takes up the
    /// tab's window.
    fn mcp_tab_index(&mut self, tab: Option<TabId>) -> Result<usize, String> {
        self.mcp_tab_index_for(tab, None)
    }

    fn mcp_tab_index_for(
        &mut self,
        tab: Option<TabId>,
        who: Option<&mcp::agent::Identity>,
    ) -> Result<usize, String> {
        match tab {
            Some(id) => {
                if let Some(win) = self.window_of_tab(id) {
                    self.enter(win);
                }
                self.index_of(id).ok_or_else(|| self.missing_tab(id, who))
            }
            None => (!self.tabs.is_empty())
                .then_some(self.active)
                .ok_or_else(|| "No open tabs".to_string()),
        }
    }

    /// History, reload and legacy script calls don't go through native Begin/End.
    fn wake_agent_page(&mut self, idx: usize, cause: ResumeCause) {
        if self.tabs[idx].agent && !self.tabs[idx].work.busy() {
            self.tabs[idx].last_active_ms = self.now_ms();
            self.tabs[idx].resume(cause);
        }
    }

    /// Returns the tab's WebView, creating it first if the tab was discarded.
    fn mcp_live_view(&mut self, idx: usize) -> Result<&WebView, String> {
        self.mcp_live_view_for(idx, ResumeCause::Agent)
    }

    fn mcp_live_view_for(&mut self, idx: usize, cause: ResumeCause) -> Result<&WebView, String> {
        self.wake_agent_page(idx, cause);
        if self.tabs[idx].view.is_none() && page_of(&self.tabs[idx].url) == Page::Web {
            self.ensure_view(idx);
            return Err("Tab is loading; try again in a moment".into());
        }
        self.tabs[idx]
            .view
            .as_ref()
            .ok_or_else(|| "This tab does not contain a web page".into())
    }

    // Called on the UI thread before every pacing decision, including retries.
    // No other UI event runs between this check and dispatch.
    fn authorize_mcp_target(
        &mut self,
        call: &mcp::Call,
        who: Option<&mcp::agent::Identity>,
    ) -> Result<(), String> {
        use mcp::agent::Op;
        use mcp::Call;
        let (tab, owner) = match call {
            Call::Agent(cmd) => match cmd.op {
                // Session operations filter their own results. Downloads may
                // refer to closed tabs and cleanup can race with manual close.
                Op::Tabs { .. }
                | Op::Downloads
                | Op::DownloadCancel(_)
                | Op::DownloadFind { .. }
                | Op::DownloadReleasePending(_)
                | Op::Cleanup(_)
                | Op::Close
                | Op::Review(_)
                | Op::Label
                | Op::CanvasLibrary(_)
                | Op::BrowserStatus { .. }
                | Op::RequestApproval(..)
                | Op::Plugins(_)
                | Op::Open { .. } => return Ok(()),
                _ => (
                    Some(cmd.tab.ok_or("Provide tab from tabs or open")?),
                    Some(&cmd.who),
                ),
            },
            Call::CloseTab { tab, .. } | Call::ActivateTab { tab } => (Some(*tab), who),
            Call::Navigate { tab, .. }
            | Call::Back { tab }
            | Call::Forward { tab }
            | Call::Reload { tab, .. }
            | Call::PageText { tab }
            | Call::PageHtml { tab }
            | Call::ExecuteJs { tab, .. }
            | Call::Screenshot { tab } => (*tab, who),
            Call::As(..) => unreachable!(),
            Call::ListTabs | Call::NewTab(_) | Call::CloseAgentTabs { .. } | Call::CdpInfo => {
                return Ok(())
            }
        };
        let i = self.mcp_tab_index_for(tab, owner)?;
        self.tabs[i].check_session(owner)
    }

    fn cancel_pending_cdp(&self, tab_id: TabId, cdp_id: i32) {
        if let Some(view) = self
            .all_tabs()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.view.as_ref())
        {
            view.cancel_cdp(cdp_id);
        }
    }

    fn dispatch_mcp_call(
        &mut self,
        call: mcp::Call,
        answer: McpAnswer,
        cancel: Option<&McpCancel>,
    ) {
        let (owner, operation) = match &call {
            mcp::Call::As(who, inner) => (Some(who), inner.as_ref()),
            other => (None, other),
        };
        if let Err(error) = self.authorize_mcp_target(operation, owner) {
            let _ = answer.send(Err(error));
            return;
        }
        self.run_mcp_call_with_cancel(call, answer, cancel);
    }

    #[cfg(test)]
    fn run_mcp_call(&mut self, call: mcp::Call, answer: McpAnswer) {
        self.run_mcp_call_with_cancel(call, answer, None);
    }

    fn run_mcp_call_with_cancel(
        &mut self,
        call: mcp::Call,
        answer: McpAnswer,
        cancel: Option<&McpCancel>,
    ) {
        use mcp::Call;
        // Even trace logs must not contain agent URLs, scripts or session tokens.
        debug!("mcp {}", describe(&call, false));
        let reply = |answer: &McpAnswer, value: Result<serde_json::Value, String>| {
            let _ = answer.send(value);
        };
        let (who, call) = match call {
            Call::As(who, call) => (Some(who), *call),
            call => (None, call),
        };
        match call {
            Call::As(..) => unreachable!(),
            Call::Agent(cmd) => self.agent_command(cmd, answer, cancel),
            Call::ListTabs => {
                self.ensure_usage();
                self.sample_tasks_until_ms = self.now_ms() + 6_000;
                // Every window's tabs, oldest window first; "active" is the tab its window shows.
                let mut windows: Vec<(WinId, &Vec<Tab>, usize)> =
                    self.windows().map(|s| (s.win, &s.tabs, s.active)).collect();
                windows.sort_by_key(|w| w.0);
                let this = &*self;
                let who = who.as_ref();
                let tabs: Vec<serde_json::Value> = windows
                    .into_iter()
                    .flat_map(|(win, tabs, active)| {
                        tabs.iter().enumerate().map(move |(i, t)| {
                            if let Some(mut row) = t.limited_status(who) {
                                row["tab_id"] = serde_json::json!(t.id);
                                row["agent"] = serde_json::json!(true);
                                row["active"] = serde_json::json!(i == active);
                                return row;
                            }
                            serde_json::json!({
                                "tab_id": t.id,
                                "title": t.title,
                                "url": t.url,
                                "active": i == active,
                                "window": win,
                                "pinned": t.pinned,
                                "agent": t.agent,
                                "owner": t.work.owner(t.agent),
                                "important": t.work.important,
                                "muted": t.muted,
                                "group": t.agent.then(|| this.group_label(&t.group)),
                                "loaded": t.view.is_some(),
                                "suspended": t.suspended,
                                "task_bytes": t.bytes,
                                // The site asks the user about notifications, and waits for them.
                                "notification_question": t.notify_ask.as_deref()
                                    .map(crate::notifications::site_label),
                            })
                        })
                    })
                    .collect();
                reply(
                    &answer,
                    Ok(
                        serde_json::json!({ "tabs": tabs, "browser_bytes": self.usage.bytes, "processes": self.usage.processes }),
                    ),
                );
            }
            Call::NewTab(mcp::NewTab {
                url,
                activate,
                group,
                owner,
            }) => {
                let url = url
                    .and_then(|u| {
                        url_input::to_url_with_bangs(&u, &self.cfg.search_url, &self.cfg.bangs)
                    })
                    .unwrap_or_else(|| "about:blank".to_string());
                let idx = self.insert_agent_tab(url, owner, group.as_deref());
                self.tabs[idx].work.direct_cdp = true;
                self.tabs[idx].muted = true;
                let id = self.tabs[idx].id;
                let label = self.group_label(&self.tabs[idx].group);
                if activate {
                    self.activate(idx);
                } else {
                    self.ensure_view(idx);
                    self.refresh_all();
                }
                reply(
                    &answer,
                    Ok(serde_json::json!({ "tab_id": id, "agent": true, "group": label })),
                );
            }
            Call::CloseTab { tab, force } => {
                let result = self
                    .mcp_tab_index_for(Some(tab), who.as_ref())
                    .and_then(|idx| {
                        let who = who.as_ref().ok_or("Use a verified agent session")?;
                        self.tabs[idx].require_closable(who, force)?;
                        self.close_agent_tab(idx);
                        Ok(serde_json::json!({ "closed": tab }))
                    });
                reply(&answer, result);
            }
            Call::CloseAgentTabs { owner, group } => {
                let closed = self.close_agent_tabs_matching(group.as_deref(), Some(&owner));
                reply(&answer, Ok(serde_json::json!({ "closed": closed })));
            }
            Call::CdpInfo => {
                self.create_environment();
                let port = self.active_cdp_port();
                let agent_tabs = self.all_tabs().filter(|t| t.agent).count();
                let tabs = self.all_tabs().count();
                // Do not block CEF's UI thread waiting on its own debug server.
                std::thread::spawn(move || {
                    let ws = port.and_then(devtools::browser_ws_url);
                    let _ = answer.send(Ok(serde_json::json!({
                        "ok": port.is_some(),
                        "cdp_port": port,
                        "cdp_ws": ws,
                        "tabs": tabs,
                        "agent_tabs": agent_tabs,
                    })));
                });
            }
            Call::ActivateTab { tab } => match self.mcp_tab_index(Some(tab)) {
                Ok(idx) => {
                    self.activate_for(idx, ResumeCause::Agent);
                    reply(&answer, Ok(serde_json::json!({ "active": tab })));
                }
                Err(e) => reply(&answer, Err(e)),
            },
            Call::Navigate { tab, url } => {
                let Some(url) =
                    url_input::to_url_with_bangs(&url, &self.cfg.search_url, &self.cfg.bangs)
                else {
                    reply(&answer, Err("URL is empty".into()));
                    return;
                };
                match self.mcp_tab_index(tab) {
                    Ok(idx) => {
                        let response = serde_json::json!({ "url": url.split(['?', '#']).next() });
                        if idx == self.active {
                            self.navigate_active(url);
                        } else {
                            self.load(idx, url);
                            self.refresh_all();
                        }
                        reply(&answer, Ok(response));
                    }
                    Err(e) => reply(&answer, Err(e)),
                }
            }
            Call::Back { tab } | Call::Forward { tab } | Call::Reload { tab, .. } => {
                let is_back = matches!(call, Call::Back { .. });
                let is_forward = matches!(call, Call::Forward { .. });
                let result = self.mcp_tab_index(tab).and_then(|idx| {
                    let view = self.mcp_live_view_for(idx, ResumeCause::Navigation)?;
                    if is_back {
                        view.go_back();
                    } else if is_forward {
                        view.go_forward();
                    } else {
                        self.reload_tab(
                            idx,
                            matches!(
                                call,
                                Call::Reload {
                                    bypass_cache: true,
                                    ..
                                }
                            ),
                        );
                    }
                    Ok(serde_json::json!({ "ok": true }))
                });
                reply(&answer, result);
            }
            Call::PageText { tab } => {
                self.mcp_script(tab, "document.body ? document.body.innerText : ''", answer)
            }
            Call::PageHtml { tab } => {
                self.mcp_script(tab, "document.documentElement.outerHTML", answer)
            }
            Call::ExecuteJs { tab, script } => self.mcp_script(tab, &script, answer),
            Call::Screenshot { tab } => {
                // Only an active, visible page has a current composited frame.
                let idx = self.mcp_tab_index(tab).and_then(|idx| {
                    if idx == self.active && self.web_shown() {
                        Ok(idx)
                    } else {
                        Err(
                            "Can only capture the currently visible tab; call activate_tab first"
                                .to_string(),
                        )
                    }
                });
                match idx.and_then(|idx| self.mcp_live_view(idx)) {
                    Ok(view) => view.capture_png(move |result| {
                        let _ = answer.send(result.map(|png| {
                            use base64::Engine;
                            serde_json::json!({
                                "png_base64": base64::engine::general_purpose::STANDARD.encode(png)
                            })
                        }));
                    }),
                    Err(e) => reply(&answer, Err(e)),
                }
            }
        }
    }

    /// Runs a script in a tab and answers with its value. CEF hands back JSON, so a string
    /// result is unwrapped to plain text and anything else is passed through as-is.
    fn mcp_script(&mut self, tab: Option<TabId>, script: &str, answer: McpAnswer) {
        match self
            .mcp_tab_index(tab)
            .and_then(|idx| self.mcp_live_view(idx))
        {
            Ok(view) => view.execute_script(script, move |result| {
                let value = result.map(|json| {
                    serde_json::from_str::<serde_json::Value>(&json)
                        .unwrap_or(serde_json::Value::String(json))
                });
                let _ = answer.send(value);
            }),
            Err(e) => {
                let _ = answer.send(Err(e));
            }
        }
    }

    // Docked DevTools

    fn toggle_devtools(&mut self) {
        let Some(id) = self.tabs.get(self.active).map(|t| t.id) else {
            return;
        };
        if self.devtools_view.is_some() || self.devtools_creating {
            self.devtools_tabs.remove(&id);
            self.close_devtools();
            return;
        }
        match self.page() {
            // The new-tab page is drawn by us, with nothing to inspect: give the tab a blank page
            // (as Chrome does for about:blank) and let it open once that page has loaded.
            Page::NewTab => {
                self.devtools_tabs.insert(id);
                self.open_url("about:blank".into());
            }
            Page::Web => {
                self.devtools_tabs.insert(id);
                // A page still being created opens it when it has loaded (reopen_devtools).
                if self.tabs[self.active].view.is_some() {
                    self.open_devtools();
                }
            }
            _ => self.set_status("Open a web page first to use DevTools"),
        }
    }

    /// Brings back the DevTools the active tab had open, once its page is there to attach to (a
    /// released tab gets its page back only after it loads again).
    fn reopen_devtools(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let ready = tab.view.is_some() && !tab.loading && page_of(&tab.url) == Page::Web;
        if ready
            && self.devtools_tabs.contains(&tab.id)
            && self.devtools_view.is_none()
            && !self.devtools_creating
        {
            self.open_devtools();
        }
    }

    fn open_devtools(&mut self) {
        let Some(port) = self.active_cdp_port() else {
            return;
        };
        let current = &mut self.current;
        let tab = &current.tabs[current.active];
        let Some(view) = &tab.view else { return };
        current.devtools_creating = true;
        current.devtools_tab = tab.id;
        current.devtools_generation += 1;
        let generation = current.devtools_generation;
        current.ui.set_devtools_open(true);
        let win = current.win;
        view.inspector_url(port, move |result| {
            post(Event::DevtoolsTarget(win, generation, result))
        });
    }

    fn attach_devtools(&mut self, result: Result<String, String>) {
        let Some(hwnd) = self.hwnd else {
            return;
        };
        let win = self.win;
        let generation = self.devtools_generation;
        let started = result.and_then(|frontend| {
            self.pending_devtools_url = Some(frontend);
            webview::create_view(
                "about:blank",
                hwnd,
                self.devtools_bounds(),
                webview::Profile::Default,
                0,
                false,
                0,
                false,
                None,
                Arc::default(),
                move |result| post(Event::DevtoolsViewCreated(win, generation, result)),
            )
        });
        if let Err(e) = started {
            self.on_devtools_view_created(Err(e));
        }
    }

    fn on_devtools_view_created(&mut self, result: Result<WebView, String>) {
        self.devtools_creating = false;
        match result {
            Ok(view) => {
                view.add_startup_script(devtools::FRONTEND_DEFAULTS_SCRIPT);
                if let Some(url) = self.pending_devtools_url.take() {
                    view.navigate(&url);
                }
                self.devtools_view = Some(view);
                self.memory_sampler.invalidate();
                self.layout_views();
            }
            Err(e) => {
                self.report(Problem::new(
                    notices::Topic::DevTools,
                    problems::DEVTOOLS_UNDOCKED,
                    format!("DevTools attach failed: {e}"),
                ));
                self.devtools_tabs.remove(&self.current.devtools_tab);
                self.ui.set_devtools_open(false);
                self.with_active_view(WebView::open_devtools_window);
            }
        }
    }

    /// A rectangle of this window (x, y, width, height in logical pixels) on the screen.
    fn screen_rect(&self, [x, y, w, h]: [f32; 4]) -> Option<Bounds> {
        let hwnd = self.hwnd?;
        let scale = self.ui.window().scale_factor();
        let ((ox, oy), _) = win::client_origin_and_width(hwnd);
        let px = |v: f32| (v * scale).round() as i32;
        Some(Bounds {
            left: ox + px(x),
            top: oy + px(y),
            right: ox + px(x + w),
            bottom: oy + px(y + h),
        })
    }

    /// Opens a menu of `lines` over this window, in a window of its own: Tachyon's look, and
    /// above the web page, which covers anything Slint draws inside the browser window.
    fn open_menu(&mut self, kind: MenuKind, anchor: Anchor, lines: Vec<Line>) {
        let Some(hwnd) = self.hwnd else { return };
        let style = menu::Style {
            scale: self.ui.window().scale_factor(),
            border: menu::rgb(self.ui.global::<Theme>().get_popup_border()),
            theme: self.theme.clone(),
        };
        let main = kind == MenuKind::Main;
        let opened = self.menu.open(hwnd, self.win, kind, anchor, lines, style);
        self.ui.set_menu_open(opened && main);
    }

    /// A line of the open menu was picked.
    fn menu_picked(&mut self, id: i32, new_tab: bool) {
        let kind = self.menu.kind.clone();
        if let MenuKind::PageInfo(tab, origin) = kind {
            if !self.page_info_picked(tab, origin.as_deref(), id) {
                self.menu.close();
                self.ui.set_menu_open(false);
            }
            return;
        }
        // The bookmarks bar's switch flips where it is and the menu stays, so the bar is seen to
        // come and go.
        if kind == MenuKind::Main && MainAction::from_id(id) == Some(MainAction::BookmarksBar) {
            self.toggle_bookmarks_bar();
            self.menu.set_checked(id, self.cfg.show_bookmarks_bar);
            return;
        }
        self.menu.close();
        self.ui.set_menu_open(false);
        match kind {
            MenuKind::Main => {
                if let Some(action) = MainAction::from_id(id) {
                    self.main_menu_picked(action);
                } else if id >= plugin_host::MENU_BASE {
                    self.plugin_menu_picked(id);
                }
            }
            MenuKind::Navigation(tab) => {
                if self.tabs.get(self.active).is_some_and(|t| t.id == tab) {
                    self.user_navigation(self.active);
                    self.with_active_view(|view| {
                        view.agent_cdp(
                            "Page.navigateToHistoryEntry",
                            serde_json::json!({"entryId": id}),
                            |result| {
                                if let Err(err) = result {
                                    log!("Could not jump to history entry: {err}");
                                }
                            },
                        );
                    });
                }
            }
            MenuKind::Tab(tab) => {
                if let Some(action) = TabAction::from_id(id) {
                    self.tab_menu_picked(tab, action);
                }
            }
            MenuKind::Group(key) => {
                if let Some(action) = GroupAction::from_id(id) {
                    self.group_menu_picked(&key, action);
                }
            }
            MenuKind::Bookmark { index, url } => {
                if let Some(action) = BookmarkAction::from_id(id) {
                    self.bookmark_menu_picked(index, url, action);
                }
            }
            MenuKind::BookmarkFolder(path) => match FolderAction::from_id(id) {
                Some(FolderAction::SortFolder) => self.sort_bookmarks(&path),
                Some(FolderAction::SortBar) => self.sort_bookmarks(""),
                None => {}
            },
            MenuKind::Address => {
                let action = match menu::AddressAction::from_id(id) {
                    Some(menu::AddressAction::Undo) => "undo",
                    Some(menu::AddressAction::Cut) => "cut",
                    Some(menu::AddressAction::Copy) => "copy",
                    Some(menu::AddressAction::Paste) => "paste",
                    Some(menu::AddressAction::SelectAll) => "select-all",
                    None => return,
                };
                self.ui.invoke_address_action(action.into());
            }
            MenuKind::PageInfo(..) => {}
            MenuKind::Passwords { tab, logins } => self.passwords_menu_picked(tab, &logins, id),
            MenuKind::Bookmarks(_) => {
                let Some(url) = usize::try_from(id)
                    .ok()
                    .and_then(|i| self.bookmarks.items().get(i))
                    .map(|b| b.url.clone())
                else {
                    return;
                };
                // A middle click or Ctrl+click opens it in a new tab, as on the bookmarks bar.
                if new_tab || platform::ctrl_down() {
                    self.handle_ui(UiEvent::OpenUrlNewTab(url, false));
                } else {
                    self.open_url(url);
                }
            }
        }
    }

    /// The ⋮ menu, hung from the button's bottom-right corner.
    fn main_menu(&mut self, x: f32, y: f32) {
        let Some(button) = self.screen_rect([x - 32.0, y - 32.0, 32.0, 32.0]) else {
            return;
        };
        // A click on ⋮ while the menu is open closes it, as in Chrome.
        let open = self.menu.is_open() && self.menu.kind == MenuKind::Main;
        if open || self.menu.press_closed_it(self.win, &MenuKind::Main, button) {
            self.menu.close();
            self.ui.set_menu_open(false);
            return;
        }
        let entries = menu::main_menu_entries(
            self.cfg.show_bookmarks_bar,
            !self.closed.is_empty(),
            self.restart_when_checked,
            self.page() == Page::Web,
        );
        let anchor = Anchor::Below {
            button,
            right_aligned: true,
        };
        let plugins = self.plugin_menu_lines();
        self.open_menu(MenuKind::Main, anchor, menu::with_plugins(entries, plugins));
    }

    fn main_menu_picked(&mut self, action: MainAction) {
        match action {
            MainAction::NewTab => self.run_shortcut(Shortcut::NewTab),
            MainAction::NewWindow => self.run_shortcut(Shortcut::NewWindow),
            MainAction::Find => self.run_shortcut(Shortcut::Find),
            MainAction::Print => self.run_shortcut(Shortcut::Print),
            MainAction::NewPrivateTab => self.run_shortcut(Shortcut::NewPrivateTab),
            MainAction::History => self.run_shortcut(Shortcut::ShowHistory),
            MainAction::Downloads => self.run_shortcut(Shortcut::ShowDownloads),
            MainAction::Bookmarks => self.run_shortcut(Shortcut::ShowBookmarks),
            // Flipped in menu_picked(), with the menu left open.
            MainAction::BookmarksBar => {}
            MainAction::ReopenClosedTab => self.run_shortcut(Shortcut::ReopenClosedTab),
            MainAction::FullScreen => self.run_shortcut(Shortcut::ToggleFullScreen),
            MainAction::DevTools => self.run_shortcut(Shortcut::ToggleDevtools),
            MainAction::ReloadTheme => self.reload_theme(),
            MainAction::Passwords => self.show_page(Page::Passwords),
            MainAction::Extensions => self.show_page(Page::Extensions),
            MainAction::Import => self.show_page(Page::Import),
            MainAction::Settings => self.show_page(Page::Settings),
            MainAction::Restart => self.restart_app(),
            MainAction::Exit => self.quit("Exit in the menu"),
        }
    }

    /// The omnibox's edit menu.
    fn address_menu(&mut self) {
        // A right click no longer takes the focus from the page (win.rs), and pasting into the
        // bar must leave the keyboard there: the window gets it back when the menu closes.
        if let Some(hwnd) = self.hwnd {
            win::focus_main_window(hwnd);
        }
        let lines = Line::flat(menu::address_menu_entries());
        let anchor = Anchor::Pointer(win::cursor_pos());
        self.open_menu(MenuKind::Address, anchor, lines);
    }

    /// Ends the event loop. The session is kept for next time unless `forget_session` is set.
    /// The reason goes to the log, so a browser that seems to have vanished can be explained.
    fn quit(&mut self, reason: &str) {
        log!("quitting: {reason}");
        self.save_all();
        if !self.flush_canvases_to_quit() {
            slint::quit_event_loop().ok();
        }
    }

    fn set_devtools_side(&mut self, dock: DevtoolsDock) {
        if self.cfg.devtools_dock == dock {
            return;
        }
        self.cfg.devtools_dock = dock;
        self.save_config();
        let settings = self.settings_data();
        self.each_ui(|ui| ui.set_settings(settings.clone()));
        self.layout_views();
    }

    fn close_devtools(&mut self) {
        self.devtools_generation += 1;
        self.devtools_view = None;
        self.devtools_creating = false;
        self.pending_devtools_url = None;
        self.ui.set_devtools_open(false);
        self.layout_views();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RendererGoneOutcome {
    UserExited,
    ReloadCrashed,
    MarkBackgroundCrashed,
}

fn unresponsive_label(url: &str, title: &str) -> String {
    let who = url_input::host_of(url)
        .filter(|h| !h.is_empty())
        .or_else(|| {
            let trimmed = title.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .unwrap_or_else(|| "This page".to_string());
    format!("Page unresponsive: {who} is not responding.")
}

#[cfg(test)]
mod unresponsive_tests {
    use super::*;

    #[test]
    fn exit_page_then_renderer_gone_stays_stopped_without_crash_mark() {
        for is_active in [true, false] {
            let mut tab = Tab::new(1, "https://example.com".into(), "Hung".into());
            tab.loading = true;
            tab.unresponsive = true;
            tab.exited_unresponsive = true;

            assert_eq!(
                tab.on_renderer_gone(is_active),
                RendererGoneOutcome::UserExited
            );
            assert!(tab.exited_unresponsive);
            assert!(!tab.crashed);
            assert!(!tab.loading);
            assert!(!tab.unresponsive);
            assert!(!tab.can_ensure_view());
        }
    }

    #[test]
    fn unexpected_renderer_gone_keeps_crash_behavior() {
        let mut active = Tab::new(1, "https://example.com".into(), "Page".into());
        assert_eq!(
            active.on_renderer_gone(true),
            RendererGoneOutcome::ReloadCrashed
        );
        assert!(!active.crashed);
        assert!(active.can_ensure_view());

        let mut background = Tab::new(2, "https://example.com".into(), "Bg".into());
        assert_eq!(
            background.on_renderer_gone(false),
            RendererGoneOutcome::MarkBackgroundCrashed
        );
        assert!(background.crashed);
        assert!(background.can_ensure_view());
    }

    #[test]
    fn clear_exited_unresponsive_reenables_view_creation() {
        let mut tab = Tab::new(1, "https://example.com".into(), "Hung".into());
        tab.exited_unresponsive = true;
        assert!(!tab.can_ensure_view());

        tab.clear_exited_unresponsive();
        assert!(!tab.exited_unresponsive);
        assert!(tab.can_ensure_view());
    }
}

#[cfg(test)]
mod mcp_dispatch_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn wait_mcp_reply_distinguishes_timeout_from_channel_closure() {
        let dispatched = AtomicBool::new(false);

        let (_tx, rx) = std::sync::mpsc::channel();
        let (reply, timed_out) = wait_mcp_reply(&rx, Duration::from_secs(0), &dispatched);
        assert!(timed_out);
        assert_eq!(reply.unwrap_err(), "Browser did not respond within 0s");

        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        let (before, timed_out) = wait_mcp_reply(&rx, Duration::from_secs(70), &dispatched);
        assert!(!timed_out);
        let before = before.unwrap_err();
        assert_eq!(
            before,
            "Browser closed the request before dispatching it to the UI thread"
        );

        dispatched.store(true, Ordering::Release);
        let (after, timed_out) = wait_mcp_reply(&rx, Duration::from_secs(70), &dispatched);
        assert!(!timed_out);
        let after = after.unwrap_err();
        assert_eq!(after, "Browser response channel closed before replying");
        assert_ne!(before, "Browser did not respond within 70s");
        assert_ne!(after, "Browser did not respond within 70s");

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(serde_json::json!({"ok": true}))).unwrap();
        let (ok, timed_out) = wait_mcp_reply(&rx, Duration::from_secs(70), &dispatched);
        assert!(!timed_out);
        assert_eq!(ok.unwrap(), serde_json::json!({"ok": true}));

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Err("Tab closed".into())).unwrap();
        let (err, timed_out) = wait_mcp_reply(&rx, Duration::from_secs(70), &dispatched);
        assert!(!timed_out);
        assert_eq!(err.unwrap_err(), "Tab closed");
    }

    #[test]
    fn mcp_cancel_handles_pre_dispatch_mid_dispatch_and_post_record_timeouts() {
        let pre = McpCancel::default();
        assert_eq!(pre.cancel(), None);
        assert!(!pre.begin_dispatch());
        assert!(!pre.record(7, 42));
        assert_eq!(pre.cancel(), None);

        let mid = McpCancel::default();
        assert!(mid.begin_dispatch());
        assert_eq!(mid.cancel(), None);
        assert!(!mid.record(7, 43));

        let post = McpCancel::default();
        assert!(post.begin_dispatch());
        assert!(post.record(7, 44));
        assert_eq!(post.cancel(), Some((7, 44)));
        assert_eq!(post.cancel(), None);
    }

    #[test]
    fn cleanup_ops_are_not_skipped_or_cancelled_after_timeout() {
        let cmd = |op| {
            mcp::Call::Agent(mcp::agent::Command {
                who: mcp::agent::Identity::new("s1", "Agent", ""),
                tab: Some(7),
                generation: Some(1),
                op,
                include_notices: false,
            })
        };
        for op in [
            mcp::agent::Op::End,
            mcp::agent::Op::Close,
            mcp::agent::Op::PdfDetach("pdf-1".into()),
            mcp::agent::Op::DragEnd("test".to_owned(), Some((1.0, 2.0))),
            mcp::agent::Op::Cdp(
                "Input.dispatchKeyEvent".into(),
                serde_json::json!({"type": "keyUp"}),
            ),
        ] {
            let call = cmd(op);
            assert!(
                call_runs_after_timeout(&call),
                "expected timeout exemption for {call:?}"
            );
            assert!(mcp_cancel_for(&call).is_none());
        }
        for op in [
            mcp::agent::Op::CanvasRead("1".into()),
            mcp::agent::Op::Begin("click".into()),
            mcp::agent::Op::Cdp(
                "Input.dispatchKeyEvent".into(),
                serde_json::json!({"type": "keyDown"}),
            ),
        ] {
            let call = cmd(op);
            assert!(!call_runs_after_timeout(&call));
            let cancel = mcp_cancel_for(&call).expect("non-exempt op must be cancellable");
            assert_eq!(cancel.cancel(), None);
            assert!(!cancel.begin_dispatch());
        }
    }
}
