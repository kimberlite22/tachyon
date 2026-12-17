//! Windows runs its own message loop during a title-bar move. Slint timers (including
//! the app queue and redraw throttle) may not run until the button comes up. Keep just
//! the preview here and queue the actual tab transfer once the move has ended.

use super::*;
use slint::winit_030::WinitWindowAccessor;

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
}

struct Drag {
    source: NativeWindow,
    #[cfg(unix)]
    source_ui: slint::Weak<AppWindow>,
    // The native hit test needs contiguous handles on each pointer update.
    #[cfg(unix)]
    target_windows: Vec<NativeWindow>,
    tab: TabId,
    data: TabData,
    targets: Vec<(NativeWindow, slint::Weak<AppWindow>)>,
    preview: Option<(NativeWindow, usize)>,
}

impl Drag {
    fn target(&self) -> Option<(NativeWindow, usize)> {
        if self.targets.is_empty() {
            return None;
        }
        let pt = win::cursor_pos();
        #[cfg(windows)]
        let hwnd = win::window_below(pt, self.source)?;
        #[cfg(unix)]
        let hwnd = win::our_window_at(pt, self.source, &self.target_windows)?;
        let ui = self.window(hwnd)?;
        let ((left, top), _) = win::client_origin_and_width(hwnd);
        let scale = ui.window().scale_factor();
        let at = ui.invoke_tab_drop_index(
            (pt.0 - left) as f32 / scale,
            (pt.1 - top) as f32 / scale,
            self.data.pinned,
        );
        Some((hwnd, usize::try_from(at).ok()?))
    }

    fn window(&self, hwnd: NativeWindow) -> Option<AppWindow> {
        self.targets.iter().find(|(h, _)| *h == hwnd)?.1.upgrade()
    }

    fn show(&mut self, next: Option<(NativeWindow, usize)>) {
        if self.preview == next {
            return;
        }
        let old = self.preview.take();
        if let Some((hwnd, _)) = old {
            if next.is_none_or(|(h, _)| h != hwnd) {
                if let Some(ui) = self.window(hwnd) {
                    ui.set_incoming_index(-1);
                    ui.set_incoming_tab(TabData::default());
                    ui.window().with_winit_window(|w| w.request_redraw());
                }
            }
        }
        if let Some((hwnd, at)) = next {
            if let Some(ui) = self.window(hwnd) {
                ui.set_incoming_tab(self.data.clone());
                ui.set_incoming_index(at as i32);
                ui.window().with_winit_window(|w| w.request_redraw());
                self.preview = next;
            }
        }
        if old.is_some() != self.preview.is_some() {
            #[cfg(windows)]
            if let Err(e) = win::cloak_drag(self.source, self.preview.is_some()) {
                log!("cannot change window visibility during tab drag: {e}");
            }
            // On Unix we track the pointer independently of the original window.
            #[cfg(unix)]
            if let Some(ui) = self.source_ui.upgrade() {
                ui.window()
                    .with_winit_window(|w| w.set_visible(self.preview.is_none()));
            }
        }
    }

    fn commit(&self) {
        if let Some((target, at)) = self.target() {
            post(Event::DropTab(self.source, self.tab, target, at));
        }
    }
}

impl Drop for Drag {
    fn drop(&mut self) {
        self.show(None);
    }
}

pub(crate) fn moving(hwnd: NativeWindow) {
    DRAG.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return;
        };
        if let Some(drag) = state.as_mut().filter(|d| d.source == hwnd) {
            drag.show(drag.target());
        }
    });
}

// X11 and Cocoa need the original button-down event for native dragging.
// A newly detached window only exists later, so track it through release.
#[cfg(unix)]
fn follow(source: NativeWindow, offset: (i32, i32)) {
    if !win::primary_button_down() {
        ended(source);
        return;
    }
    let ui = DRAG.with(|state| {
        let state = state.borrow();
        state
            .as_ref()
            .filter(|d| d.source == source)?
            .source_ui
            .upgrade()
    });
    let Some(ui) = ui else { return };
    let (x, y) = win::cursor_pos();
    ui.window()
        .set_position(slint::PhysicalPosition::new(x - offset.0, y - offset.1));
    moving(source);
    slint::Timer::single_shot(Duration::from_millis(16), move || follow(source, offset));
}

fn take(hwnd: NativeWindow) -> Option<Drag> {
    DRAG.with(|cell| {
        let mut state = cell.try_borrow_mut().ok()?;
        state.take_if(|d| d.source == hwnd)
    })
}

pub(crate) fn cancel(hwnd: NativeWindow) {
    drop(take(hwnd));
}

pub(crate) fn ended(hwnd: NativeWindow) {
    if let Some(drag) = take(hwnd) {
        // Escape or losing capture can end a move before the release.
        if !win::primary_button_down() {
            drag.commit();
        }
    }
}

impl App {
    pub(super) fn start_window_drag(&self) {
        let (Some(source), [tab], Some(data)) = (
            self.hwnd,
            self.tabs.as_slice(),
            self.models.tabs.row_data(0),
        ) else {
            return;
        };
        let drag = Drag {
            source,
            #[cfg(unix)]
            source_ui: self.ui.as_weak(),
            #[cfg(unix)]
            target_windows: self.parked.iter().filter_map(|s| s.hwnd).collect(),
            tab: tab.id,
            data,
            targets: self
                .parked
                .iter()
                .filter_map(|s| Some((s.hwnd?, s.ui.as_weak())))
                .collect(),
            preview: None,
        };
        if !win::primary_button_down() {
            // A fast drop can beat creation of the torn-off window.
            drag.commit();
            return;
        }
        DRAG.replace(Some(drag));
        #[cfg(windows)]
        {
            let started = self.ui.window().with_winit_window(|w| w.drag_window());
            if !matches!(started, Some(Ok(()))) {
                cancel(source);
                log!("cannot start tab drag: {started:?}");
            }
        }
        #[cfg(unix)]
        {
            let (x, y) = win::cursor_pos();
            let origin = self.ui.window().position();
            follow(source, (x - origin.x, y - origin.y));
        }
    }

    pub(super) fn drop_tab(&mut self, tab: TabId, hwnd: NativeWindow, at: usize) {
        let [held] = self.tabs.as_slice() else { return };
        let Some(target) = self.parked.iter().find(|s| s.hwnd == Some(hwnd)) else {
            return;
        };
        if held.id != tab || target.ui.get_fullscreen() {
            return;
        }
        let pins = target.tabs.iter().take_while(|t| t.pinned).count();
        let at = if held.pinned {
            at.min(pins)
        } else {
            at.max(pins)
        };
        let target = target.id;
        // Move the live page before destroying its previous parent window.
        if let Some(view) = &held.view {
            view.set_visibility(PageVisibility::Covered);
            if let Err(e) = view.set_parent(hwnd) {
                log!("cannot drop tab {tab} into window {target}: {e}");
                self.layout_views();
                return;
            }
        }
        log!("tab {tab}: dropped into window {target}");
        let tab = self.tabs.remove(0);
        self.focused = target;
        self.drop_window();
        let idx = self.adopt_tab(at, tab);
        win::bring_to_front(hwnd);
        self.activate_for(idx, ResumeCause::UserInput);
    }
}
