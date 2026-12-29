//! Native window glue between the Slint window and CEF child browser windows.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use cef::BrowserHost;
#[cfg(windows)]
use cef::ImplBrowserHost;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Cross-platform pixel rectangle used for positioning CEF child views and dialogs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageVisibility {
    Shown,
    /// Keep drawing behind temporary overlays or during an agent command.
    Covered,
    Background,
}

impl Bounds {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn to_cef_rect(self) -> cef::Rect {
        cef::Rect {
            x: self.left,
            y: self.top,
            width: self.width().max(1),
            height: self.height().max(1),
        }
    }
}

/// Platform-native top-level window handle passed to CEF and OS helpers.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct NativeWindow(pub cef::sys::cef_window_handle_t);

impl NativeWindow {
    pub fn as_cef_handle(self) -> cef::sys::cef_window_handle_t {
        self.0
    }

    #[cfg(windows)]
    pub fn as_hwnd(self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(self.0 .0.cast())
    }

    #[cfg(windows)]
    pub fn from_hwnd(hwnd: windows::Win32::Foundation::HWND) -> Self {
        Self(cef::sys::HWND(hwnd.0.cast()))
    }
}

/// Read the Windows animation preference once at startup.
#[cfg(windows)]
pub fn reduced_motion() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut enabled = windows::core::BOOL::default();
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the supplied pointer.
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut enabled).cast()),
            Default::default(),
        )
    }
    .is_ok()
        && !enabled.as_bool()
}

#[cfg(unix)]
pub fn reduced_motion() -> bool {
    unsafe extern "C" {
        fn tachyon_reduced_motion() -> bool;
    }
    // Called on the UI thread after the native backend starts.
    unsafe { tachyon_reduced_motion() }
}

impl PartialEq for NativeWindow {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(windows)]
        {
            self.0 .0 == other.0 .0
        }
        #[cfg(unix)]
        {
            self.0 == other.0
        }
    }
}

/// Subtract `cover` from `rect`, appending the up to 4 non-overlapping uncovered strips.
#[cfg(any(windows, test))]
fn subtract_bounds(rect: Bounds, cover: Bounds, out: &mut Vec<Bounds>) {
    let ix0 = rect.left.max(cover.left);
    let iy0 = rect.top.max(cover.top);
    let ix1 = rect.right.min(cover.right);
    let iy1 = rect.bottom.min(cover.bottom);
    if ix0 >= ix1 || iy0 >= iy1 {
        out.push(rect);
        return;
    }
    if rect.top < iy0 {
        out.push(Bounds {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: iy0,
        });
    }
    if iy1 < rect.bottom {
        out.push(Bounds {
            left: rect.left,
            top: iy1,
            right: rect.right,
            bottom: rect.bottom,
        });
    }
    if rect.left < ix0 {
        out.push(Bounds {
            left: rect.left,
            top: iy0,
            right: ix0,
            bottom: iy1,
        });
    }
    if ix1 < rect.right {
        out.push(Bounds {
            left: ix1,
            top: iy0,
            right: rect.right,
            bottom: iy1,
        });
    }
}

/// Whether `target` is completely covered by the union of `covers`. Takes no more covers than
/// it needs to tell.
#[cfg(any(windows, test))]
fn is_rect_covered(target: Bounds, covers: impl IntoIterator<Item = Bounds>) -> bool {
    if target.width() <= 0 || target.height() <= 0 {
        return false;
    }
    let mut uncovered = vec![target];
    let mut next = Vec::new();
    for cover in covers {
        if cover.width() <= 0 || cover.height() <= 0 {
            continue;
        }
        next.clear();
        for piece in &uncovered {
            subtract_bounds(*piece, cover, &mut next);
        }
        if next.is_empty() {
            return true;
        }
        if next.len() > 32 {
            // Avoid pathological fragmentation from many tiny overlapping windows.
            return false;
        }
        std::mem::swap(&mut uncovered, &mut next);
    }
    false
}

thread_local! {
    static ACTIVE_HOSTS: RefCell<Vec<(NativeWindow, BrowserHost)>> = const { RefCell::new(Vec::new()) };
    /// Whether the last mouse press in a web page asks for a background tab (middle, or left with
    /// Ctrl), and when it happened.
    static PAGE_PRESS: Cell<Option<(bool, Instant)>> = const { Cell::new(None) };
}

pub fn set_active_host(win: NativeWindow, host: Option<BrowserHost>) {
    ACTIVE_HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        hosts.retain(|(owner, _)| *owner != win);
        if let Some(host) = host {
            hosts.push((win, host));
        }
    });
}

