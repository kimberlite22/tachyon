//! Dragging tabs: where a tab dragged along its strip lands, and a tab carried in its own window
//! over another window's strip.
//!
//! Windows runs its own message loop during a title-bar move. Slint timers (including
//! the app queue and redraw throttle) may not run until the button comes up. Keep just
//! the preview here and queue the actual tab transfer once the move has ended.

use super::*;
use slint::winit_030::WinitWindowAccessor;

/// A tab's slot on the strip at rest, as the strip lays it out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Place {
    pub x: f32,
    pub w: f32,
    pub pinned: bool,
    /// The agent group it belongs to (`TabData::group_id`), 0 for the user's tabs.
    pub group: i32,
    /// In a group's band: the index of the band's first tab.
    pub run: Option<usize>,
    /// The chip's slot in front of it, on a band's first tab.
    pub chip: f32,
}

impl Place {
    fn of(row: &TabData, x: f32, w: f32) -> Self {
        Self {
            x,
            w,
            pinned: row.pinned,
            group: row.group_id,
            run: row.grouped.then_some(row.group_first.max(0) as usize),
            chip: if row.group_start { row.chip_w } else { 0.0 },
        }
    }
}

/// Whether a tab of `group` may sit between `left` and `right`: never inside another group's
/// band, as agent_groups::may_sit.
fn may_sit(places: &[Place], left: Option<usize>, right: Option<usize>, group: i32) -> bool {
    let run = |i: Option<usize>| i.and_then(|i| places.get(i)?.run);
    match (run(left), run(right)) {
        (Some(a), Some(b)) if a == b => group != 0 && places[a].group == group,
        _ => true,
    }
}

/// Where tab `d`, dragged along its strip with its left edge at `x`, lands: of the slots it may
/// take, the one that would put it nearest to where it is held, and where that slot starts.
/// Pinned tabs stay among the pinned and the rest after them, as in Chrome, and no tab lands
/// inside another group's band: it passes the band whole.
pub(super) fn landing(places: &[Place], d: usize, x: f32) -> (usize, f32) {
    let n = places.len();
    let Some(&me) = places.get(d) else {
        return (d, x);
    };
    let pins = places.iter().take_while(|p| p.pinned).count();
    let range = if me.pinned { 0..pins } else { pins..n };
    // A group's only tab carries the group's chip along, and leaves its room too.
    let own_chip = if me.run == Some(d) && places.get(d + 1).is_none_or(|p| p.run != Some(d)) {
        me.chip
    } else {
        0.0
    };
    let gap = me.w + own_chip;
    let joins = |i: usize| {
        !me.pinned && me.group != 0 && places[i].run.is_some() && places[i].group == me.group
    };
    let mut best = (d, me.x, (x - me.x).abs());
    for p in range.filter(|&p| p != d) {
        let (left, right) = if p > d {
            (Some(p), Some(p + 1).filter(|&i| i < n))
        } else {
            (p.checked_sub(1), Some(p))
        };
        if !may_sit(places, left, right, me.group) {
            continue;
        }
        let slot = places[p];
        let at = own_chip
            + if p > d {
                // After tab p, which closes up the room; a band of its own group starting there
                // takes it in as its first tab, behind the chip.
                let chip = right.filter(|&i| joins(i)).map_or(0.0, |i| places[i].chip);
                slot.x + slot.w - gap + chip
            } else if joins(p) {
                slot.x
            } else {
                // Where tab p starts, before its chip.
                slot.x - slot.chip
            };
        let distance = (x - at).abs();
        if distance < best.2 {
            best = (p, at, distance);
        }
    }
    (best.0, best.1)
}

/// Where a tab from another window lands on a strip when the pointer holds it at `x`: of the
/// slots it may take, the one whose middle is nearest the pointer. `slot_x` is where it would
/// start in each slot, `w` how wide it would be.
pub(super) fn arrival(
    places: &[Place],
    pinned: bool,
    group: i32,
    x: f32,
    slot_x: impl Fn(usize) -> f32,
    w: f32,
) -> usize {
    let n = places.len();
    let pins = places.iter().take_while(|p| p.pinned).count();
    let range = if pinned { 0..=pins } else { pins..=n };
    let off = |q: usize| (x - slot_x(q) - w / 2.0).abs();
    range
        .filter(|&q| pinned || may_sit(places, q.checked_sub(1), Some(q).filter(|&q| q < n), group))
        .min_by(|&a, &b| off(a).total_cmp(&off(b)))
        .unwrap_or(if pinned { pins } else { n })
}

