//! Tachyon's own menu window: the ⋮ menu in the browser's look instead of a native Windows menu.
//! It is a small window of its own, owned by the browser window it opens over, because that
//! window's web page covers anything Slint draws inside it.

use super::*;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};

/// A press outside the menu closes it. When that press was on the button the menu hangs from,
/// the click it ends in must not open the menu again: the button toggles, as Chrome's does.
const TOGGLE_GRACE: Duration = Duration::from_millis(800);

/// How far below its button the menu hangs, in logical pixels.
const GAP: f32 = 4.0;

#[derive(Default)]
pub(super) struct Menu {
    /// Made on first use and kept, hidden, for the next time.
    window: Option<MenuWindow>,
    /// The browser window that owns `window`. Windows keeps an owned window above its own owner
    /// only, so the menu is made again for another window.
    owner: Option<HWND>,
    entries: Rc<VecModel<MenuEntry>>,
    /// The button the menu last opened from (screen pixels) and the scale of the window it opened
    /// over: the menu is placed again from these whenever its size changes.
    anchor: Rc<Cell<Option<(RECT, f32)>>>,
    /// The window the menu is open over: its picks act there.
    pub(super) over: WinId,
    open: bool,
    /// When a press outside closed the menu, the window it was open over, and where the press was.
    closed_by_press: Option<(Instant, WinId, (i32, i32))>,
}

/// Why the menu went away with nothing picked.
#[derive(Clone, Copy, Debug)]
pub enum Dismissal {
    /// Escape, Alt, F10 or Alt+F4: the browser window takes the keyboard back.
    Key,
    /// The focus went elsewhere (a click, Alt+Tab, the Windows key) and stays where it went.
    /// Where the pointer was pressed, if a press took it.
    FocusLost(Option<(i32, i32)>),
}

/// What a line of the ⋮ menu does. Its id in the menu is its place in `ALL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MainAction {
    NewTab,
    NewPrivateTab,
    History,
    Downloads,
    Bookmarks,
    BookmarksBar,
    ReopenClosedTab,
    FullScreen,
    DevTools,
    ReloadTheme,
    Passwords,
    Extensions,
    Import,
    Settings,
    Restart,
    Exit,
}

impl MainAction {
    pub(super) const ALL: [MainAction; 16] = [
        Self::NewTab,
        Self::NewPrivateTab,
        Self::History,
        Self::Downloads,
        Self::Bookmarks,
        Self::BookmarksBar,
        Self::ReopenClosedTab,
        Self::FullScreen,
        Self::DevTools,
        Self::ReloadTheme,
        Self::Passwords,
        Self::Extensions,
        Self::Import,
        Self::Settings,
        Self::Restart,
        Self::Exit,
    ];

    pub(super) fn from_id(id: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(id).ok()?).copied()
    }
}

/// The ⋮ menu's lines: whether the bookmarks bar shows, a closed tab can come back, and a
/// restart is under way.
pub(super) fn main_menu_entries(bar: bool, can_reopen: bool, restarting: bool) -> Vec<MenuEntry> {
    use MainAction as A;
    let item = |action: A, label: &str, shortcut: &str, icon: &str| {
        line(action as i32, label, shortcut, icon)
    };
    let mut bookmarks_bar = item(A::BookmarksBar, "Bookmarks bar", "", "bookmarks-bar");
    bookmarks_bar.toggle = true;
    bookmarks_bar.checked = bar;
    let mut reopen = item(
        A::ReopenClosedTab,
        "Reopen closed tab",
        "Ctrl+Shift+T",
        "reopen",
    );
    reopen.enabled = can_reopen;
    // Reopens on the newest build of main, as the settings page's Restart does.
    let mut restart = item(A::Restart, "Restart", "", "reload");
    if restarting {
        restart.label = "Restarting".into();
        restart.enabled = false;
    }
    vec![
        item(A::NewTab, "New tab", "Ctrl+T", "tab"),
        item(
            A::NewPrivateTab,
            "New private tab",
            "Ctrl+Shift+N",
            "private",
        ),
        gap(),
        item(A::History, "History", "Ctrl+H", "history"),
        item(A::Downloads, "Downloads", "Ctrl+J", "download"),
        item(A::Bookmarks, "Bookmarks", "Ctrl+Shift+O", "bookmarks"),
        bookmarks_bar,
        reopen,
        gap(),
        item(A::FullScreen, "Full screen", "F11", "fullscreen"),
        item(A::DevTools, "DevTools", "F12", "code"),
        item(A::ReloadTheme, "Reload theme", "Ctrl+Alt+R", "palette"),
        gap(),
        item(A::Passwords, "Passwords", "", "key"),
        item(A::Extensions, "Extensions", "", "puzzle"),
        item(A::Import, "Import from another browser", "", "import"),
        item(A::Settings, "Settings", "", "tune"),
        gap(),
        restart,
        item(A::Exit, "Exit", "", "power"),
    ]
}

