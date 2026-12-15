//! Win32 glue between the Slint window and the WebView2 child windows.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::wgpu_30::{wgpu, WGPUConfiguration};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::GetUpdateRect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, GetKeyState, GetKeyboardState, SetFocus, SetKeyboardState,
    VK_CAPITAL, VK_CONTROL, VK_MENU,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, IsChild, IsWindowVisible, LoadImageW, SendMessageW, SetWindowLongPtrW,
    SetWindowPos, GWL_STYLE, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
    SC_KEYMENU, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNORMAL, WA_INACTIVE,
    WM_ACTIVATE, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOVE, WM_MOVING, WM_PAINT, WM_PARENTNOTIFY,
    WM_RBUTTONDOWN, WM_SETFOCUS, WM_SETICON, WM_SHOWWINDOW, WM_SIZE, WM_SYSCOMMAND, WM_XBUTTONDOWN,
    WS_CLIPCHILDREN,
};

use crate::logging::{log, trace};

/// Read the Windows animation preference once at startup.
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

thread_local! {
    /// Each browser window's visible tab, so window moves can be forwarded without touching app
    /// state.
    static ACTIVE_CONTROLLERS: RefCell<Vec<(HWND, ICoreWebView2Controller)>> =
        const { RefCell::new(Vec::new()) };
    /// For each browser window, the web page window that had keyboard focus when it was
    /// deactivated.
    static PAGE_FOCUS: RefCell<Vec<(HWND, HWND)>> = const { RefCell::new(Vec::new()) };
    /// Whether the last mouse press in a web page asks for a background tab (middle, or left with
    /// Ctrl), and when it happened.
    static PAGE_PRESS: Cell<Option<(bool, Instant)>> = const { Cell::new(None) };
    /// Owner for the windows Slint creates (dialogs); see `own_later_windows`.
    static DIALOG_OWNER: Cell<Option<HWND>> = const { Cell::new(None) };
    /// Set while a browser window is being made: it gets no owner.
    static MAKING_UNOWNED: Cell<bool> = const { Cell::new(false) };
    /// Set while a menu window is being made.
    static MAKING_MENU: Cell<Option<MenuMaking>> = const { Cell::new(None) };
}

/// A menu window being made: the color of its border, and whether it takes the focus.
#[derive(Clone, Copy)]
struct MenuMaking {
    border: (u8, u8, u8),
    takes_focus: bool,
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
    let (device, queue) = spin_on::spin_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }))
    .map_err(|e| e.to_string())?;
    log!("UI renderer: Direct3D 12 on {}", info.name);
    Ok(WGPUConfiguration::Manual {
        instance,
        adapter,
        device,
        queue,
    })
}

/// Picks Slint's winit backend with a hook that lets `own_later_windows` hand windows their owner.
pub fn select_backend(
    disable_gpu: bool,
) -> Result<Option<WGPUConfiguration>, slint::PlatformError> {
    use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
    let selector = slint::BackendSelector::new();
    let graphics = if disable_gpu {
        log!("UI renderer: software (GPU disabled in settings)");
        None
    } else {
        gpu()
            .inspect_err(|e| log!("Direct3D 12 unavailable, using software rendering: {e}"))
            .ok()
    };
    let selector = match &graphics {
        Some(config) => selector
            .renderer_name("femtovg-wgpu".into())
            .require_wgpu_30(config.clone()),
        None => selector.renderer_name("software".into()),
    };
    selector
        .with_winit_window_attributes_hook(|attributes| {
            if MAKING_UNOWNED.get() {
                return attributes;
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
pub fn own_later_windows(owner: HWND) {
    DIALOG_OWNER.set(Some(owner));
}

/// The owner `own_later_windows` set, if any.
pub fn dialog_owner() -> Option<HWND> {
    DIALOG_OWNER.get()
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

/// Keeps a click from activating `hwnd`: a folder's menu beside the first one, which keeps the
/// focus (and with it the keyboard, and the click elsewhere that closes them all).
pub fn never_activate(hwnd: HWND) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(never_activate_proc), 2, 0);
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
pub fn foreground_window() -> HWND {
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }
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
    *WINDOWS_11.get_or_init(|| crate::platform::os_build().is_some_and(|build| build >= 22000))
}

/// The part of the screen windows may use (the taskbar left out) on the monitor nearest `pt`.
pub fn work_area_at(pt: (i32, i32)) -> RECT {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: pt.0, y: pt.1 }, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcWork
}

/// Records the tab `hwnd` shows, whose page must hear when that window moves.
pub fn set_active_controller(hwnd: HWND, controller: Option<ICoreWebView2Controller>) {
    ACTIVE_CONTROLLERS.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(h, _)| *h != hwnd);
        if let Some(controller) = controller {
            c.push((hwnd, controller));
        }
    });
}