/// Whether a window the page asks for now comes from a middle or Ctrl click: the last press in a
/// page was one, moments ago.
pub fn page_background_click() -> bool {
    PAGE_PRESS
        .get()
        .is_some_and(|(background, at)| background && at.elapsed() < Duration::from_secs(2))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::GetUpdateRect;
    use windows::Win32::System::Threading::{
        CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
        TIMER_ALL_ACCESS,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetCapture, GetFocus, GetKeyState, GetKeyboardState, SetFocus,
        SetKeyboardState, VK_CAPITAL, VK_CONTROL, VK_MENU, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorInfo, GetWindowLongPtrW, IsChild, IsWindowVisible, LoadImageW,
        MsgWaitForMultipleObjectsEx, SendMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        CURSORINFO, CURSOR_SHOWING, GWL_STYLE, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE,
        LR_SHARED, MINMAXINFO, MSG, MWMO_INPUTAVAILABLE, NCCALCSIZE_PARAMS, QS_ALLINPUT,
        QS_MOUSEMOVE, QUEUE_STATUS_FLAGS, SC_KEYMENU, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNA, WA_INACTIVE, WM_ACTIVATE, WM_APPCOMMAND,
        WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP,
        WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOVE, WM_MOVING,
        WM_NCCALCSIZE, WM_NCHITTEST, WM_NCMOUSEMOVE, WM_PAINT, WM_PARENTNOTIFY, WM_RBUTTONDOWN,
        WM_SETFOCUS, WM_SETICON, WM_SHOWWINDOW, WM_SIZE, WM_SYSCOMMAND, WM_XBUTTONDOWN,
        WS_CLIPCHILDREN, WS_MAXIMIZE, WS_MINIMIZE, WS_THICKFRAME,
    };

    use crate::logging::{log, trace};
    use slint::wgpu_30::{wgpu, WGPUConfiguration};

    thread_local! {
        /// For each browser window, the web page window that had keyboard focus when it was
        /// deactivated.
        static PAGE_FOCUS: RefCell<Vec<(HWND, HWND)>> = const { RefCell::new(Vec::new()) };
        /// Owner for the windows Slint creates (dialogs); see `own_later_windows`.
        static DIALOG_OWNER: Cell<Option<HWND>> = const { Cell::new(None) };
        /// Only modal dialogs inherit the current browser window as owner.
        static MAKING_UNOWNED: Cell<bool> = const { Cell::new(false) };
        static MAKING_MENU: Cell<Option<MenuMaking>> = const { Cell::new(None) };
        /// A notice window is being made; see `make_notice`.
        static MAKING_NOTICE: Cell<bool> = const { Cell::new(false) };
        /// Watches Tachyon Desk's PC notice come and go while agents' notices are open.
        static DESK_NOTICE_HOOK: Cell<Option<windows::Win32::UI::Accessibility::HWINEVENTHOOK>> =
            const { Cell::new(None) };
        /// True when Slint fell back to its software renderer (which needs explicit full repaints).
        static SOFTWARE_RENDERER: Cell<bool> = const { Cell::new(false) };
        /// When the last mouse move with no button down went to a window, until the next may follow.
        static LAST_HOVER: Cell<Option<Instant>> = const { Cell::new(None) };
        /// Last power throttling state applied to this process, to avoid redundant syscalls.
        static POWER_THROTTLED: Cell<Option<bool>> = const { Cell::new(None) };
        /// The power throttling failure last logged. Each request tries again, but only a new
        /// failure is worth another line.
        static POWER_FAILURE: Cell<Option<(bool, windows::core::HRESULT)>> =
            const { Cell::new(None) };
        /// WinEvent hook handles installed for event-driven occlusion detection.
        static OCCLUSION_HOOKS: RefCell<Vec<windows::Win32::UI::Accessibility::HWINEVENTHOOK>> =
            const { RefCell::new(Vec::new()) };
    }

    pub fn is_software_renderer() -> bool {
        SOFTWARE_RENDERER.get()
    }

    /// A menu window being made: the color of its border, and whether it takes the focus.
    #[derive(Clone, Copy)]
    struct MenuMaking {
        border: (u8, u8, u8),
        takes_focus: bool,
    }

    /// The interface's device. wgpu reserves one shader-visible heap for a million texture and
    /// buffer views by default, about 90 MB of this process's memory; a frame of tabs, icons and
    /// the vortex binds two per image it draws, so 65,536 leaves room for 30,000 images in flight.
    pub fn ui_device(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
        wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_non_sampler_bindings: 1 << 16,
                ..wgpu::Limits::default().using_resolution(adapter.limits())
            },
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }
    }

    /// Share one Direct3D device across browser windows, menus and dialogs. Ask for the
    /// device before selecting Slint's backend so a failed driver can fall back cleanly.
    fn gpu() -> Result<WGPUConfiguration, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = spin_on::spin_on(instance.request_adapter(&Default::default()))
            .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err("only a software adapter was found".into());
        }
        let (device, queue) = spin_on::spin_on(adapter.request_device(&ui_device(&adapter)))
            .map_err(|e| e.to_string())?;
        log!("UI renderer: Direct3D 12 on {}", info.name);
        Ok(WGPUConfiguration::Manual {
            instance,
            adapter,
            device,
            queue,
        })
    }

    /// What Tachyon changes in winit's event loop.
    struct EventLoopHooks {
        /// Merges mouse moves between frames; made with the first move.
        rest: Option<HoverRest>,
    }

    impl slint::winit_030::CustomApplicationHandler for EventLoopHooks {
        /// Winit asks Windows for a raw copy of every mouse and keyboard report on top of the
        /// normal messages, and each copy costs a turn of the event loop. Nothing here reads them.
        fn resumed(
            &mut self,
            event_loop: &slint::winit_030::winit::event_loop::ActiveEventLoop,
        ) -> slint::winit_030::EventResult {
            event_loop
                .listen_device_events(slint::winit_030::winit::event_loop::DeviceEvents::Never);
            slint::winit_030::EventResult::Propagate
        }

        fn new_events(
            &mut self,
            _event_loop: &slint::winit_030::winit::event_loop::ActiveEventLoop,
            _cause: slint::winit_030::winit::event::StartCause,
        ) -> slint::winit_030::EventResult {
            if let Some(moved) = LAST_HOVER.get() {
                let rest = self
                    .rest
                    .get_or_insert_with(|| HoverRest::new(hover_gap(fastest_monitor_hz())));
                match rest.gap.checked_sub(moved.elapsed()) {
                    Some(left) => rest.wait(left),
                    None => LAST_HOVER.set(None),
                }
            }
            slint::winit_030::EventResult::Propagate
        }
    }

    /// The least time between two mouse moves with no button down. A mouse reports 1,000 times a
    /// second or more, each report costs the event loop, Chromium and the page work, and a page
    /// shows at most one position a frame. Two a frame keep the shown position fresh; slow monitors
    /// still get 250 a second.
    fn hover_gap(monitor_hz: u32) -> Duration {
        let hz = if monitor_hz > 1 { monitor_hz } else { 240 };
        Duration::from_secs_f64(0.5 / f64::from(hz)).min(Duration::from_millis(4))
    }

    /// Notes when a mouse move with no button down goes to a window. Drags and drawing keep every
    /// position the mouse reports.
    fn note_hover(message: *const std::ffi::c_void) -> bool {
        // MK_LBUTTON, MK_RBUTTON, MK_MBUTTON, MK_XBUTTON1 and MK_XBUTTON2.
        const BUTTONS: usize = 0x73;
        let message = unsafe { &*message.cast::<MSG>() };
        match message.message {
            WM_MOUSEMOVE if message.wParam.0 & BUTTONS != 0 => LAST_HOVER.set(None),
            WM_MOUSEMOVE | WM_NCMOUSEMOVE => LAST_HOVER.set(Some(Instant::now())),
            _ => {}
        }
        false
    }

    /// Lets the event loop rest between two mouse moves. Windows merges the moves nobody has asked
    /// for yet into one with the newest position, so none gets lost.
    struct HoverRest {
        gap: Duration,
        /// None before Windows 10 1803, whose timers are too coarse for this.
        timer: Option<HANDLE>,
    }

    impl HoverRest {
        fn new(gap: Duration) -> Self {
            let timer = unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
            };
            Self {
                gap,
                timer: timer
                    .inspect_err(|e| log!("mouse moves are not merged: {e}"))
                    .ok(),
            }
        }

        /// Waits for `left`, until the next timer of the interface, or until anything but a mouse
        /// move comes in, whichever is first.
        fn wait(&self, left: Duration) {
            let left = slint::platform::duration_until_next_timer_update()
                .map_or(left, |timer| timer.min(left));
            let Some(timer) = self.timer.filter(|_| !left.is_zero() && !mouse_taken()) else {
                return;
            };
            // Negative means from now, in steps of 100 ns.
            let due = -(left.as_nanos() as i64 / 100).max(1);
            unsafe {
                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                    // The timer ends it; the 20 ms are for a timer that fails.
                    MsgWaitForMultipleObjectsEx(
                        Some(&[timer]),
                        20,
                        QUEUE_STATUS_FLAGS(QS_ALLINPUT.0 & !QS_MOUSEMOVE.0),
                        MWMO_INPUTAVAILABLE,
                    );
                }
            }
        }
    }

    /// Whether a drag has the mouse, or a page has hidden the pointer, as games that lock it do.
    fn mouse_taken() -> bool {
        let mut cursor = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            !GetCapture().is_invalid()
                || GetCursorInfo(&mut cursor).is_ok()
                    && (cursor.flags != CURSOR_SHOWING || cursor.hCursor.is_invalid())
        }
    }

    /// Picks Slint's winit backend with a hook that lets `own_later_windows` hand windows their owner.
    pub fn select_backend(
        disable_gpu: bool,
        merge_mouse_moves: bool,
    ) -> Result<Option<WGPUConfiguration>, slint::PlatformError> {
        use slint::winit_030::winit::platform::windows::{
            EventLoopBuilderExtWindows, WindowAttributesExtWindows,
        };
        let selector = slint::BackendSelector::new();
        let graphics = if disable_gpu {
            log!("UI renderer: software (GPU disabled in settings)");
            None
        } else {
            gpu()
                .inspect_err(|e| log!("Direct3D 12 unavailable, using software rendering: {e}"))
                .ok()
        };
        SOFTWARE_RENDERER.set(graphics.is_none());
        let selector = match &graphics {
            Some(config) => selector
                .renderer_name("femtovg-wgpu".into())
                .require_wgpu_30(config.clone()),
            None => selector.renderer_name("software".into()),
        };
        let mut event_loop = slint::winit_030::winit::event_loop::EventLoop::with_user_event();
        if merge_mouse_moves {
            event_loop.with_msg_hook(note_hover);
        }
        selector
            .with_winit_event_loop_builder(event_loop)
            .with_winit_custom_application_handler(EventLoopHooks { rest: None })
            .with_winit_window_attributes_hook(|attributes| {
                if MAKING_UNOWNED.get() {
                    return attributes;
                }
                if MAKING_NOTICE.get() {
                    return attributes
                        .with_resizable(false)
                        .with_skip_taskbar(true)
                        .with_active(false);
                }
                let attributes = match MAKING_MENU.get() {
                    Some(menu) => {
                        menu_attributes(attributes, menu.border).with_active(menu.takes_focus)
                    }
                    None => attributes,
                };
                match DIALOG_OWNER.get() {
                    Some(owner) => attributes.with_owner_window(owner.0 as isize),
                    None => attributes,
                }
            })
            .select()?;
        Ok(graphics)
    }

    /// Makes every window Slint creates from now on owned by `owner`, as a modal dialog is: above it,
    /// no taskbar button of its own, and minimized with it. Winit only does this for a window created
    /// owned; given an owner afterwards, it puts WS_EX_APPWINDOW back each time the window is shown.
    /// It is set ahead rather than around `show()` because Slint creates the window later, on the
    /// event loop.
    pub fn own_later_windows(owner: NativeWindow) {
        DIALOG_OWNER.set(Some(owner.as_hwnd()));
    }

    /// The owner `own_later_windows` set, if any.
    pub fn dialog_owner() -> Option<NativeWindow> {
        DIALOG_OWNER.get().map(NativeWindow::from_hwnd)
    }

    /// Makes another browser window with `make` (its `AppWindow::new()`), belonging to no other
    /// window: it gets a taskbar button of its own and stays open when the window it came from
    /// closes. Slint settles a window's owner when the window is made, not when it is first shown.
    pub fn make_unowned<T>(make: impl FnOnce() -> T) -> T {
        MAKING_UNOWNED.set(true);
        let made = make();
        MAKING_UNOWNED.set(false);
        made
    }

    /// Makes a menu window with `make`: owned like a dialog, and on Windows 11 with the frame Windows
    /// draws round its own menus, its border in `border`. Unless it `takes_focus`, showing it leaves
    /// the focus where it is (a folder's menu beside the first; see `never_activate`).
    pub fn make_menu<T>(border: (u8, u8, u8), takes_focus: bool, make: impl FnOnce() -> T) -> T {
        MAKING_MENU.set(Some(MenuMaking {
            border,
            takes_focus,
        }));
        let made = make();
        MAKING_MENU.set(None);
        made
    }

    /// Makes a notice window with `make`, for the user to answer while they work in another app: owned
    /// by no browser window, so it shows while they are minimized, with no taskbar button, and
    /// shown without taking the focus. `quiet_notice` finishes it once it exists and
    /// `shape_notice` gives it its outline, as Tachyon Desk cuts its own.
    pub fn make_notice<T>(make: impl FnOnce() -> T) -> T {
        MAKING_NOTICE.set(true);
        let made = make();
        MAKING_NOTICE.set(false);
        made
    }

    /// Cuts `win` to the union of `cards`, rounded rectangles in window pixels with corners of
    /// `radius`, so the screen shows between and beside them.
    pub fn shape_notice(win: NativeWindow, cards: &[Bounds], radius: i32) {
        use windows::Win32::Graphics::Gdi::{
            CombineRgn, CreateRoundRectRgn, DeleteObject, SetWindowRgn, RGN_OR,
        };
        let round = |b: &Bounds| unsafe {
            CreateRoundRectRgn(
                b.left,
                b.top,
                b.right + 1,
                b.bottom + 1,
                radius * 2,
                radius * 2,
            )
        };
        let Some((first, rest)) = cards.split_first() else {
            return;
        };
        let shape = round(first);
        for card in rest {
            let next = round(card);
            unsafe {
                let _ = CombineRgn(Some(shape), Some(shape), Some(next), RGN_OR);
                let _ = DeleteObject(next.into());
            }
        }
        // The window owns the region once it is set, and frees it with the next one.
        if unsafe { SetWindowRgn(win.as_hwnd(), Some(shape), true) } == 0 {
            unsafe {
                let _ = DeleteObject(shape.into());
            }
        }
    }

    /// The title of Tachyon Desk's PC notice (`PcPanel` in tools/desk/PcPanel.cs).
    const DESK_NOTICE: &str = "Tachyon PC access";

    fn is_desk_notice(hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
        let mut title = [0u16; 32];
        let len = unsafe { GetWindowTextW(hwnd, &mut title) };
        usize::try_from(len)
            .is_ok_and(|len| title[..len].iter().copied().eq(DESK_NOTICE.encode_utf16()))
    }

    /// Tachyon Desk's PC notice and where it is, while it shows.
    pub fn desk_notice() -> Option<(NativeWindow, Bounds)> {
        use windows::core::BOOL;
        use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowRect};
        unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
            if unsafe { IsWindowVisible(hwnd) }.as_bool() && is_desk_notice(hwnd) {
                unsafe { *(found.0 as *mut Option<HWND>) = Some(hwnd) };
                return false.into();
            }
            true.into()
        }
        let mut found: Option<HWND> = None;
        unsafe {
            let _ = EnumWindows(Some(visit), LPARAM(&mut found as *mut _ as isize));
        }
        let hwnd = found?;
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
        Some((
            NativeWindow::from_hwnd(hwnd),
            Bounds {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
        ))
    }

    /// Puts `win` just below `above` among the windows on top, so it can never cover it.
    pub fn keep_below(win: NativeWindow, above: NativeWindow) {
        let _ = unsafe {
            SetWindowPos(
                win.as_hwnd(),
                Some(above.as_hwnd()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }

    unsafe extern "system" fn desk_notice_event(
        _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        // OBJID_WINDOW and the window itself, not one of its parts.
        if id_object == 0 && id_child == 0 && is_desk_notice(hwnd) {
            crate::app::post(crate::app::Event::Ui(
                crate::app::ANY_WINDOW,
                crate::app::UiEvent::PlaceApprovals,
            ));
        }
    }

    /// While `watch`, hears Tachyon Desk's PC notice show or hide, so agents' notices move clear
    /// of it. Windows of other apps showing wake only the check of their title.
    pub fn watch_desk_notice(watch: bool) {
        use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
        use windows::Win32::UI::WindowsAndMessaging::{
            EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
        };
        match (watch, DESK_NOTICE_HOOK.get()) {
            (true, None) => {
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_SHOW,
                        EVENT_OBJECT_HIDE,
                        None,
                        Some(desk_notice_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                if !hook.is_invalid() {
                    DESK_NOTICE_HOOK.set(Some(hook));
                }
            }
            (false, Some(hook)) => {
                DESK_NOTICE_HOOK.set(None);
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
            _ => {}
        }
    }

    /// Keeps a notice out of Alt+Tab, and a click on it from taking the focus from the user's app.
    pub fn quiet_notice(win: NativeWindow) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        let hwnd = win.as_hwnd();
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let quiet = (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize;
            if style & quiet != quiet {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | quiet);
            }
        }
        never_activate(win);
    }

    /// Keep wheel and mouse input on the underlying Chromium child, even across threads.
    /// Winit's hit-test setter replaces the extended styles added by quiet_notice.
    pub fn pass_through(win: NativeWindow) {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetLayeredWindowAttributes, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED, WS_EX_TRANSPARENT,
        };
        let hwnd = win.as_hwnd();
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let transparent = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | transparent);
            if let Err(e) = SetLayeredWindowAttributes(hwnd, Default::default(), 255, LWA_ALPHA) {
                log!("Cannot make browser popup transparent to clicks: {e}");
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
            }
        }
    }

    /// Where notices go, as Tachyon Desk puts its own: the primary monitor's work area, in screen
    /// pixels, and that monitor's scale. `_fallback` is the scale on systems that cannot tell.
    pub fn notice_area(_fallback: f32) -> (Bounds, f32) {
        use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
        use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) }.is_err() {
            dpi = 96;
        }
        (monitor_work_area(monitor), dpi.max(96) as f32 / 96.0)
    }

    /// Keeps a click from activating `hwnd`: a folder's menu beside the first one, which keeps the
    /// focus (and with it the keyboard, and the click elsewhere that closes them all).
    pub fn never_activate(win: NativeWindow) {
        unsafe {
            let _ = SetWindowSubclass(win.as_hwnd(), Some(never_activate_proc), 2, 0);
        }
    }

    unsafe extern "system" fn never_activate_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        use windows::Win32::UI::WindowsAndMessaging::{MA_NOACTIVATE, WM_MOUSEACTIVATE};
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// The window the user is in now, of any app.
    pub fn foreground_window() -> NativeWindow {
        NativeWindow::from_hwnd(unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow()
        })
    }

    /// Round corners, a hairline border and a drop shadow. The shadow comes with the one pixel of
    /// frame winit leaves above an undecorated window when asked for one, which the border covers.
    fn menu_attributes(
        attributes: slint::winit_030::winit::window::WindowAttributes,
        (r, g, b): (u8, u8, u8),
    ) -> slint::winit_030::winit::window::WindowAttributes {
        use slint::winit_030::winit::platform::windows::{
            Color, CornerPreference, WindowAttributesExtWindows,
        };
        attributes
            .with_resizable(false)
            .with_skip_taskbar(true)
            .with_undecorated_shadow(true)
            .with_corner_preference(CornerPreference::Round)
            .with_border_color(Some(Color::from_rgb(r, g, b)))
    }

    /// Sets a menu window's border color again, after a theme change.
    pub fn set_menu_border(window: &slint::Window, (r, g, b): (u8, u8, u8)) {
        use slint::winit_030::winit::platform::windows::{Color, WindowExtWindows};
        use slint::winit_030::WinitWindowAccessor;
        window.with_winit_window(|w| w.set_border_color(Some(Color::from_rgb(r, g, b))));
    }

    /// Whether Windows draws the frame `make_menu` asks for: Windows 11 and later.
    pub fn draws_menu_frame() -> bool {
        static WINDOWS_11: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *WINDOWS_11
            .get_or_init(|| crate::platform::os_build().is_some_and(crate::platform::is_windows_11))
    }

    /// The part of `monitor` windows may use (the taskbar left out).
    fn monitor_work_area(monitor: windows::Win32::Graphics::Gdi::HMONITOR) -> Bounds {
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let _ = GetMonitorInfoW(monitor, &mut info);
        }
        let RECT {
            left,
            top,
            right,
            bottom,
        } = info.rcWork;
        Bounds {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The part of the screen windows may use on the monitor nearest `pt`.
    pub fn work_area_at(pt: (i32, i32)) -> Bounds {
        use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
        monitor_work_area(unsafe {
            MonitorFromPoint(POINT { x: pt.0, y: pt.1 }, MONITOR_DEFAULTTONEAREST)
        })
    }

    /// Drops what this module remembers about a browser window that is closing.
    pub fn forget_window(win: NativeWindow) {
        crate::app::tab_drag::cancel(win);
        set_active_host(win, None);
        let hwnd = win.as_hwnd();
        PAGE_FOCUS.with(|f| f.borrow_mut().retain(|(h, _)| *h != hwnd));
        if DIALOG_OWNER.get() == Some(hwnd) {
            DIALOG_OWNER.set(None);
        }
    }

    fn page_focus(hwnd: HWND) -> HWND {
        PAGE_FOCUS.with(|f| {
            f.borrow()
                .iter()
                .find(|(h, _)| *h == hwnd)
                .map_or(HWND::default(), |(_, page)| *page)
        })
    }

    fn set_page_focus(hwnd: HWND, page: HWND) {
        PAGE_FOCUS.with(|f| {
            let mut f = f.borrow_mut();
            f.retain(|(h, _)| *h != hwnd);
            if !page.is_invalid() {
                f.push((hwnd, page));
            }
        });
    }

    pub fn window_of(window: &slint::Window) -> Option<NativeWindow> {
        let handle = window.window_handle();
        match handle.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(NativeWindow(cef::sys::HWND(h.hwnd.get() as *mut _))),
            _ => None,
        }
    }

    /// Takes up a browser window Slint has made. Its top edge resizes it in the gap of `top_edge`
    /// logical pixels above the tabs, and only its top pixel over the `caption_buttons` (as wide).
    pub fn prepare_main_window(win: NativeWindow, top_edge: f32, caption_buttons: f32) {
        let hwnd = win.as_hwnd();
        let caption = Caption {
            top_edge,
            buttons: caption_buttons,
        };
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            if style & WS_CLIPCHILDREN.0 as isize == 0 {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize);
            }
            let _ = SetWindowSubclass(hwnd, Some(subclass_proc), 1, caption.pack());
            add_resize_border(hwnd);
        }
        set_window_icon(hwnd);
    }

    /// What the top edge of a browser window leaves to the tab strip, logical pixels: it resizes
    /// the window only in the gap `top_edge` tall above the tabs, and over the caption buttons
    /// (`buttons` wide, at the right) only in its top pixel, as above Windows' own.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Caption {
        top_edge: f32,
        buttons: f32,
    }

    impl Caption {
        /// Packed in whole pixels into the subclass's data, for `subclass_proc` to have it back.
        fn pack(self) -> usize {
            let px = |len: f32| len.round().clamp(0.0, u16::MAX as f32) as usize;
            (px(self.top_edge) << 16) | px(self.buttons)
        }

        fn unpack(data: usize) -> Self {
            Self {
                top_edge: ((data >> 16) & 0xFFFF) as f32,
                buttons: (data & 0xFFFF) as f32,
            }
        }
    }

    /// The resize border a browser window keeps outside its contents at `dpi`: its width on the
    /// left and right, and its height at the bottom. The same as Windows gives its own windows,
    /// nearly all of it invisible, and like Chrome none at the top, where the tabs reach the edge.
    fn resize_border(dpi: u32) -> (i32, i32) {
        use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
        use windows::Win32::UI::WindowsAndMessaging::{
            SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYSIZEFRAME,
        };
        unsafe {
            let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            (
                GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding,
                GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding,
            )
        }
    }

    /// Whether the window has its resize border now: it can be resized, and is neither maximized
    /// nor minimized. Full screen, winit takes the sizing frame away.
    fn has_resize_border(hwnd: HWND) -> bool {
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        style & WS_THICKFRAME.0 != 0 && style & (WS_MAXIMIZE.0 | WS_MINIMIZE.0) == 0
    }

    /// winit sizes and places a window without decorations as though it had no border, so it made
    /// this one the size asked for its contents. Grow it by the resize border around them, so they
    /// keep their place and size; maximized or minimized, it gets the border where it is restored.
    fn add_resize_border(hwnd: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowPlacement, GetWindowRect, SetWindowPlacement, WINDOWPLACEMENT,
        };
        let (side, bottom) = resize_border(unsafe { GetDpiForWindow(hwnd) });
        let grow = |r: &mut RECT| {
            r.left -= side;
            r.right += side;
            r.bottom += bottom;
        };
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        if has_resize_border(hwnd) {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
                grow(&mut r);
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    )
                };
                return;
            }
        } else if style & WS_THICKFRAME.0 != 0 {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
                grow(&mut placement.rcNormalPosition);
                // As it is: still maximized or minimized, and not brought to the front.
                placement.showCmd = if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                    SW_SHOWNA.0 as u32
                } else {
                    SW_HIDE.0 as u32
                };
                if let Err(e) = unsafe { SetWindowPlacement(hwnd, &placement) } {
                    log!("cannot give the restored window its resize border: {e}");
                }
            }
        }
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        };
    }

    /// The edge of a browser window under the pointer at `lparam` (screen pixels), as a hit-test
    /// code, when it is one to resize the window by.
    fn resize_edge(hwnd: HWND, lparam: LPARAM, caption: Caption) -> Option<u32> {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        if !has_resize_border(hwnd) {
            return None;
        }
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
        edge_at((x, y), r, unsafe { GetDpiForWindow(hwnd) }, caption)
    }

    /// The edge at `pt` of a window that covers `r` at `dpi`, as a hit-test code, when it is one
    /// to resize the window by: the resize border round the contents, and along their top the
    /// strip `caption` leaves.
    fn edge_at((x, y): (i32, i32), r: RECT, dpi: u32, caption: Caption) -> Option<u32> {
        use windows::Win32::UI::WindowsAndMessaging::{
            HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
        };
        let px = |len: f32| (len * dpi as f32 / 96.0).round() as i32;
        let (side, bottom) = resize_border(dpi);
        let top = if x >= r.right - side - px(caption.buttons) {
            1
        } else {
            px(caption.top_edge).max(1)
        };
        // Near a corner, an edge resizes both ways, over as long a stretch as Chrome's.
        let corner = px(16.0).max(side);
        let near_left = x < r.left + corner;
        let near_right = x >= r.right - corner;
        let near_top = y < r.top + corner;
        let near_bottom = y >= r.bottom - corner;
        Some(if y < r.top + top {
            if near_left {
                HTTOPLEFT
            } else if near_right {
                HTTOPRIGHT
            } else {
                HTTOP
            }
        } else if y >= r.bottom - bottom {
            if near_left {
                HTBOTTOMLEFT
            } else if near_right {
                HTBOTTOMRIGHT
            } else {
                HTBOTTOM
            }
        } else if x < r.left + side {
            if near_top {
                HTTOPLEFT
            } else if near_bottom {
                HTBOTTOMLEFT
            } else {
                HTLEFT
            }
        } else if x >= r.right - side {
            if near_top {
                HTTOPRIGHT
            } else if near_bottom {
                HTBOTTOMRIGHT
            } else {
                HTRIGHT
            }
        } else {
            return None;
        })
    }

    pub fn reparent_child(
        child: cef::sys::cef_window_handle_t,
        parent: NativeWindow,
    ) -> Result<(), String> {
        use windows::Win32::UI::WindowsAndMessaging::{GetParent, SetParent};
        let child = HWND(child.0.cast());
        let target = parent.as_hwnd();
        unsafe {
            if GetParent(child).map_err(|e| e.to_string())? != target {
                SetParent(child, Some(target)).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn destroy_browser_child(child: cef::sys::cef_window_handle_t) {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, WS_CHILD};
        let hwnd = HWND(child.0.cast());
        unsafe {
            if !hwnd.0.is_null() && GetWindowLongPtrW(hwnd, GWL_STYLE) & WS_CHILD.0 as isize != 0 {
                if let Err(e) = DestroyWindow(hwnd) {
                    crate::logging::log!("CEF child window did not close: {e}");
                }
            }
        }
    }

    pub fn position_child_window(
        child: cef::sys::cef_window_handle_t,
        bounds: Bounds,
        visibility: PageVisibility,
    ) {
        if child.0.is_null() {
            return;
        }
        let hwnd = HWND(child.0.cast());
        unsafe {
            // Alloy wraps the Chromium widget in a CefBrowserWindow. Hiding
            // or shrinking only the wrapper leaves requestAnimationFrame
            // running in the inner widget. Keep both windows at page size.
            // This wrapper has one direct child. Chromium varies the
            // Chrome_WidgetWin class suffix between builds.
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindow, GW_CHILD, SWP_HIDEWINDOW, SWP_SHOWWINDOW,
            };
            let widget = GetWindow(hwnd, GW_CHILD);
            if visibility == PageVisibility::Shown {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    bounds.left,
                    bounds.top,
                    bounds.width().max(1),
                    bounds.height().max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                if let Ok(widget) = widget {
                    let _ = ShowWindow(widget, SW_SHOWNA);
                }
            } else {
                // ShowWindow can skip the position-change notification when
                // the wrapper is already hidden. Chromium needs it on both
                // edges of an agent command, without showing the wrapper.
                match widget {
                    Ok(widget) => {
                        let flag = if visibility == PageVisibility::Covered {
                            SWP_SHOWWINDOW
                        } else {
                            SWP_HIDEWINDOW
                        };
                        if let Err(e) = SetWindowPos(
                            widget,
                            None,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | flag,
                        ) {
                            log!("Cannot update Chromium page visibility: {e}");
                        }
                    }
                    Err(_) => log!("Chromium page has no child widget to update"),
                }
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    fn set_window_icon(hwnd: HWND) {
        const ICON_RESOURCE: PCWSTR = PCWSTR(std::ptr::without_provenance(1));
        unsafe {
            let hinstance = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
                .map(|h| h.into())
                .unwrap_or_default();
            for (which, size) in [(ICON_BIG, 32), (ICON_SMALL, 16)] {
                if let Ok(icon) = LoadImageW(
                    Some(hinstance),
                    ICON_RESOURCE,
                    IMAGE_ICON,
                    size,
                    size,
                    LR_DEFAULTSIZE | LR_SHARED,
                ) {
                    SendMessageW(
                        hwnd,
                        WM_SETICON,
                        Some(WPARAM(which as usize)),
                        Some(LPARAM(icon.0 as isize)),
                    );
                }
            }
        }
    }

    pub fn repaint_all(win: NativeWindow) {
        use windows::Win32::Graphics::Gdi::{
            RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
        };
        unsafe {
            let _ = RedrawWindow(
                Some(win.as_hwnd()),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        data: usize,
    ) -> LRESULT {
        // The messages behind a window that vanishes, won't come up, or loses its focus.
        let name = match msg {
            WM_ACTIVATE => "WM_ACTIVATE",
            WM_SETFOCUS => "WM_SETFOCUS",
            WM_KILLFOCUS => "WM_KILLFOCUS",
            WM_SHOWWINDOW => "WM_SHOWWINDOW",
            WM_SIZE => "WM_SIZE",
            WM_SYSCOMMAND => "WM_SYSCOMMAND",
            _ => "",
        };
        if !name.is_empty() {
            trace!("{name} wparam={:#x} lparam={:#x}", wparam.0, lparam.0);
        }
        // winit stamps a button press with the last position a WM_MOUSEMOVE gave it, but while a
        // native menu is open the moves go to the menu. The click that closes a tab's menu by landing
        // on another tab was taken as a press on the first tab, and the move that followed as a drag:
        // the two tabs swapped. Hand winit the click's own position first; a move to where the cursor
        // already is raises no event, so ordinary clicks are unaffected.
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
            unsafe { DefSubclassProc(hwnd, WM_MOUSEMOVE, wparam, lparam) };
        }
        match msg {
            // winit leaves a window without decorations no border at all: its contents cover it to
            // the edge, so no edge could resize it. Keep the resize border Windows gives its own
            // windows on the left, right and bottom, outside the contents, where a page's window
            // can't take the press.
            WM_NCCALCSIZE if has_resize_border(hwnd) => unsafe {
                let rect = if wparam.0 != 0 {
                    &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0]
                } else {
                    &mut *(lparam.0 as *mut RECT)
                };
                let (side, bottom) = resize_border(GetDpiForWindow(hwnd));
                rect.left += side;
                rect.right -= side;
                rect.bottom -= bottom;
                return LRESULT(0);
            },
            WM_NCHITTEST => {
                if let Some(edge) = resize_edge(hwnd, lparam, Caption::unpack(data)) {
                    return LRESULT(edge as isize);
                }
            }
            // winit sets the smallest and largest sizes for the contents as the window's own.
            WM_GETMINMAXINFO => unsafe {
                let info = lparam.0 as *mut MINMAXINFO;
                let before = ((*info).ptMinTrackSize, (*info).ptMaxTrackSize);
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                if GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0 {
                    let info = &mut *info;
                    let (side, bottom) = resize_border(GetDpiForWindow(hwnd));
                    for (size, was) in [
                        (&mut info.ptMinTrackSize, before.0),
                        (&mut info.ptMaxTrackSize, before.1),
                    ] {
                        if *size != was {
                            size.x += 2 * side;
                            size.y += bottom;
                        }
                    }
                }
                return result;
            },
            // On a screen of another DPI, winit makes the window the size it means for its
            // contents: give them that size back.
            WM_DPICHANGED => unsafe {
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                if has_resize_border(hwnd) {
                    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
                    let (side, bottom) = resize_border(GetDpiForWindow(hwnd));
                    let mut r = RECT::default();
                    if GetWindowRect(hwnd, &mut r).is_ok() {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            0,
                            0,
                            r.right - r.left + 2 * side,
                            r.bottom - r.top + bottom,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                return result;
            },
            WM_ENTERSIZEMOVE => crate::app::tab_drag::moving(NativeWindow::from_hwnd(hwnd)),
            // CEF positions its own popups (<select> lists, context menus) relative to the
            // parent window, so it must hear about moves.
            WM_MOVE | WM_MOVING => {
                if msg == WM_MOVE {
                    crate::app::post(crate::app::Event::WindowMoved(NativeWindow::from_hwnd(
                        hwnd,
                    )));
                }
                if msg == WM_MOVING {
                    crate::app::tab_drag::moving(NativeWindow::from_hwnd(hwnd));
                }
                ACTIVE_HOSTS.with(|c| {
                    if let Ok(c) = c.try_borrow() {
                        if let Some((_, host)) = c.iter().find(|(h, _)| h.as_hwnd() == hwnd) {
                            host.notify_move_or_resize_started();
                        }
                    }
                });
            }
            // A window drag ended: a window that a tab drag was carrying may have been dropped on
            // another window's tab strip.
            WM_EXITSIZEMOVE => crate::app::tab_drag::ended(NativeWindow::from_hwnd(hwnd)),
            // Windows wants a part of the window painted that something covered, usually a WebView
            // that just moved away. The software renderer only redraws what it changed itself, so
            // whatever it drew under that WebView never reached the screen. Direct3D 12 always
            // presents the full surface, so flipping `repaint` there only causes a redundant render.
            WM_PAINT => unsafe {
                if SOFTWARE_RENDERER.get() && GetUpdateRect(hwnd, None, false).as_bool() {
                    crate::app::post(crate::app::Event::RepaintAll(NativeWindow::from_hwnd(hwnd)));
                }
            },
            // Restoring or resizing can leave the software-rendered chrome stale next to the native
            // child window, so repaint everything in software mode.
            WM_SIZE => {
                const SIZE_MINIMIZED: usize = 1;
                crate::app::post(crate::app::Event::HomePaused(
                    NativeWindow::from_hwnd(hwnd),
                    wparam.0 == SIZE_MINIMIZED,
                ));
                if wparam.0 != SIZE_MINIMIZED && SOFTWARE_RENDERER.get() {
                    repaint_all(NativeWindow::from_hwnd(hwnd));
                }
            }
            // A click on the Slint UI while the page has keyboard focus: take the focus back,
            // otherwise typing into the address bar would go to the web page. Only a left click: the
            // focus would land in the address bar, so a tab's or bookmark's menu (right) or closing
            // a tab (middle) would leave the page unable to type into. Like Chrome, those keep the
            // focus where it is; the address bar's own menu takes it itself.
            WM_LBUTTONDOWN => focus_main_window(NativeWindow::from_hwnd(hwnd)),
            // A press in a web page lands on CEF's windows, which belong to another process; this
            // is the only word of it we get, and it comes while the button is still down.
            WM_PARENTNOTIFY => {
                let event = (wparam.0 & 0xFFFF) as u32;
                if matches!(
                    event,
                    WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN | WM_XBUTTONDOWN
                ) {
                    // The physical key, read now: Ctrl goes to the page's window in CEF's process,
                    // so this thread's own key state need not have seen it.
                    let down = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } < 0;
                    // With Shift as well, Chrome opens the link in front instead.
                    let background = !down(VK_SHIFT.0)
                        && (event == WM_MBUTTONDOWN
                            || (event == WM_LBUTTONDOWN && down(VK_CONTROL.0)));
                    PAGE_PRESS.set(Some((background, Instant::now())));
                }
            }
            // Activation gives focus to the top-level window, so coming back from another app left
            // the page unable to type into. Like Chrome, remember the page window that had focus on
            // the way out and hand it back on the way in, after the default handling.
            WM_ACTIVATE => unsafe {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    let focus = GetFocus();
                    set_page_focus(
                        hwnd,
                        if IsChild(hwnd, focus).as_bool() {
                            focus
                        } else {
                            HWND::default()
                        },
                    );
                    crate::app::post(crate::app::Event::WindowDeactivated(
                        NativeWindow::from_hwnd(hwnd),
                    ));
                } else {
                    // Which window the user is in: where new tabs, links from other apps and agent
                    // tabs open.
                    crate::app::post(crate::app::Event::WindowActivated(NativeWindow::from_hwnd(
                        hwnd,
                    )));
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    restore_page_focus(NativeWindow::from_hwnd(hwnd));
                    return result;
                }
            },
            // Slint's editing shortcuts only match lower-case letters, and with Caps Lock on winit
            // reports Ctrl+V as "V", so copy/paste did nothing in every text field (with IME, Caps
            // Lock is how English gets typed). Hide the toggle while winit reads the key.
            WM_KEYDOWN | WM_KEYUP => unsafe {
                let down = |vk: u16| GetKeyState(vk as i32) < 0;
                if down(VK_CONTROL.0)
                    && !down(VK_MENU.0)
                    && GetKeyState(VK_CAPITAL.0 as i32) & 1 != 0
                {
                    let mut keys = [0u8; 256];
                    if GetKeyboardState(&mut keys).is_ok() {
                        keys[VK_CAPITAL.0 as usize] &= !1;
                        let _ = SetKeyboardState(&keys);
                        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                        // Re-read: handling the key may have moved the rest of the state on.
                        if GetKeyboardState(&mut keys).is_ok() {
                            keys[VK_CAPITAL.0 as usize] |= 1;
                            let _ = SetKeyboardState(&keys);
                        }
                        return result;
                    }
                }
            },
            // The mouse's back and forward buttons, and a keyboard's browser keys. A page passes
            // the button up unhandled, so Windows turns it into this command and hands it from
            // the page's window up to ours. Handled, it must say so: unhandled, Windows would pass
            // it on and the page could go back twice.
            WM_APPCOMMAND => {
                let command = ((lparam.0 as usize >> 16) & 0x0FFF) as u32;
                if let Some(shortcut) = crate::shortcuts::from_app_command(command) {
                    crate::app::post(crate::app::Event::WindowShortcut(
                        NativeWindow::from_hwnd(hwnd),
                        shortcut,
                    ));
                    return LRESULT(1);
                }
            }
            // A lone Alt (or F10) puts the window into the menu bar's keyboard mode. With no menu bar
            // nothing shows, and the next click only ends the mode: a tab could not be clicked or
            // dragged. Chrome never enters it. Alt+Space (lparam ' ') still opens the system menu.
            WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && lparam.0 == 0 => {
                return LRESULT(0)
            }
            _ => {}
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// Snapshot of native window attributes compared across ticks with zero heap allocation.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct WindowStateSnapshot {
        visible: bool,
        minimized: bool,
        maximized: bool,
        cloaked: u32,
        on_monitor: bool,
        owner: usize,
        style: isize,
        exstyle: isize,
        rect: [i32; 4],
    }

    impl std::fmt::Display for WindowStateSnapshot {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "visible={} minimized={} maximized={} cloaked={} on_monitor={} owner={:#x} style={:#x} exstyle={:#x} rect=({},{})-({},{})",
                u8::from(self.visible),
                u8::from(self.minimized),
                u8::from(self.maximized),
                self.cloaked,
                u8::from(self.on_monitor),
                self.owner,
                self.style,
                self.exstyle,
                self.rect[0],
                self.rect[1],
                self.rect[2],
                self.rect[3],
            )
        }
    }

    /// The refresh rate of the fastest monitor in use, 0 when Windows does not say.
    pub fn fastest_monitor_hz() -> u32 {
        use windows::Win32::Graphics::Gdi::{
            EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
            DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, ENUM_CURRENT_SETTINGS,
        };
        let mut fastest = 0;
        for index in 0.. {
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let mut mode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            unsafe {
                if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0).as_bool() {
                    break;
                }
                if device
                    .StateFlags
                    .contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
                    && EnumDisplaySettingsW(
                        PCWSTR(device.DeviceName.as_ptr()),
                        ENUM_CURRENT_SETTINGS,
                        &mut mode,
                    )
                    .as_bool()
                {
                    fastest = fastest.max(mode.dmDisplayFrequency);
                }
            }
        }
        fastest
    }

    /// Why the window is cloaked (hidden while still "visible", as on another virtual desktop), or 0.
    fn cloak_flags(hwnd: HWND) -> windows::core::Result<u32> {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
        let mut cloaked = 0u32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                std::ptr::from_mut(&mut cloaked).cast(),
                std::mem::size_of_val(&cloaked) as u32,
            )?;
        }
        Ok(cloaked)
    }

    /// What decides whether Windows lists the window (taskbar, Alt+Tab, Task Manager's Apps): shown,
    /// minimized, cloaked, owned, tool window, on a monitor. Logged when it changes, so a window that
    /// "disappears" leaves a trace.
    pub fn window_state(win: NativeWindow) -> WindowStateSnapshot {
        use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindow, GetWindowRect, IsIconic, IsZoomed, GWL_EXSTYLE, GW_OWNER,
        };
        let hwnd = win.as_hwnd();
        unsafe {
            let mut rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rect);
            let owner = GetWindow(hwnd, GW_OWNER).map_or(0, |h| h.0 as usize);
            WindowStateSnapshot {
                visible: IsWindowVisible(hwnd).as_bool(),
                minimized: IsIconic(hwnd).as_bool(),
                maximized: IsZoomed(hwnd).as_bool(),
                cloaked: cloak_flags(hwnd).unwrap_or(0),
                on_monitor: !MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_invalid(),
                owner,
                style: GetWindowLongPtrW(hwnd, GWL_STYLE),
                exstyle: GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
                rect: [rect.left, rect.top, rect.right, rect.bottom],
            }
        }
    }

    /// Whether `win` is invisible, minimized, cloaked on another virtual desktop, or completely
    /// covered by opaque top-level windows above it on screen. Offscreen windows return `false`.
    pub fn is_window_occluded(win: NativeWindow) -> bool {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
        use windows::Win32::Graphics::Gdi::{
            ClientToScreen, MonitorFromWindow, MONITOR_DEFAULTTONULL,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetClientRect, GetLayeredWindowAttributes, GetSystemMetrics, GetWindow, GetWindowRect,
            GetWindowThreadProcessId, IsIconic, GWL_EXSTYLE, GW_HWNDPREV,
            LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, LWA_COLORKEY, SM_CXVIRTUALSCREEN,
            SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
        };
        let hwnd = win.as_hwnd();
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return true;
            }
            if cloak_flags(hwnd).is_ok_and(|flags| flags != 0) {
                return true;
            }
            // Offscreen windows (used by headless/offscreen tests) are not treated as occluded.
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
            if monitor.is_invalid() {
                return false;
            }
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client).is_err()
                || client.right <= client.left
                || client.bottom <= client.top
            {
                return false;
            }
            let mut origin = POINT::default();
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return false;
            }
            let mut target = Bounds {
                left: origin.x + client.left,
                top: origin.y + client.top,
                right: origin.x + client.right,
                bottom: origin.y + client.bottom,
            };
            // Clamp to the full virtual desktop so a window straddling two monitors is only
            // considered occluded when its visible portion on every monitor is covered.
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw > 0 && vh > 0 {
                target = Bounds {
                    left: target.left.max(vx),
                    top: target.top.max(vy),
                    right: target.right.min(vx + vw),
                    bottom: target.bottom.min(vy + vh),
                };
            }
            if target.width() <= 0 || target.height() <= 0 {
                return false;
            }
            let self_pid = std::process::id();
            let mut cur = GetWindow(hwnd, GW_HWNDPREV);
            // The opaque windows of other apps above this one, nearest first.
            let covers = std::iter::from_fn(|| {
                while let Ok(other) = cur {
                    cur = GetWindow(other, GW_HWNDPREV);
                    if !IsWindowVisible(other).as_bool() || IsIconic(other).as_bool() {
                        continue;
                    }
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(other, Some(&mut pid));
                    if pid == self_pid {
                        continue;
                    }
                    let exstyle = GetWindowLongPtrW(other, GWL_EXSTYLE) as u32;
                    if exstyle & WS_EX_TRANSPARENT.0 != 0 {
                        continue;
                    }
                    if exstyle & WS_EX_LAYERED.0 != 0 {
                        let mut alpha = 0u8;
                        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                        let ok = GetLayeredWindowAttributes(
                            other,
                            None,
                            Some(&mut alpha),
                            Some(&mut flags),
                        )
                        .is_ok();
                        // Skip translucent, color-keyed, or per-pixel-alpha layered overlays.
                        if !ok
                            || (flags.0 & LWA_COLORKEY.0) != 0
                            || (flags.0 & LWA_ALPHA.0) == 0
                            || alpha < 255
                        {
                            continue;
                        }
                    }
                    if cloak_flags(other).is_ok_and(|flags| flags != 0) {
                        continue;
                    }
                    let mut rect = RECT::default();
                    let got_rect = DwmGetWindowAttribute(
                        other,
                        DWMWA_EXTENDED_FRAME_BOUNDS,
                        (&mut rect as *mut RECT).cast(),
                        std::mem::size_of::<RECT>() as u32,
                    )
                    .is_ok()
                        || GetWindowRect(other, &mut rect).is_ok();
                    if !got_rect || rect.right <= rect.left || rect.bottom <= rect.top {
                        continue;
                    }
                    return Some(Bounds {
                        left: rect.left,
                        top: rect.top,
                        right: rect.right,
                        bottom: rect.bottom,
                    });
                }
                None
            });
            super::is_rect_covered(target, covers.take(16))
        }
    }

    unsafe extern "system" fn win_event_proc(
        _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
        event: u32,
        _hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        use windows::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_MOVESIZESTART;
        if event == EVENT_SYSTEM_MOVESIZESTART {
            crate::app::post(crate::app::Event::DesktopReveal);
        } else {
            crate::app::post(crate::app::Event::DesktopOcclusionCheck);
        }
    }

    /// Watches desktop foreground, minimize, and window drag boundaries without polling.
    pub fn install_occlusion_hooks() {
        use windows::Win32::UI::Accessibility::SetWinEventHook;
        use windows::Win32::UI::WindowsAndMessaging::{
            EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, WINEVENT_OUTOFCONTEXT,
            WINEVENT_SKIPOWNPROCESS,
        };
        OCCLUSION_HOOKS.with(|hooks| {
            let mut hooks = hooks.borrow_mut();
            if !hooks.is_empty() {
                return;
            }
            let ranges = [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            ];
            for (lo, hi) in ranges {
                let hook = unsafe {
                    SetWinEventHook(
                        lo,
                        hi,
                        None,
                        Some(win_event_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                if hook.is_invalid() {
                    log!("cannot watch desktop events {lo:#x} to {hi:#x} for covered windows");
                } else {
                    hooks.push(hook);
                }
            }
        });
    }

    pub fn remove_occlusion_hooks() {
        use windows::Win32::UI::Accessibility::UnhookWinEvent;
        OCCLUSION_HOOKS.with(|hooks| {
            for hook in hooks.borrow_mut().drain(..) {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        });
    }

    /// Opts the browser main process into Windows 11 Efficiency Mode (EcoQoS) and timer
    /// coalescing while all windows are hidden, restoring full speed as soon as one is shown.
    pub fn set_power_throttling(throttle: bool) {
        if POWER_THROTTLED.get() == Some(throttle) {
            return;
        }
        use windows::Win32::System::Threading::{
            GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
            PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        };
        let mask = PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: mask,
            StateMask: if throttle { mask } else { 0 },
        };
        let applied = unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                std::ptr::from_ref(&state).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        if let Err(e) = applied {
            let failure = Some((throttle, e.code()));
            if POWER_FAILURE.replace(failure) == failure {
                return;
            }
            let mode = if throttle {
                "Efficiency Mode"
            } else {
                "full speed"
            };
            log!("cannot switch this process to {mode}: {e}");
        } else {
            POWER_THROTTLED.set(Some(throttle));
            POWER_FAILURE.set(None);
        }
    }

    pub fn bring_to_front(win: NativeWindow) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
        };
        let hwnd = win.as_hwnd();
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd).as_bool()
        }
    }

    pub fn focus_main_window(win: NativeWindow) {
        let hwnd = win.as_hwnd();
        set_page_focus(hwnd, HWND::default());
        unsafe {
            if GetFocus() != hwnd {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }

    pub fn restore_page_focus(win: NativeWindow) {
        let hwnd = win.as_hwnd();
        unsafe {
            let page = page_focus(hwnd);
            if GetFocus() == hwnd
                && IsChild(hwnd, page).as_bool()
                && IsWindowVisible(page).as_bool()
            {
                let _ = SetFocus(Some(page));
            }
        }
    }

    pub fn set_enabled(win: NativeWindow, enabled: bool) {
        unsafe {
            let _ =
                windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(win.as_hwnd(), enabled);
        }
    }

    /// The window's contents (inside its resize border), in screen pixels.
    fn client_bounds(win: NativeWindow) -> Bounds {
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
        let hwnd = win.as_hwnd();
        let (mut origin, mut rect) = (POINT::default(), RECT::default());
        unsafe {
            let _ = ClientToScreen(hwnd, &mut origin);
            let _ = GetClientRect(hwnd, &mut rect);
        }
        Bounds {
            left: origin.x,
            top: origin.y,
            right: origin.x + rect.right,
            bottom: origin.y + rect.bottom,
        }
    }

    /// The pointer, and the window's contents (inside its resize border), in screen pixels.
    pub fn cursor_and_client_rect(win: NativeWindow) -> ((i32, i32), Bounds) {
        (cursor_pos(), client_bounds(win))
    }

    /// The mouse pointer, in screen pixels.
    pub fn cursor_pos() -> (i32, i32) {
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        (pt.x, pt.y)
    }

    /// Whether the primary mouse button is held right now (a drag still going on).
    pub fn primary_button_down() -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LBUTTON, VK_RBUTTON};
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
        unsafe {
            let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
                VK_RBUTTON
            } else {
                VK_LBUTTON
            };
            GetAsyncKeyState(key.0 as i32) < 0
        }
    }

    /// The client area's top-left corner on screen and its width, in pixels.
    pub fn client_origin_and_width(win: NativeWindow) -> ((i32, i32), i32) {
        let area = client_bounds(win);
        ((area.left, area.top), area.width())
    }

    /// Keep the native move loop running but let the destination show through while its
    /// strip previews the incoming tab. Hiding the HWND would end the drag.
    pub fn cloak_drag(win: NativeWindow, cloak: bool) -> windows::core::Result<()> {
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
        let value = windows::core::BOOL::from(cloak);
        unsafe {
            DwmSetWindowAttribute(
                win.as_hwnd(),
                DWMWA_CLOAK,
                std::ptr::from_ref(&value).cast(),
                std::mem::size_of_val(&value) as u32,
            )
        }
    }

    /// The window the user sees at `pt`, looking below `above` in the z-order: another
    /// app's window in between hides ours, and a minimized one is not there.
    pub fn window_below(pt: (i32, i32), above: NativeWindow) -> Option<NativeWindow> {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindow, GetWindowRect, IsIconic, GW_HWNDNEXT,
        };
        let mut next = unsafe { GetWindow(above.as_hwnd(), GW_HWNDNEXT) };
        while let Ok(hwnd) = next {
            unsafe {
                let mut rect = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rect);
                let inside = pt.0 >= rect.left
                    && pt.0 < rect.right
                    && pt.1 >= rect.top
                    && pt.1 < rect.bottom;
                if inside
                    && IsWindowVisible(hwnd).as_bool()
                    && !IsIconic(hwnd).as_bool()
                    && cloak_flags(hwnd).unwrap_or(0) == 0
                {
                    return Some(NativeWindow::from_hwnd(hwnd));
                }
                next = GetWindow(hwnd, GW_HWNDNEXT);
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
        };

        #[test]
        fn mouse_moves_come_twice_a_frame() {
            let rate = |hz| (1.0 / hover_gap(hz).as_secs_f64()).round();
            assert_eq!([rate(240), rate(144), rate(360)], [480.0, 288.0, 720.0]);
            // Slow monitors, and ones Windows does not know the rate of.
            assert_eq!([rate(60), rate(0), rate(1)], [250.0, 480.0, 480.0]);
        }

        #[test]
        fn a_rest_between_mouse_moves_ends_for_anything_else() {
            use windows::Win32::UI::WindowsAndMessaging::{
                PeekMessageW, PostThreadMessageW, PM_REMOVE, WM_APP,
            };
            let rest = HoverRest::new(Duration::from_millis(4));
            let mut message = MSG::default();
            // Gives the thread its message queue.
            let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
            let waited = |left| {
                let start = Instant::now();
                rest.wait(left);
                start.elapsed()
            };
            if !mouse_taken() {
                assert!(waited(Duration::from_millis(4)) >= Duration::from_millis(3));
            }
            let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            unsafe { PostThreadMessageW(thread, WM_APP, WPARAM(0), LPARAM(0)) }.unwrap();
            // Much less than the 20 ms the wait lasts without a timer.
            assert!(waited(Duration::from_millis(15)) < Duration::from_millis(12));
        }

        #[test]
        fn a_drag_is_not_a_hover() {
            let send = |message, buttons| {
                let message = MSG {
                    message,
                    wParam: WPARAM(buttons),
                    ..Default::default()
                };
                assert!(!note_hover((&raw const message).cast()));
                LAST_HOVER.get().is_some()
            };
            assert!(send(WM_MOUSEMOVE, 0));
            // MK_LBUTTON, then MK_SHIFT alone.
            assert!(!send(WM_MOUSEMOVE, 1));
            assert!(send(WM_MOUSEMOVE, 4));
            // Something else in between changes nothing.
            assert!(send(WM_KEYDOWN, 1));
        }

        const CAPTION: Caption = Caption {
            top_edge: 4.0,
            buttons: 138.0,
        };

        /// A 1280 x 820 window's contents at (100, 50), at `dpi`, with its border round them.
        fn window(dpi: u32) -> (RECT, i32, i32) {
            let (side, bottom) = resize_border(dpi);
            assert!(side > 1 && bottom > 1, "no resize border at {dpi} DPI");
            let r = RECT {
                left: 100 - side,
                top: 50,
                right: 1380 + side,
                bottom: 870 + bottom,
            };
            (r, side, bottom)
        }

        #[test]
        fn the_border_round_the_contents_resizes() {
            for dpi in [96, 144] {
                let (r, side, bottom) = window(dpi);
                let at = |x, y| edge_at((x, y), r, dpi, CAPTION);
                let mid = (r.left + r.right) / 2;
                let middle = (r.top + r.bottom) / 2;
                assert_eq!(at(r.left, middle), Some(HTLEFT));
                assert_eq!(at(r.left + side - 1, middle), Some(HTLEFT));
                assert_eq!(at(r.right - 1, middle), Some(HTRIGHT));
                assert_eq!(at(r.right - side, middle), Some(HTRIGHT));
                assert_eq!(at(mid, r.bottom - 1), Some(HTBOTTOM));
                assert_eq!(at(mid, r.bottom - bottom), Some(HTBOTTOM));
                assert_eq!(at(r.left, r.bottom - 1), Some(HTBOTTOMLEFT));
                assert_eq!(at(r.right - 1, r.bottom - 1), Some(HTBOTTOMRIGHT));
                assert_eq!(at(r.left, r.top), Some(HTTOPLEFT));
                assert_eq!(at(r.right - 1, r.top), Some(HTTOPRIGHT));
                // The contents themselves are left alone.
                assert_eq!(at(r.left + side, middle), None);
                assert_eq!(at(r.right - side - 1, middle), None);
                assert_eq!(at(mid, r.bottom - bottom - 1), None);
            }
        }

        #[test]
        fn the_top_resizes_above_the_tabs_but_not_over_the_caption_buttons() {
            for dpi in [96, 144] {
                let (r, side, _) = window(dpi);
                let at = |x, y| edge_at((x, y), r, dpi, CAPTION);
                let px = |len: i32| len * dpi as i32 / 96;
                let gap = px(4);
                let tabs = r.left + side + px(200);
                assert_eq!(at(tabs, r.top), Some(HTTOP));
                assert_eq!(at(tabs, r.top + gap - 1), Some(HTTOP));
                assert_eq!(at(tabs, r.top + gap), None);
                // Over the close button only the topmost pixel resizes.
                let close = r.right - side - px(20);
                assert_eq!(at(close, r.top), Some(HTTOP));
                assert_eq!(at(close, r.top + 1), None);
                // Its corner still resizes both ways.
                assert_eq!(at(r.right - side - 1, r.top), Some(HTTOPRIGHT));
                assert_eq!(at(r.right - 1, r.top + gap), Some(HTTOPRIGHT));
            }
        }
    }
}
#[cfg(not(windows))]
mod imp {
    use super::*;