/// A line of a menu. `icon` names a glyph MenuRow knows.
pub(super) fn line(id: i32, label: &str, shortcut: &str, icon: &str) -> MenuEntry {
    MenuEntry {
        id,
        label: label.into(),
        shortcut: shortcut.into(),
        icon: icon.into(),
        enabled: true,
        ..Default::default()
    }
}

/// The gap between two groups of lines.
pub(super) fn gap() -> MenuEntry {
    MenuEntry {
        separator: true,
        ..Default::default()
    }
}

/// The line a key moves the highlight to from line `from` (-1: none). "down" and "up" go to the
/// next or previous line that can be picked, round from the end to the start; "first" and
/// "last" to either end; a typed letter or digit to the next line whose name starts with it.
/// Anything else leaves the highlight where it is.
pub(super) fn step(entries: &[MenuEntry], from: i32, key: &str) -> i32 {
    let pickable: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.enabled && !e.separator)
        .map(|(i, _)| i)
        .collect();
    let (Some(&first), Some(&last)) = (pickable.first(), pickable.last()) else {
        return -1;
    };
    let from_line = usize::try_from(from).ok();
    let after = |i: usize| from_line.is_none_or(|f| i > f);
    let before = |i: usize| from_line.is_none_or(|f| i < f);
    let to = match key {
        "down" => pickable
            .iter()
            .copied()
            .find(|&i| after(i))
            .unwrap_or(first),
        "up" => pickable
            .iter()
            .rev()
            .copied()
            .find(|&i| before(i))
            .unwrap_or(last),
        "first" => first,
        "last" => last,
        typed => {
            let mut chars = typed.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return from;
            };
            if !c.is_alphanumeric() {
                return from;
            }
            let c: String = c.to_lowercase().collect();
            let starts = |i: usize| entries[i].label.to_lowercase().starts_with(&c);
            let next = pickable.iter().copied().find(|&i| after(i) && starts(i));
            match next.or_else(|| pickable.iter().copied().find(|&i| starts(i))) {
                Some(i) => i,
                None => return from,
            }
        }
    };
    to as i32
}

/// A color as the three bytes a window border takes.
pub(super) fn rgb(color: Color) -> (u8, u8, u8) {
    (color.red(), color.green(), color.blue())
}

/// Where a menu `w` by `h` hanging from `button` goes: its right edge on the button's, `gap`
/// below it, kept inside `area`, and above the button when there is no room below.
pub(super) fn position(button: RECT, (w, h): (i32, i32), gap: i32, area: RECT) -> (i32, i32) {
    let x = (button.right - w).min(area.right - w).max(area.left);
    let mut y = button.bottom + gap;
    if y + h > area.bottom {
        y = (button.top - gap - h).max(area.top);
    }
    (x, y)
}

/// Places `window` under `button` at the size its lines need now, on the button's monitor.
fn place(window: &MenuWindow, button: RECT, scale: f32) {
    let size = (
        (window.get_natural_width() * scale).round() as i32,
        (window.get_natural_height() * scale).round() as i32,
    );
    let gap = (GAP * scale).round() as i32;
    let area = win::work_area_at((button.right, button.bottom));
    let (x, y) = position(button, size, gap, area);
    window
        .window()
        .set_position(slint::PhysicalPosition::new(x, y));
}