/// The strip's tabs at rest, read from `ui`.
fn places(ui: &AppWindow) -> Vec<Place> {
    let rows = ui.get_tabs();
    (0..rows.row_count())
        .filter_map(|i| {
            let row = rows.row_data(i)?;
            let at = i as i32;
            Some(Place::of(
                &row,
                ui.invoke_tab_slot_x(at),
                ui.invoke_tab_slot_w(at),
            ))
        })
        .collect()
}

/// Answers the strip's tab-landing() while a tab is dragged along it.
pub(super) fn connect(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_tab_landing(move |d, x| {
        let Some(ui) = weak.upgrade() else {
            return TabLanding { index: d, x };
        };
        let (index, x) = landing(&places(&ui), d.max(0) as usize, x);
        TabLanding {
            index: index as i32,
            x,
        }
    });
}

/// Where the tab `data` from another window, held at (x, y) in `ui`'s window in logical pixels,
/// would land on its strip; None when it is not over the strip.
pub(super) fn arrival_at(ui: &AppWindow, x: f32, y: f32, data: &TabData) -> Option<usize> {
    if !ui.invoke_over_tab_strip(x, y) {
        return None;
    }
    let rows = ui.get_tabs();
    let places: Vec<Place> = (0..rows.row_count())
        .filter_map(|i| Some(Place::of(&rows.row_data(i)?, 0.0, 0.0)))
        .collect();
    let (pinned, group) = (data.pinned, data.group_id);
    let w = ui.invoke_tab_arrival_w(pinned);
    let slot_x = |q: usize| ui.invoke_tab_arrival_x(q as i32, pinned, group);
    Some(arrival(&places, pinned, group, x, slot_x, w))
}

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
        let at = arrival_at(
            &ui,
            (pt.0 - left) as f32 / scale,
            (pt.1 - top) as f32 / scale,
            &self.data,
        )?;
        Some((hwnd, at))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Four tabs 100px wide: a user's tab, an agent group of two (7) behind a 20px chip, and
    /// another user's tab.
    fn strip() -> Vec<Place> {
        let tab = |x, group, run, chip| Place {
            x,
            w: 100.0,
            pinned: false,
            group,
            run,
            chip,
        };
        vec![
            tab(0.0, 0, None, 0.0),
            tab(120.0, 7, Some(1), 20.0),
            tab(220.0, 7, Some(1), 0.0),
            tab(320.0, 0, None, 0.0),
        ]
    }

    #[test]
    fn a_dragged_tab_passes_a_group_whole_and_its_own_tabs_move_freely() {
        let places = strip();
        // Held over the group, the user's tab lands after it, never between its tabs.
        assert_eq!(landing(&places, 0, 150.0), (2, 220.0));
        assert_eq!(landing(&places, 0, 60.0), (0, 0.0));
        // A group's tab moves within it, and out of it.
        assert_eq!(landing(&places, 1, 230.0), (2, 220.0));
        assert_eq!(landing(&places, 2, 0.0), (0, 0.0));
        // The user's last tab dropped just right of the first lands before the group's chip.
        assert_eq!(landing(&places, 3, 110.0), (1, 100.0));
    }

    #[test]
    fn a_group_s_only_tab_carries_its_chip() {
        let mut places = strip();
        places.remove(2);
        places[2].x = 220.0;
        // A group of one at 120, behind its chip from 100: moved past the last tab, that tab
        // closes up to 100 and the chip follows it, so the group's tab starts at 220.
        assert_eq!(landing(&places, 1, 230.0), (2, 220.0));
    }

    #[test]
    fn a_tab_from_another_window_lands_beside_a_group_or_in_its_own() {
        let places = strip();
        let slot_x = |q: usize| q as f32 * 100.0;
        // Between the group's tabs only for one of its own.
        assert_eq!(arrival(&places, false, 0, 260.0, slot_x, 100.0), 3);
        assert_eq!(arrival(&places, false, 7, 260.0, slot_x, 100.0), 2);
        assert_eq!(arrival(&places, false, 0, 150.0, slot_x, 100.0), 1);
        assert_eq!(arrival(&places, false, 0, 1000.0, slot_x, 100.0), 4);
    }
}
