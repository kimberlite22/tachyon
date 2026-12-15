//! Windows runs its own message loop during a title-bar move. Slint timers (including
//! the app queue and redraw throttle) may not run until the button comes up. Keep just
//! the preview here and queue the actual tab transfer once the move has ended.

use super::*;
use slint::winit_030::WinitWindowAccessor;

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
}

struct Drag {
    source: HWND,
    tab: TabId,
    data: TabData,
    targets: Vec<(HWND, slint::Weak<AppWindow>)>,
    preview: Option<(HWND, usize)>,
}

impl Drag {
    fn target(&self) -> Option<(HWND, usize)> {
        if self.targets.is_empty() {
            return None;
        }
        let pt = win::cursor_pos();
        let hwnd = win::window_below(pt, self.source)?;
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

    fn window(&self, hwnd: HWND) -> Option<AppWindow> {
        self.targets.iter().find(|(h, _)| *h == hwnd)?.1.upgrade()
    }

    fn show(&mut self, next: Option<(HWND, usize)>) {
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
            if let Err(e) = win::cloak_drag(self.source, self.preview.is_some()) {
                log!("cannot change window visibility during tab drag: {e}");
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

pub(crate) fn moving(hwnd: HWND) {
    DRAG.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return;
        };
        if let Some(drag) = state.as_mut().filter(|d| d.source == hwnd) {
            drag.show(drag.target());
        }
    });
}

fn take(hwnd: HWND) -> Option<Drag> {
    DRAG.with(|cell| {
        let mut state = cell.try_borrow_mut().ok()?;
        state.take_if(|d| d.source == hwnd)
    })
}

pub(crate) fn cancel(hwnd: HWND) {
    drop(take(hwnd));
}

pub(crate) fn ended(hwnd: HWND) {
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
            // A fast drop can beat creation of the torn-off HWND.
            drag.commit();
            return;
        }
        DRAG.replace(Some(drag));
        let started = self.ui.window().with_winit_window(|w| w.drag_window());
        if !matches!(started, Some(Ok(()))) {
            cancel(source);
            log!("cannot start tab drag: {started:?}");
        }
    }

    pub(super) fn drop_tab(&mut self, tab: TabId, hwnd: HWND, at: usize) {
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
            view.set_visible(false);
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
        self.activate(idx);
    }
}