impl Menu {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// The menu window, once made.
    pub(super) fn window(&self) -> Option<&MenuWindow> {
        self.window.as_ref()
    }

    /// Whether a click on window `over`'s ⋮ `button` belongs to the press that just closed the
    /// menu over that window.
    pub(super) fn press_closed_it(&self, over: WinId, button: RECT) -> bool {
        self.closed_by_press.is_some_and(|(at, win, (x, y))| {
            at.elapsed() < TOGGLE_GRACE
                && win == over
                && (button.left..button.right).contains(&x)
                && (button.top..button.bottom).contains(&y)
        })
    }

    /// Makes the window over `owner` if it is not made yet, its border in `border`.
    pub(super) fn prepare(&mut self, owner: HWND, border: (u8, u8, u8)) -> bool {
        if self.owner != Some(owner) {
            self.hide();
            self.window = None;
        }
        if self.window.is_some() {
            return true;
        }
        win::own_later_windows(owner);
        let window = match win::make_menu(border, MenuWindow::new) {
            Ok(window) => window,
            Err(e) => {
                log!("cannot create the menu window: {e}");
                return false;
            }
        };
        window.set_entries(ModelRc::from(self.entries.clone()));
        let entries = self.entries.clone();
        window.on_picked(move |i| {
            if let Some(e) = entries.row_data(i.max(0) as usize) {
                if e.enabled && !e.separator {
                    post(Event::Ui(ANY_WINDOW, UiEvent::MenuPicked(e.id)));
                }
            }
        });
        let entries = self.entries.clone();
        window.on_step(move |key, from| {
            let entries: Vec<MenuEntry> = entries.iter().collect();
            step(&entries, from, &key)
        });
        let dismiss = |how| post(Event::Ui(ANY_WINDOW, UiEvent::MenuDismissed(how)));
        window.on_dismissed(move || dismiss(Dismissal::Key));
        // Slint makes the lines only as the window shows, so until then they measure as empty
        // and the menu as narrow as it can be. Their real size comes in here, still before the
        // window shows; placed by the first size, the menu would grow to the right past ⋮.
        let anchor = self.anchor.clone();
        let menu = window.as_weak();
        window.on_size_changed(move || {
            if let (Some(menu), Some((button, scale))) = (menu.upgrade(), anchor.get()) {
                place(&menu, button, scale);
            }
        });
        // Alt+F4 on the menu closes only the menu.
        window.window().on_close_requested(move || {
            dismiss(Dismissal::Key);
            slint::CloseRequestResponse::KeepWindowShown
        });
        // Anything that takes the focus away closes the menu, as it closes a native one. Where
        // the pointer was pressed decides whether that click goes on to open the menu again.
        window.window().on_winit_window_event(move |_, event| {
            if let WindowEvent::Focused(false) = event {
                let press = win::primary_button_down().then(win::cursor_pos);
                dismiss(Dismissal::FocusLost(press));
            }
            EventResult::Propagate
        });
        self.window = Some(window);
        self.owner = Some(owner);
        true
    }

    /// Shows the lines `entries` hanging from `button` (screen pixels), right edges lined up, over
    /// the window `over`. `scale` is that window's: the menu opens on its monitor.
    pub(super) fn show(
        &mut self,
        over: WinId,
        button: RECT,
        scale: f32,
        entries: Vec<MenuEntry>,
        border: (u8, u8, u8),
    ) {
        let Some(window) = &self.window else { return };
        self.entries.set_vec(entries);
        window.set_highlighted(-1);
        window.set_outline(!win::draws_menu_frame());
        win::set_menu_border(window.window(), border);
        // Placed now for when its size stays as it was, and again from size-changed if not.
        self.anchor.set(Some((button, scale)));
        place(window, button, scale);
        if let Err(e) = window.show() {
            log!("cannot show the menu: {e}");
            return;
        }
        window.invoke_begin();
        self.over = over;
        self.open = true;
        self.closed_by_press = None;
    }

    /// Closes the menu after a pick, Escape or a click on ⋮: the browser window takes the
    /// keyboard back, as it does from a native menu.
    pub(super) fn close(&mut self) {
        if self.hide() {
            if let Some(owner) = self.owner {
                win::bring_to_front(owner);
            }
        }
    }