/// Drops what this module remembers about a browser window that is closing.
pub fn forget_window(hwnd: HWND) {
    crate::app::tab_drag::cancel(hwnd);
    set_active_controller(hwnd, None);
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

pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Prepares the Slint top-level window for hosting WebView2 child windows.
pub fn prepare_main_window(hwnd: HWND) {
    unsafe {
        // Keep Slint's software renderer from painting over the WebView child windows.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        if style & WS_CLIPCHILDREN.0 as isize == 0 {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        }
        let _ = SetWindowSubclass(hwnd, Some(subclass_proc), 1, 0);
    }
    set_window_icon(hwnd);
}

/// Points the window (title bar and Alt+Tab) at the icon embedded in the executable. Without this
/// the window shows Windows' default application icon even though the .exe itself has one.
fn set_window_icon(hwnd: HWND) {
    // MAKEINTRESOURCE(1): resource ids travel in the pointer's address, matching
    // `1 ICON "icon.ico"` in assets/tachyon.rc. It is an id, never dereferenced.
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

/// Forces a full repaint of the window and its children.
pub fn repaint_all(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::{
        RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
    };
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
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
    _data: usize,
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
    // menu is open the moves go to the menu's window. The click that closes a tab's menu by landing
    // on another tab was taken as a press on the first tab, and the move that followed as a drag:
    // the two tabs swapped. Hand winit the click's own position first; a move to where the cursor
    // already is raises no event, so ordinary clicks are unaffected.
    if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        unsafe { DefSubclassProc(hwnd, WM_MOUSEMOVE, wparam, lparam) };
    }
    match msg {
        // The pointer can already be over a strip before the first WM_MOVING. Wait
        // until Windows has actually started the move before hiding anything.
        WM_ENTERSIZEMOVE => crate::app::tab_drag::moving(hwnd),
        // WebView2 positions its own popups (<select> lists, context menus) relative to the
        // parent window, so it must hear about moves.
        WM_MOVE | WM_MOVING => {
            if msg == WM_MOVING {
                crate::app::tab_drag::moving(hwnd);
            }
            ACTIVE_CONTROLLERS.with(|c| {
                if let Ok(c) = c.try_borrow() {
                    if let Some((_, controller)) = c.iter().find(|(h, _)| *h == hwnd) {
                        let _ = unsafe { controller.NotifyParentWindowPositionChanged() };
                    }
                }
            });
        }
        // A window drag ended: a window that a tab drag was carrying may have been dropped on
        // another window's tab strip.
        WM_EXITSIZEMOVE => crate::app::tab_drag::ended(hwnd),
        // Windows wants a part of the window painted that something covered, usually a WebView
        // that just moved away. Slint only redraws what it changed itself, so whatever it drew
        // under that WebView never reached the screen: have it draw everything again. winit's
        // own redraw requests carry no update region, so this doesn't feed on itself.
        WM_PAINT => unsafe {
            if GetUpdateRect(hwnd, None, false).as_bool() {
                crate::app::post(crate::app::Event::RepaintAll(hwnd));
            }
        },
        // Restoring or resizing can leave the software-rendered chrome stale next to the native
        // child window, so repaint everything.
        WM_SIZE => {
            const SIZE_MINIMIZED: usize = 1;
            crate::app::post(crate::app::Event::HomePaused(
                hwnd,
                wparam.0 == SIZE_MINIMIZED,
            ));
            if wparam.0 != SIZE_MINIMIZED {
                repaint_all(hwnd);
            }
        }
        // A click on the Slint UI while the page has keyboard focus: take the focus back,
        // otherwise typing into the address bar would go to the web page. Only a left click: the
        // focus would land in the address bar, so a tab's or bookmark's menu (right) or closing
        // a tab (middle) would leave the page unable to type into. Like Chrome, those keep the
        // focus where it is; the address bar's own menu takes it itself.
        WM_LBUTTONDOWN => unsafe {
            set_page_focus(hwnd, HWND::default());
            if GetFocus() != hwnd {
                let _ = SetFocus(Some(hwnd));
            }
        },
        // A press in a web page lands on WebView2's windows, which belong to another process; this
        // is the only word of it we get, and it comes while the button is still down.
        WM_PARENTNOTIFY => {
            let event = (wparam.0 & 0xFFFF) as u32;
            if matches!(
                event,
                WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN | WM_XBUTTONDOWN
            ) {
                // The physical key, read now: Ctrl goes to the page's window in WebView2's process,
                // so this thread's own key state need not have seen it.
                let ctrl = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } < 0;
                let background = event == WM_MBUTTONDOWN || (event == WM_LBUTTONDOWN && ctrl);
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
            } else {
                // Which window the user is in: where new tabs, links from other apps and agent
                // tabs open.
                crate::app::post(crate::app::Event::WindowActivated(hwnd));
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                restore_page_focus(hwnd);
                return result;
            }
        },
        // Slint's editing shortcuts only match lower-case letters, and with Caps Lock on winit
        // reports Ctrl+V as "V", so copy/paste did nothing in every text field (with IME, Caps
        // Lock is how English gets typed). Hide the toggle while winit reads the key.
        WM_KEYDOWN | WM_KEYUP => unsafe {
            let down = |vk: u16| GetKeyState(vk as i32) < 0;
            if down(VK_CONTROL.0) && !down(VK_MENU.0) && GetKeyState(VK_CAPITAL.0 as i32) & 1 != 0 {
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

/// What decides whether Windows lists the window (taskbar, Alt+Tab, Task Manager's Apps): shown,
/// minimized, cloaked, owned, tool window, on a monitor. Logged when it changes, so a window that
/// "disappears" leaves a trace.
pub fn window_state(hwnd: HWND) -> String {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowRect, IsIconic, IsZoomed, GWL_EXSTYLE, GW_OWNER,
    };
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        let owner = GetWindow(hwnd, GW_OWNER).map_or(std::ptr::null_mut(), |h| h.0);
        format!(
            "visible={} minimized={} maximized={} cloaked={cloaked} on_monitor={} owner={owner:?} style={:#x} exstyle={:#x} rect=({},{})-({},{})",
            IsWindowVisible(hwnd).as_bool() as u8,
            IsIconic(hwnd).as_bool() as u8,
            IsZoomed(hwnd).as_bool() as u8,
            !MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_invalid() as u8,
            GetWindowLongPtrW(hwnd, GWL_STYLE),
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
        )
    }
}

/// Restores the window if it is minimized and puts it in front. Only works while we may take the
/// foreground, e.g. right after a second launch allowed it. Returns whether Windows let us.
pub fn bring_to_front(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd).as_bool()
    }
}