    #[cfg(target_os = "linux")]
    pub fn select_backend(
        _disable_gpu: bool,
        _merge_mouse_moves: bool,
    ) -> Result<(), slint::PlatformError> {
        // Windowed CEF needs an XID. Use XWayland on Wayland desktops.
        use slint::winit_030::winit::{
            event_loop::EventLoop, platform::x11::EventLoopBuilderExtX11,
        };
        let mut builder = EventLoop::with_user_event();
        builder.with_x11();
        slint::BackendSelector::new()
            .with_winit_event_loop_builder(builder)
            // CEF uses the default 24-bit X11 visual and inherits its parent's
            // colormap. Slint's transparent 32-bit visual rejects that child.
            .with_winit_window_attributes_hook(|attrs| {
                use slint::winit_030::winit::platform::x11::{WindowAttributesExtX11, WindowType};
                let attrs = attrs.with_transparent(false);
                match MAKING_MENU.get() {
                    // The first window takes focus. Keep submenus above it without
                    // letting the window manager move keyboard focus to them.
                    Some(true) => attrs
                        .with_x11_window_type(vec![WindowType::Dialog])
                        .with_resizable(false),
                    Some(false) => attrs
                        .with_x11_window_type(vec![WindowType::DropdownMenu])
                        .with_override_redirect(true)
                        .with_resizable(false)
                        .with_active(false),
                    None => attrs,
                }
            })
            .select()
    }