    /// Hides the menu. False if it was not open.
    fn hide(&mut self) -> bool {
        if !std::mem::take(&mut self.open) {
            return false;
        }
        if let Some(window) = &self.window {
            let _ = window.hide();
        }
        true
    }

    /// The menu went away with nothing picked.
    pub(super) fn dismissed(&mut self, how: Dismissal) {
        match how {
            Dismissal::Key => self.close(),
            Dismissal::FocusLost(press) => {
                if self.hide() {
                    self.closed_by_press = press.map(|at| (Instant::now(), self.over, at));
                }
            }
        }
    }

    /// Flips line `id`'s switch to `on`, keeping the menu open.
    pub(super) fn set_checked(&self, id: i32, on: bool) {
        for i in 0..self.entries.row_count() {
            if let Some(mut e) = self.entries.row_data(i) {
                if e.id == id && e.toggle {
                    e.checked = on;
                    self.entries.set_row_data(i, e);
                }
            }
        }
    }

    /// Windows destroys a window's owned windows with it: let Slint close the menu first.
    pub(super) fn forget_owner(&mut self, hwnd: HWND) {
        if self.owner == Some(hwnd) {
            self.open = false;
            self.window = None;
            self.owner = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<MenuEntry> {
        let mut off = line(3, "Reopen closed tab", "", "");
        off.enabled = false;
        vec![
            line(0, "New tab", "", ""),
            line(1, "New private tab", "", ""),
            gap(),
            line(2, "History", "", ""),
            off,
            gap(),
            line(4, "Exit", "", ""),
        ]
    }

    #[test]
    fn arrows_skip_gaps_and_lines_that_cannot_be_picked() {
        let e = entries();
        assert_eq!(step(&e, -1, "down"), 0);
        assert_eq!(step(&e, 1, "down"), 3);
        assert_eq!(step(&e, 3, "down"), 6);
        assert_eq!(step(&e, 6, "down"), 0);
        assert_eq!(step(&e, -1, "up"), 6);
        assert_eq!(step(&e, 6, "up"), 3);
        assert_eq!(step(&e, 0, "up"), 6);
        assert_eq!(step(&e, 3, "first"), 0);
        assert_eq!(step(&e, 0, "last"), 6);
    }

    #[test]
    fn a_typed_letter_goes_to_the_next_line_starting_with_it() {
        let e = entries();
        assert_eq!(step(&e, -1, "n"), 0);
        assert_eq!(step(&e, 0, "N"), 1);
        assert_eq!(step(&e, 1, "n"), 0);
        assert_eq!(step(&e, -1, "e"), 6);
        // Only a line that can be picked, and only a letter or digit.
        assert_eq!(step(&e, 0, "r"), 0);
        assert_eq!(step(&e, 1, "\u{1b}"), 1);
        assert_eq!(step(&e, 1, "ab"), 1);
        assert_eq!(step(&e, 1, "x"), 1);
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn the_menu_hangs_left_from_its_button_and_stays_on_the_monitor() {
        let area = rect(0, 0, 1920, 1040);
        let button = rect(1400, 36, 1432, 68);
        // Right edges lined up, just below the button.
        assert_eq!(position(button, (295, 600), 4, area), (1137, 72));
        // Wider than the room left of the button: kept on the monitor.
        assert_eq!(
            position(rect(100, 36, 132, 68), (295, 600), 4, area),
            (0, 72)
        );
        // Taller than the room below: above the button instead.
        assert_eq!(
            position(rect(1400, 900, 1432, 932), (295, 600), 4, area),
            (1137, 296)
        );
        // A monitor left of the main one.
        let left = rect(-1920, 0, 0, 1040);
        assert_eq!(
            position(rect(-40, 36, -8, 68), (295, 600), 4, left),
            (-303, 72)
        );
    }

    #[test]
    fn a_menu_with_nothing_to_pick_has_no_highlight() {
        let mut only = line(0, "Restarting", "", "");
        only.enabled = false;
        assert_eq!(step(&[gap(), only], -1, "down"), -1);
        assert_eq!(step(&[], 2, "e"), -1);
    }
}