/// Whether a window the page asks for now comes from a middle or Ctrl click: the last press in a
/// page was one, moments ago. Asking whether the button or Ctrl is down does not work, because
/// Chromium opens the link once the button comes back up, and the request reaches us later still;
/// pages that open the window themselves on the press were the only ones that got a background
/// tab. The time limit keeps such a press on nothing from turning a later Enter on a link into one.
pub fn page_background_click() -> bool {
    PAGE_PRESS
        .get()
        .is_some_and(|(background, at)| background && at.elapsed() < Duration::from_secs(2))
}

/// Moves keyboard focus from the web page back to the Slint window.
pub fn focus_main_window(hwnd: HWND) {
    set_page_focus(hwnd, HWND::default());
    unsafe {
        if GetFocus() != hwnd {
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// Gives focus back to the page window that had it when the window was deactivated, if focus is
/// now on the window itself and that page is still alive and shown (the same tab). Also called
/// after restoring from minimized, because the page is hidden while minimized and only comes
/// back after activation.
pub fn restore_page_focus(hwnd: HWND) {
    unsafe {
        let page = page_focus(hwnd);
        if GetFocus() == hwnd && IsChild(hwnd, page).as_bool() && IsWindowVisible(page).as_bool() {
            let _ = SetFocus(Some(page));
        }
    }
}

/// Turns input to a window (its WebViews included) off while a dialog of its is up, and back on.
/// Enabling it before the dialog hides is what makes Windows activate it again afterwards.
pub fn set_enabled(hwnd: HWND, enabled: bool) {
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(hwnd, enabled);
    }
}

/// The mouse pointer and a window's rectangle, in screen pixels.
pub fn cursor_and_window_rect(hwnd: HWND) -> ((i32, i32), RECT) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
    let (mut pt, mut rect) = (POINT::default(), RECT::default());
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = GetWindowRect(hwnd, &mut rect);
    }
    ((pt.x, pt.y), rect)
}

/// Opens a folder or file with its default application (Explorer for folders).
pub fn shell_open(path: &std::path::Path) {
    let target = HSTRING::from(path.as_os_str());
    unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// The mouse pointer, in screen pixels.
pub fn cursor_pos() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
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
pub fn client_origin_and_width(hwnd: HWND) -> ((i32, i32), i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let (mut origin, mut rect) = (POINT::default(), RECT::default());
    unsafe {
        let _ = ClientToScreen(hwnd, &mut origin);
        let _ = GetClientRect(hwnd, &mut rect);
    }
    ((origin.x, origin.y), rect.right - rect.left)
}

/// Keep the native move loop running but let the destination show through while its
/// strip previews the incoming tab. Hiding the HWND would end the drag.
pub fn cloak_drag(hwnd: HWND, cloak: bool) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    let value = windows::core::BOOL::from(cloak);
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            std::ptr::from_ref(&value).cast(),
            std::mem::size_of_val(&value) as u32,
        )
    }
}

/// The window the user sees at `pt`, looking below `above` in the z-order: another
/// app's window in between hides ours, and a minimized one is not there.
pub fn window_below(pt: (i32, i32), above: HWND) -> Option<HWND> {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowRect, IsIconic, GW_HWNDNEXT,
    };
    let mut next = unsafe { GetWindow(above, GW_HWNDNEXT) };
    while let Ok(hwnd) = next {
        if hwnd.is_invalid() {
            break;
        }
        unsafe {
            let mut rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rect);
            let inside =
                pt.0 >= rect.left && pt.0 < rect.right && pt.1 >= rect.top && pt.1 < rect.bottom;
            if inside && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                let mut cloaked = 0u32;
                let _ = DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast(),
                    4,
                );
                if cloaked == 0 {
                    return Some(hwnd);
                }
            }
            next = GetWindow(hwnd, GW_HWNDNEXT);
        }
    }
    None
}