    #[cfg(target_os = "macos")]
    pub fn select_backend(
        _disable_gpu: bool,
        _merge_mouse_moves: bool,
    ) -> Result<(), slint::PlatformError> {
        extern "C" fn request_quit() {
            use crate::app::{post, Event, UiEvent, ANY_WINDOW};
            post(Event::Ui(ANY_WINDOW, UiEvent::QuitApplication));
        }
        unsafe {
            tachyon_prepare_app(request_quit);
        }
        slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|attrs| match MAKING_MENU.get() {
                Some(active) => attrs.with_active(active).with_resizable(false),
                None => attrs,
            })
            .select()
    }

    thread_local! {
        static DIALOG_OWNER: Cell<Option<NativeWindow>> = const { Cell::new(None) };
    }

    thread_local! {
        static MAKING_MENU: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub fn make_menu<T>(_border: (u8, u8, u8), takes_focus: bool, make: impl FnOnce() -> T) -> T {
        MAKING_MENU.set(Some(takes_focus));
        let menu = make();
        MAKING_MENU.set(None);
        menu
    }

    /// A notice is a menu that never takes the focus and belongs to no browser window.
    pub fn make_notice<T>(make: impl FnOnce() -> T) -> T {
        make_menu((0, 0, 0), false, make)
    }

    /// The window keeps its rectangle: the cards draw their own outline inside it.
    pub fn shape_notice(_win: NativeWindow, _cards: &[Bounds], _radius: i32) {}

    /// Tachyon Desk runs only on Windows.
    pub fn desk_notice() -> Option<(NativeWindow, Bounds)> {
        None
    }

    pub fn keep_below(_win: NativeWindow, _above: NativeWindow) {}

    pub fn watch_desk_notice(_watch: bool) {}

    /// The main screen's work area. Its scale is the browser window's.
    pub fn notice_area(fallback: f32) -> (Bounds, f32) {
        (work_area_at((0, 0)), fallback)
    }

    pub fn foreground_window() -> NativeWindow {
        unsafe extern "C" {
            fn tachyon_foreground_window() -> NativeWindow;
        }
        // Returns an X11 window ID or the key window's NSView, just like window_of.
        unsafe { tachyon_foreground_window() }
    }

    // Use winit's live XIDs. A detached browser can own its own menu.
    #[cfg(target_os = "linux")]
    pub fn set_menu_owner(menu: NativeWindow, owner: NativeWindow) {
        unsafe extern "C" {
            fn tachyon_menu_owner(menu: NativeWindow, owner: NativeWindow);
        }
        unsafe { tachyon_menu_owner(menu, owner) }
    }

    pub fn draws_menu_frame() -> bool {
        false
    }

    pub fn work_area_at((x, y): (i32, i32)) -> Bounds {
        unsafe extern "C" {
            fn tachyon_work_area(x: i32, y: i32, rect: *mut i32);
        }
        let mut rect = [0i32; 4];
        // The native helper writes four physical coordinates in screen order.
        unsafe {
            tachyon_work_area(x, y, rect.as_mut_ptr());
        }
        let [left, top, right, bottom] = rect;
        Bounds {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn own_later_windows(owner: NativeWindow) {
        DIALOG_OWNER.set(Some(owner));
    }

    pub fn dialog_owner() -> Option<NativeWindow> {
        DIALOG_OWNER.get()
    }

    pub fn make_unowned<T>(make: impl FnOnce() -> T) -> T {
        // On Unix a new top-level window already has no owner.
        make()
    }

    pub fn forget_window(win: NativeWindow) {
        crate::app::tab_drag::cancel(win);
        set_active_host(win, None);
        if dialog_owner() == Some(win) {
            DIALOG_OWNER.set(None);
        }
    }

    unsafe extern "C" {
        fn tachyon_pointer(x: *mut i32, y: *mut i32) -> bool;
        fn tachyon_window_origin(handle: NativeWindow, x: *mut i32, y: *mut i32) -> i32;
        fn tachyon_drop_target(
            x: i32,
            y: i32,
            above: NativeWindow,
            others: *const NativeWindow,
            count: usize,
        ) -> i32;
        #[cfg(target_os = "linux")]
        fn tachyon_drag_display(display: *mut libc::c_void);
        #[cfg(target_os = "linux")]
        fn tachyon_reparent_x11(
            display: *mut cef::sys::XDisplay,
            child: cef::sys::cef_window_handle_t,
            parent: NativeWindow,
        ) -> bool;
        #[cfg(target_os = "macos")]
        fn tachyon_reparent_view(
            child: cef::sys::cef_window_handle_t,
            parent: NativeWindow,
        ) -> bool;
    }

    pub fn cursor_pos() -> (i32, i32) {
        let (mut x, mut y) = (0, 0);
        unsafe {
            tachyon_pointer(&mut x, &mut y);
        }
        (x, y)
    }

    pub fn primary_button_down() -> bool {
        let (mut x, mut y) = (0, 0);
        unsafe { tachyon_pointer(&mut x, &mut y) }
    }

    pub fn client_origin_and_width(win: NativeWindow) -> ((i32, i32), i32) {
        let (mut x, mut y) = (0, 0);
        let width = unsafe { tachyon_window_origin(win, &mut x, &mut y) };
        ((x, y), width)
    }

    pub fn our_window_at(
        pt: (i32, i32),
        above: NativeWindow,
        ours: &[NativeWindow],
    ) -> Option<NativeWindow> {
        let index = unsafe { tachyon_drop_target(pt.0, pt.1, above, ours.as_ptr(), ours.len()) };
        ours.get(usize::try_from(index).ok()?).copied()
    }

    pub fn reparent_child(
        child: cef::sys::cef_window_handle_t,
        parent: NativeWindow,
    ) -> Result<(), String> {
        // Reuse the native content view so the renderer and its document survive the move.
        #[cfg(target_os = "linux")]
        let moved = unsafe { tachyon_reparent_x11(cef::get_xdisplay(), child, parent) };
        #[cfg(target_os = "macos")]
        let moved = unsafe { tachyon_reparent_view(child, parent) };
        moved
            .then_some(())
            .ok_or_else(|| "Could not move the Chromium view to its new window".into())
    }

    pub fn watch_window(window: &slint::Window, win: NativeWindow) {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        #[cfg(target_os = "linux")]
        window.with_winit_window(|native| {
            use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
            if let Ok(handle) = native.display_handle() {
                if let RawDisplayHandle::Xlib(x) = handle.as_raw() {
                    if let Some(display) = x.display {
                        unsafe {
                            tachyon_drag_display(display.as_ptr());
                        }
                    }
                }
            }
        });
        window.on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::Focused(false) => {
                    crate::app::post(crate::app::Event::WindowDeactivated(win))
                }
                WindowEvent::Moved(_) => crate::app::post(crate::app::Event::WindowMoved(win)),
                WindowEvent::Focused(true) => {
                    crate::app::post(crate::app::Event::WindowActivated(win))
                }
                WindowEvent::Resized(_) => crate::app::post(crate::app::Event::RepaintAll(win)),
                WindowEvent::Occluded(hidden) => {
                    crate::app::post(crate::app::Event::HomePaused(win, *hidden))
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    pub fn window_of(window: &slint::Window) -> Option<NativeWindow> {
        let handle = window.window_handle();
        match handle.window_handle().ok()?.as_raw() {
            #[cfg(target_os = "macos")]
            RawWindowHandle::AppKit(h) => Some(NativeWindow(h.ns_view.as_ptr())),
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xlib(h) => Some(NativeWindow(h.window)),
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xcb(h) => Some(NativeWindow(h.window.get() as _)),
            _ => None,
        }
    }

    pub fn prepare_main_window(_win: NativeWindow, _top_edge: f32, _caption_buttons: f32) {}

    #[cfg(target_os = "linux")]
    #[link(name = "X11")]
    extern "C" {
        fn XMoveResizeWindow(
            display: *mut cef::sys::XDisplay,
            window: libc::c_ulong,
            x: i32,
            y: i32,
            w: u32,
            h: u32,
        ) -> i32;
        fn XMapRaised(display: *mut cef::sys::XDisplay, window: libc::c_ulong) -> i32;
        fn XUnmapWindow(display: *mut cef::sys::XDisplay, window: libc::c_ulong) -> i32;
        fn XSetInputFocus(
            display: *mut cef::sys::XDisplay,
            window: libc::c_ulong,
            revert: i32,
            time: libc::c_ulong,
        ) -> i32;
        fn XFlush(display: *mut cef::sys::XDisplay) -> i32;
    }

    #[cfg(target_os = "macos")]
    extern "C" {
        fn tachyon_prepare_app(request_quit: extern "C" fn());
        fn tachyon_remove_view(child: *mut libc::c_void);
        fn tachyon_layout_view(
            child: *mut libc::c_void,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            shown: bool,
            drawing: bool,
        );
        fn tachyon_focus_view(handle: *mut libc::c_void);
        fn tachyon_raise_window(handle: *mut libc::c_void) -> bool;
    }

    #[cfg(target_os = "macos")]
    pub fn destroy_browser_child(child: cef::sys::cef_window_handle_t) {
        unsafe {
            tachyon_remove_view(child);
        }
    }

    pub fn position_child_window(
        child: cef::sys::cef_window_handle_t,
        bounds: Bounds,
        visibility: PageVisibility,
    ) {
        let visible = visibility == PageVisibility::Shown;
        // CEF owns the native handle. All calls are made from the CEF UI thread.
        let (w, h) = (bounds.width().max(1), bounds.height().max(1));
        #[cfg(target_os = "linux")]
        unsafe {
            let display = cef::get_xdisplay();
            if display.is_null() || child == 0 {
                return;
            }
            if visible {
                XMoveResizeWindow(display, child, bounds.left, bounds.top, w as u32, h as u32);
                XMapRaised(display, child);
            } else {
                XUnmapWindow(display, child);
            }
            XFlush(display);
        }
        // A hidden view stops Chromium's frame clock, unlike an unmapped X window.
        #[cfg(target_os = "macos")]
        unsafe {
            let drawing = visibility == PageVisibility::Covered;
            tachyon_layout_view(child, bounds.left, bounds.top, w, h, visible, drawing);
        }
    }

    pub fn is_software_renderer() -> bool {
        true
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct WindowStateSnapshot;

    impl std::fmt::Display for WindowStateSnapshot {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("native")
        }
    }

    pub fn repaint_all(_win: NativeWindow) {}

    pub fn window_state(_win: NativeWindow) -> WindowStateSnapshot {
        WindowStateSnapshot
    }

    pub fn is_window_occluded(_win: NativeWindow) -> bool {
        false
    }

    pub fn install_occlusion_hooks() {}

    pub fn remove_occlusion_hooks() {}

    pub fn set_power_throttling(_throttle: bool) {}

    pub fn bring_to_front(win: NativeWindow) -> bool {
        #[cfg(target_os = "macos")]
        unsafe {
            tachyon_raise_window(win.0)
        }
        #[cfg(target_os = "linux")]
        unsafe {
            let display = cef::get_xdisplay();
            if display.is_null() {
                return false;
            }
            XMapRaised(display, win.0);
            XFlush(display);
            true
        }
    }

    pub fn focus_main_window(win: NativeWindow) {
        #[cfg(target_os = "macos")]
        unsafe {
            tachyon_focus_view(win.0)
        }
        #[cfg(target_os = "linux")]
        unsafe {
            if !ACTIVE_HOSTS.with(|h| h.borrow().iter().any(|(owner, _)| *owner == win)) {
                return;
            }
            let display = cef::get_xdisplay();
            if !display.is_null() {
                XSetInputFocus(display, win.0, 2, 0);
                XFlush(display);
            }
        }
    }

    pub fn restore_page_focus(_win: NativeWindow) {}

    pub fn set_enabled(_win: NativeWindow, _enabled: bool) {}
}
#[cfg(any(windows, target_os = "macos"))]
pub use imp::destroy_browser_child;
#[cfg(target_os = "linux")]
pub use imp::set_menu_owner;
#[cfg(all(windows, test))]
pub use imp::ui_device;
#[cfg(windows)]
pub use imp::{
    cloak_drag, cursor_and_client_rect, fastest_monitor_hz, never_activate, pass_through,
    quiet_notice, set_menu_border, window_below,
};
#[cfg(unix)]
pub use imp::{our_window_at, watch_window};

pub use imp::{
    bring_to_front, client_origin_and_width, cursor_pos, desk_notice, dialog_owner,
    draws_menu_frame, focus_main_window, foreground_window, forget_window, install_occlusion_hooks,
    is_software_renderer, is_window_occluded, keep_below, make_menu, make_notice, make_unowned,
    notice_area, own_later_windows, position_child_window, prepare_main_window,
    primary_button_down, remove_occlusion_hooks, repaint_all, reparent_child, restore_page_focus,
    select_backend, set_enabled, set_power_throttling, shape_notice, watch_desk_notice, window_of,
    window_state, work_area_at, WindowStateSnapshot,
};

/// Opens a file or folder with its default app; false, with the reason logged, when that fails.
pub fn try_shell_open(path: &std::path::Path) -> bool {
    crate::platform::shell_launch(path.as_os_str())
        .inspect_err(|e| crate::logging::log!("cannot open a file or folder: {e}"))
        .is_ok()
}

pub fn shell_open(path: &std::path::Path) {
    let _ = try_shell_open(path);
}

pub fn show_in_folder(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    let result = std::process::Command::new("explorer.exe")
        .arg("/select,")
        .arg(path)
        .spawn();
    #[cfg(target_os = "macos")]
    let result =
        crate::platform::spawn_reaped(std::process::Command::new("open").arg("-R").arg(path));
    #[cfg(any(windows, target_os = "macos"))]
    return result.is_ok();
    #[cfg(not(any(windows, target_os = "macos")))]
    path.parent().is_some_and(try_shell_open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(left: i32, top: i32, right: i32, bottom: i32) -> Bounds {
        Bounds {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn rect_coverage_detects_single_and_tiled_occluders_only_when_complete() {
        let target = b(0, 0, 1920, 1080);
        assert!(!is_rect_covered(target, []));
        assert!(is_rect_covered(target, [b(-8, -8, 1928, 1088)]));
        assert!(!is_rect_covered(target, [b(0, 0, 960, 1080)]));
        assert!(is_rect_covered(
            target,
            [b(0, 0, 960, 1080), b(960, 0, 1920, 1080)]
        ));
        assert!(!is_rect_covered(
            target,
            [b(0, 0, 959, 1080), b(960, 0, 1920, 1080)]
        ));
        assert!(!is_rect_covered(b(0, 0, 0, 0), [target]));
    }
}
