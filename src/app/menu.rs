//! Tachyon's own menus: the ⋮ menu, the right-click menus and the bookmarks folders, in the
//! browser's look instead of native Windows menus. Each is a small window of its own, owned by the
//! browser window it opens over, because that window's web page covers anything Slint draws inside
//! it. A folder's lines open another such window beside it.
//!
//! Only the first window takes the focus: the ones beside it are shown and clicked without being
//! activated, so the keyboard stays in one place and a click anywhere else closes them all.

use super::*;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};

/// A press outside the menu closes it. When that press was on the button the menu hangs from,
/// the click it ends in must not open the menu again: the button toggles, as Chrome's does.
const TOGGLE_GRACE: Duration = Duration::from_millis(800);
/// How far below its button a menu hangs, in logical pixels.
const GAP: f32 = 4.0;
/// How far a folder's menu reaches back over the menu it opens from, in logical pixels.
const OVERLAP: f32 = 2.0;
/// The space round the lines, and the height of a line and of the gap between groups: as
/// MenuWindow and MenuRow lay them out, in logical pixels.
const PAD: f32 = 6.0;
const LINE: f32 = 32.0;
const SEPARATOR: f32 = 9.0;

/// Defines a menu's actions: a line's id is the action's place in `ALL`.
macro_rules! actions {
    ($(#[$doc:meta])* $name:ident { $($action:ident),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum $name {
            $($action),*
        }

        impl $name {
            pub(super) const ALL: &'static [$name] = &[$($name::$action),*];

            pub(super) fn from_id(id: i32) -> Option<Self> {
                Self::ALL.get(usize::try_from(id).ok()?).copied()
            }

            pub(super) fn id(self) -> i32 {
                self as i32
            }
        }
    };
}

actions! {
    /// The ⋮ menu.
    MainAction {
        NewTab, NewWindow, NewPrivateTab, History, Downloads, Bookmarks, BookmarksBar,
        ReopenClosedTab, Find, Print, FullScreen, DevTools, ReloadTheme, Passwords, Extensions,
        Import, Settings, Restart, Exit,
    }
}

actions! {
    /// A tab's right-click menu.
    TabAction {
        Pin, Duplicate, NewPrivateTab, Reload, Mute, Discard, MoveLeft, MoveRight, MoveToNewWindow,
        Close, CloseOthers, CloseToRight, ReopenClosed, CloseAgentTabs, KeepTab, StopAgent,
    }
}

actions! {
    /// An agent group chip's right-click menu.
    GroupAction { Toggle, Close }
}

actions! {
    /// A bookmarks-bar bookmark's right-click menu.
    BookmarkAction { Open, OpenInNewTab, Edit, Delete, SortBar }
}

actions! {
    /// A bookmarks-bar folder's right-click menu.
    FolderAction { SortFolder, SortBar }
}

actions! {
    /// The address bar's right-click menu.
    AddressAction { Undo, Cut, Copy, Paste, SelectAll }
}

/// What a menu's picks act on.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum MenuKind {
    #[default]
    Main,
    Tab(TabId),
    Navigation(TabId),
    /// An agent group's chip: the group's key.
    Group(String),
    /// A bookmark's index and URL as the menu opened, in case the list changes meanwhile.
    Bookmark {
        index: usize,
        url: String,
    },
    /// A folder's right-click menu: its path.
    BookmarkFolder(String),
    Address,
    /// The address bar's page info button: what the ad blocker stopped on this tab's page.
    PageInfo(TabId),
    /// A bookmarks-bar folder (its path) or the » list ("»"): its lines' ids are bookmark indexes.
    Bookmarks(String),
}

/// A line of a menu, and the lines of the menu it opens beside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Line {
    pub entry: MenuEntry,
    pub sub: Vec<Line>,
}

impl Line {
    /// Lines that open no menus of their own.
    pub(super) fn flat(entries: Vec<MenuEntry>) -> Vec<Line> {
        entries
            .into_iter()
            .map(|entry| Line {
                entry,
                sub: Vec::new(),
            })
            .collect()
    }
}

/// Where a menu hangs, in screen pixels.
#[derive(Clone, Copy, Debug)]
pub(super) enum Anchor {
    /// Below a button: left edges lined up, or right edges (the ⋮ and » buttons).
    Below { button: Bounds, right_aligned: bool },
    /// From the pointer, for a right-click.
    Pointer((i32, i32)),
}

/// What the browser window looks like, for the menu to match.
pub(super) struct Style {
    pub scale: f32,
    pub border: (u8, u8, u8),
    pub theme: ThemeConfig,
}

/// What a menu window heard, for Rust to act on.
#[derive(Debug)]
pub enum MenuInput {
    /// A line was clicked (`new_tab` for a middle click) or picked with Enter.
    Pick {
        level: usize,
        row: usize,
        new_tab: bool,
    },
    /// The pointer rested on a line (-1: on none).
    Settled {
        level: usize,
        row: i32,
    },
    /// A key, as MenuWindow names it.
    Key(String),
    Dismiss(Dismissal),
}

/// Why the menu went away with nothing picked.
#[derive(Clone, Copy, Debug)]
pub enum Dismissal {
    /// Alt+F4 on a menu: the browser window takes the keyboard back.
    Key,
    /// The focus went elsewhere (a click, Alt+Tab, the Windows key) and stays where it went.
    /// Where the pointer was pressed, if a press took it.
    FocusLost(Option<(i32, i32)>),
}

/// What became of a menu input.
#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Nothing,
    Picked { id: i32, new_tab: bool },
    Closed,
}

/// A line of a menu. `icon` names a glyph MenuRow knows; empty for none.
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

/// Current page first, then nearest to farthest in the selected direction.
/// Chromium's IDs distinguish separate visits even when their URLs match.
pub(super) fn navigation_entries(history: &serde_json::Value, forward: bool) -> Vec<MenuEntry> {
    let (Some(entries), Some(index)) = (
        history["entries"].as_array(),
        history["currentIndex"].as_u64(),
    ) else {
        return Vec::new();
    };
    let current = index as usize;
    if current >= entries.len() {
        return Vec::new();
    }
    let count = if forward {
        entries.len() - current
    } else {
        current + 1
    };
    (0..count)
        .filter_map(|offset| {
            let entry = &entries[if forward {
                current + offset
            } else {
                current - offset
            }];
            let id = i32::try_from(entry["id"].as_i64()?).ok()?;
            let title = entry["title"].as_str().unwrap_or_default().trim();
            let label = if title.is_empty() {
                entry["url"].as_str()?
            } else {
                title
            };
            let hint = if offset == 0 { "Current page" } else { "" };
            Some(enabled(line(id, label, hint, ""), offset != 0))
        })
        .collect()
}

/// The gap between two groups of lines.
pub(super) fn gap() -> MenuEntry {
    MenuEntry {
        separator: true,
        ..Default::default()
    }
}

fn enabled(mut entry: MenuEntry, on: bool) -> MenuEntry {
    entry.enabled = on;
    entry
}

/// The ⋮ menu's lines: whether the bookmarks bar shows, a closed tab can come back, a restart is
/// under way, and the tab shows a web page (to find in and print).
pub(super) fn main_menu_entries(
    bar: bool,
    can_reopen: bool,
    restarting: bool,
    web: bool,
) -> Vec<MenuEntry> {
    use MainAction as A;
    let item = |action: A, label: &str, shortcut: &str, icon: &str| {
        line(action.id(), label, shortcut, icon)
    };
    let mut bookmarks_bar = item(
        A::BookmarksBar,
        "Bookmarks bar",
        "Ctrl+Shift+B",
        "bookmarks-bar",
    );
    bookmarks_bar.toggle = true;
    bookmarks_bar.checked = bar;
    // Reopens on the newest build of main, as the settings page's Restart does.
    let restart = if restarting {
        enabled(item(A::Restart, "Restarting", "", "reload"), false)
    } else {
        item(A::Restart, "Restart", "", "reload")
    };
    vec![
        item(A::NewTab, "New tab", "Ctrl+T", "tab"),
        item(A::NewWindow, "New window", "Ctrl+N", "window"),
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
        enabled(
            item(
                A::ReopenClosedTab,
                "Reopen closed tab",
                "Ctrl+Shift+T",
                "reopen",
            ),
            can_reopen,
        ),
        gap(),
        enabled(item(A::Find, "Find", "Ctrl+F", "search"), web),
        enabled(item(A::Print, "Print", "Ctrl+P", "print"), web),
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

/// A plugin's line in the ⋮ menu: its name, opening its commands beside it.
pub(super) fn plugin_line(name: &str, commands: Vec<Line>) -> Line {
    let mut entry = line(-1, name, "", "plugin");
    entry.submenu = true;
    Line {
        entry,
        sub: commands,
    }
}

/// The ⋮ menu's lines with the plugins' as a group of their own, above Passwords.
pub(super) fn with_plugins(entries: Vec<MenuEntry>, plugins: Vec<Line>) -> Vec<Line> {
    let mut lines = Line::flat(entries);
    if plugins.is_empty() {
        return lines;
    }
    let at = lines
        .iter()
        .position(|l| !l.entry.separator && l.entry.id == MainAction::Passwords.id())
        .unwrap_or(lines.len());
    let mut group = plugins;
    group.push(Line {
        entry: gap(),
        sub: Vec::new(),
    });
    lines.splice(at..at, group);
    lines
}

/// What a tab's right-click menu offers, for the tab it is about.
#[derive(Default)]
pub(super) struct TabMenu {
    pub pinned: bool,
    pub muted: bool,
    /// "Discard tab", with what it would free.
    pub discard: String,
    pub can_discard: bool,
    pub can_move_left: bool,
    pub can_move_right: bool,
    pub tabs_to_right: bool,
    /// The window has other tabs.
    pub others: bool,
    pub can_reopen: bool,
    pub agent_tabs: usize,
    pub can_keep: bool,
    pub agent_busy: bool,
}

pub(super) fn tab_menu_entries(t: &TabMenu) -> Vec<MenuEntry> {
    use TabAction as A;
    let item = |action: A, label: &str, shortcut: &str| line(action.id(), label, shortcut, "");
    let mut entries = vec![
        item(A::Pin, if t.pinned { "Unpin tab" } else { "Pin tab" }, ""),
        item(A::Duplicate, "Duplicate tab", ""),
        item(A::NewPrivateTab, "New private tab", "Ctrl+Shift+N"),
        item(A::Reload, "Reload", "Ctrl+R"),
        item(A::Mute, if t.muted { "Unmute tab" } else { "Mute tab" }, ""),
        enabled(item(A::Discard, &t.discard, ""), t.can_discard),
        gap(),
        enabled(item(A::MoveLeft, "Move left", ""), t.can_move_left),
        enabled(item(A::MoveRight, "Move right", ""), t.can_move_right),
        enabled(item(A::MoveToNewWindow, "Move to new window", ""), t.others),
        gap(),
        item(A::Close, "Close tab", "Ctrl+W"),
        enabled(item(A::CloseOthers, "Close other tabs", ""), t.others),
        enabled(
            item(A::CloseToRight, "Close tabs to the right", ""),
            t.tabs_to_right,
        ),
        enabled(
            item(A::ReopenClosed, "Reopen closed tab", "Ctrl+Shift+T"),
            t.can_reopen,
        ),
    ];
    if t.can_keep || t.agent_busy {
        entries.push(gap());
        if t.can_keep {
            entries.push(item(A::KeepTab, "Keep this tab", ""));
        }
        if t.agent_busy {
            entries.push(item(A::StopAgent, "Stop current agent task", ""));
        }
    }
    if t.agent_tabs > 0 {
        entries.push(gap());
        entries.push(item(
            A::CloseAgentTabs,
            &format!("Close all agent tabs ({})", t.agent_tabs),
            "",
        ));
    }
    entries
}

/// An agent group chip's lines: whether the group is open, and how many tabs it holds.
pub(super) fn group_menu_entries(open: bool, tabs: usize) -> Vec<MenuEntry> {
    use GroupAction as A;
    vec![
        line(
            A::Toggle.id(),
            if open {
                "Collapse group"
            } else {
                "Expand group"
            },
            "",
            "",
        ),
        line(A::Close.id(), &format!("Close group ({tabs})"), "", ""),
    ]
}

pub(super) fn bookmark_menu_entries() -> Vec<MenuEntry> {
    use BookmarkAction as A;
    let item = |action: A, label: &str| line(action.id(), label, "", "");
    vec![
        item(A::Open, "Open"),
        item(A::OpenInNewTab, "Open in new tab"),
        gap(),
        item(A::Edit, "Edit…"),
        item(A::Delete, "Delete"),
        gap(),
        item(A::SortBar, "Sort bookmarks bar by name"),
    ]
}

pub(super) fn folder_menu_entries(name: &str) -> Vec<MenuEntry> {
    use FolderAction as A;
    vec![
        line(
            A::SortFolder.id(),
            &format!("Sort “{name}” by name"),
            "",
            "",
        ),
        line(A::SortBar.id(), "Sort bookmarks bar by name", "", ""),
    ]
}

pub(super) fn address_menu_entries() -> Vec<MenuEntry> {
    use AddressAction as A;
    let item = |action: A, label: &str, shortcut: &str| line(action.id(), label, shortcut, "");
    vec![
        item(A::Undo, "Undo", "Ctrl+Z"),
        gap(),
        item(A::Cut, "Cut", "Ctrl+X"),
        item(A::Copy, "Copy", "Ctrl+C"),
        item(A::Paste, "Paste", "Ctrl+V"),
        gap(),
        item(A::SelectAll, "Select all", "Ctrl+A"),
    ]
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

/// Where line `row` starts from the top of its menu's list, in logical pixels.
pub(super) fn row_top(entries: &[MenuEntry], row: usize) -> f32 {
    let height = |e: &MenuEntry| if e.separator { SEPARATOR } else { LINE };
    PAD + entries[..row.min(entries.len())]
        .iter()
        .map(height)
        .sum::<f32>()
}

/// Where a menu `size` big goes for `anchor`, kept inside `area` (the monitor less the taskbar).
/// Below a button it hangs `gap` under it, or above it when there is no room below; from the
/// pointer it opens down and right, or up and left where the screen ends.
pub(super) fn place(anchor: Anchor, (w, h): (i32, i32), area: Bounds, gap: i32) -> (i32, i32) {
    let (x, y) = match anchor {
        Anchor::Below {
            button,
            right_aligned,
        } => {
            let x = if right_aligned {
                button.right - w
            } else {
                button.left
            };
            let below = button.bottom + gap;
            let y = if below + h > area.bottom {
                button.top - gap - h
            } else {
                below
            };
            (x, y)
        }
        Anchor::Pointer((px, py)) => (
            if px + w > area.right { px - w } else { px },
            if py + h > area.bottom { py - h } else { py },
        ),
    };
    (
        x.min(area.right - w).max(area.left),
        y.min(area.bottom - h).max(area.top),
    )
}

/// Where a folder's menu `size` big goes beside the menu at `parent`, its first line level with
/// the folder's line at `line_top`: to the right, overlapping `overlap`, or to the left when the
/// screen ends. `pad` is the space above the first line.
pub(super) fn place_beside(
    parent: Bounds,
    line_top: i32,
    (w, h): (i32, i32),
    area: Bounds,
    overlap: i32,
    pad: i32,
) -> (i32, i32) {
    let x = if parent.right - overlap + w <= area.right {
        parent.right - overlap
    } else {
        parent.left + overlap - w
    };
    (
        x.min(area.right - w).max(area.left),
        (line_top - pad).min(area.bottom - h).max(area.top),
    )
}

/// A color as the three bytes a window border takes.
pub(super) fn rgb(color: Color) -> (u8, u8, u8) {
    (color.red(), color.green(), color.blue())
}

/// What a level hangs from, kept so it can be placed again when its size changes.
#[derive(Clone, Copy)]
struct Spot {
    at: At,
    /// The monitor less the taskbar, in screen pixels.
    area: Bounds,
    scale: f32,
}

#[derive(Clone, Copy)]
enum At {
    /// The first level: a button or the pointer.
    Anchor(Anchor),
    /// A folder's level: beside the menu at `parent`, level with the folder's line at `line_top`.
    Beside { parent: Bounds, line_top: i32 },
}

/// Puts `window` at `spot`, at the size its lines need now. Where it went, in screen pixels.
fn locate(window: &MenuWindow, spot: Spot) -> Bounds {
    let px = |v: f32| (v * spot.scale).round() as i32;
    let limit = (spot.area.bottom - spot.area.top) as f32 / spot.scale;
    let (w, h) = (
        px(window.get_natural_width()),
        px(window.get_natural_height().min(limit)),
    );
    let (x, y) = match spot.at {
        At::Anchor(anchor) => place(anchor, (w, h), spot.area, px(GAP)),
        At::Beside { parent, line_top } => {
            place_beside(parent, line_top, (w, h), spot.area, px(OVERLAP), px(PAD))
        }
    };
    window
        .window()
        .set_position(slint::PhysicalPosition::new(x, y));
    Bounds {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// One menu window: the first, or one opened beside it from a folder.
struct Level {
    window: MenuWindow,
    entries: Rc<VecModel<MenuEntry>>,
    /// Its native window, once winit has made it.
    hwnd: Rc<Cell<Option<NativeWindow>>>,
    /// What it hangs from while it shows.
    spot: Rc<Cell<Option<Spot>>>,
    /// Where it shows, in screen pixels.
    rect: Rc<Cell<Bounds>>,
}

#[derive(Default)]
pub(super) struct Menu {
    /// The windows, made as they are first needed and kept, hidden, for the next menu.
    levels: Vec<Level>,
    /// The browser window that owns them. Windows keeps an owned window above its own owner
    /// only, so they are made again for another window.
    owner: Option<NativeWindow>,
    /// The open menu's lines.
    lines: Vec<Line>,
    /// For each folder menu open beside another, the line it opened from: level k + 1 lists the
    /// lines under `path[k]`. Levels 0 to `path.len()` show.
    path: Vec<usize>,
    /// The level the arrow keys move in: the last one the pointer rested in or the keys opened.
    key_level: usize,
    /// The window the menu is open over: its picks act there.
    pub(super) over: WinId,
    pub(super) kind: MenuKind,
    /// The button the menu hangs from, in screen pixels (empty for a right-click menu).
    button: Bounds,
    open: bool,
    /// When a press outside closed the menu, what that menu was, and where the press was.
    closed_by_press: Option<(Instant, WinId, MenuKind, (i32, i32))>,
    scale: f32,
    border: (u8, u8, u8),
    theme: ThemeConfig,
}

impl Menu {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Whether a click on `button` opening a `kind` menu over `over` comes from the press that
    /// just closed that same menu.
    pub(super) fn press_closed_it(&self, over: WinId, kind: &MenuKind, button: Bounds) -> bool {
        self.closed_by_press
            .as_ref()
            .is_some_and(|(at, win, closed, (x, y))| {
                at.elapsed() < TOGGLE_GRACE
                    && *win == over
                    && closed == kind
                    && (button.left..button.right).contains(x)
                    && (button.top..button.bottom).contains(y)
            })
    }

    /// Opens `lines` as a `kind` menu over window `over` (whose native window is `owner`), hanging
    /// from `anchor`. Any menu still open goes first. False if it could not be shown.
    pub(super) fn open(
        &mut self,
        owner: NativeWindow,
        over: WinId,
        kind: MenuKind,
        anchor: Anchor,
        lines: Vec<Line>,
        style: Style,
    ) -> bool {
        self.hide_all();
        if self.owner != Some(owner) {
            self.levels.clear();
            self.owner = Some(owner);
        }
        self.scale = style.scale;
        self.border = style.border;
        self.theme = style.theme;
        self.lines = lines;
        self.path.clear();
        self.key_level = 0;
        self.kind = kind;
        self.over = over;
        self.button = match anchor {
            Anchor::Below { button, .. } => button,
            Anchor::Pointer(_) => Bounds::default(),
        };
        let at = match anchor {
            Anchor::Below { button, .. } => (button.left, button.bottom),
            Anchor::Pointer(at) => at,
        };
        let area = win::work_area_at(at);
        let spot = Spot {
            at: At::Anchor(anchor),
            area,
            scale: self.scale,
        };
        if !self.fill(0, area) || !self.show_level(0, spot) {
            return false;
        }
        self.levels[0].window.invoke_begin();
        self.open = true;
        self.closed_by_press = None;
        true
    }

    /// Acts on what a menu window heard.
    pub(super) fn input(&mut self, input: MenuInput) -> Outcome {
        if !self.open {
            return Outcome::Nothing;
        }
        match input {
            MenuInput::Pick {
                level,
                row,
                new_tab,
            } if level <= self.path.len() => {
                self.key_level = level;
                self.activate(level, row, new_tab)
            }
            MenuInput::Settled { level, row } if level <= self.path.len() => {
                self.key_level = level;
                if let Ok(row) = usize::try_from(row) {
                    self.hover(level, row);
                }
                Outcome::Nothing
            }
            MenuInput::Key(key) => self.key(&key),
            MenuInput::Dismiss(how) => self.dismissed(how),
            // From a level that closed meanwhile.
            MenuInput::Pick { .. } | MenuInput::Settled { .. } => Outcome::Nothing,
        }
    }

    /// Closes the menu after a pick, Escape or a click on its button: the browser window takes
    /// the keyboard back, as it does from a native menu.
    pub(super) fn close(&mut self) {
        if self.hide_all() {
            if let Some(owner) = self.owner {
                win::bring_to_front(owner);
            }
        }
    }

    /// Flips the switch on line `id` of the first level to `on`, keeping the menu open.
    /// The name on the open menu's switch line `id`, as it shows.
    pub(super) fn switch_label(&self, id: i32) -> Option<String> {
        self.lines
            .iter()
            .find(|l| l.entry.id == id && l.entry.toggle)
            .map(|l| l.entry.label.to_string())
    }

    pub(super) fn set_checked(&mut self, id: i32, on: bool) {
        let Some(row) = self
            .lines
            .iter()
            .position(|l| l.entry.id == id && l.entry.toggle)
        else {
            return;
        };
        self.lines[row].entry.checked = on;
        if let Some(level) = self.levels.first() {
            level
                .entries
                .set_row_data(row, self.lines[row].entry.clone());
        }
    }

    /// Windows destroys a window's owned windows with it: let Slint close the menus first.
    pub(super) fn forget_owner(&mut self, hwnd: NativeWindow) {
        if self.owner == Some(hwnd) {
            self.open = false;
            self.path.clear();
            self.levels.clear();
            self.owner = None;
        }
    }

    /// Hides every level. False if the menu was not open.
    fn hide_all(&mut self) -> bool {
        if !std::mem::take(&mut self.open) {
            return false;
        }
        let shown = (self.path.len() + 1).min(self.levels.len());
        for level in &self.levels[..shown] {
            let _ = level.window.hide();
        }
        self.path.clear();
        true
    }

    fn lines_at(&self, level: usize) -> &[Line] {
        let mut lines = &self.lines[..];
        for &row in &self.path[..level.min(self.path.len())] {
            lines = &lines[row].sub;
        }
        lines
    }

    fn entries_at(&self, level: usize) -> Vec<MenuEntry> {
        self.lines_at(level)
            .iter()
            .map(|l| l.entry.clone())
            .collect()
    }

    /// Makes level `level`'s window if it is not made yet.
    fn make_level(&mut self, level: usize) -> bool {
        while self.levels.len() <= level {
            let Some(owner) = self.owner else {
                return false;
            };
            let k = self.levels.len();
            win::own_later_windows(owner);
            // Only the first level takes the focus; the ones beside it leave it there.
            let window = match win::make_menu(self.border, k == 0, MenuWindow::new) {
                Ok(window) => window,
                Err(e) => {
                    log!("cannot create a menu window: {e}");
                    return false;
                }
            };
            let entries = Rc::new(VecModel::default());
            window.set_entries(ModelRc::from(entries.clone()));
            let input = |input: MenuInput| post(Event::Ui(ANY_WINDOW, UiEvent::Menu(input)));
            window.on_picked(move |row, new_tab| {
                input(MenuInput::Pick {
                    level: k,
                    row: row.max(0) as usize,
                    new_tab,
                })
            });
            window.on_settled(move |row| input(MenuInput::Settled { level: k, row }));
            window.on_key(move |key| input(MenuInput::Key(key.into())));
            // Alt+F4 on a menu closes only the menu.
            window.window().on_close_requested(move || {
                input(MenuInput::Dismiss(Dismissal::Key));
                slint::CloseRequestResponse::KeepWindowShown
            });
            // Slint makes the lines only as the window shows, so until then they measure as
            // empty. Their real size comes in here, still before the window is seen: placed by
            // the first size, a menu would grow past its button or off the screen.
            let spot = Rc::new(Cell::new(None::<Spot>));
            let rect = Rc::new(Cell::new(Bounds::default()));
            window.on_size_changed({
                let (menu, spot, rect) = (window.as_weak(), spot.clone(), rect.clone());
                move || {
                    if let (Some(menu), Some(spot)) = (menu.upgrade(), spot.get()) {
                        rect.set(locate(&menu, spot));
                    }
                }
            });
            let hwnd = Rc::new(Cell::new(None));
            let known = hwnd.clone();
            window.window().on_winit_window_event(move |window, event| {
                if known.get().is_none() {
                    if let Some(made) = win::window_of(window) {
                        known.set(Some(made));
                        // Slint may create the X11 window only on first show.
                        #[cfg(target_os = "linux")]
                        win::set_menu_owner(made, owner);
                        #[cfg(windows)]
                        if k > 0 {
                            win::never_activate(made);
                        }
                    }
                }
                // Anything that takes the focus away closes the menu, as it closes a native
                // one. Where the pointer was pressed decides whether that click goes on to open
                // the menu again.
                if let WindowEvent::Focused(false) = event {
                    let press = win::primary_button_down().then(win::cursor_pos);
                    input(MenuInput::Dismiss(Dismissal::FocusLost(press)));
                }
                EventResult::Propagate
            });
            self.levels.push(Level {
                window,
                entries,
                hwnd,
                spot,
                rect,
            });
        }
        true
    }

    /// Puts the lines of `level` in its window, styled and fit to `area`.
    fn fill(&mut self, level: usize, area: Bounds) -> bool {
        if !self.make_level(level) {
            return false;
        }
        let entries = self.entries_at(level);
        let icons = entries
            .iter()
            .any(|e| !e.icon.is_empty() || e.image.size().width > 0);
        let scale = self.scale;
        let l = &self.levels[level];
        super::theme_globals(&self.theme, &l.window.global::<Theme>());
        #[cfg(windows)]
        win::set_menu_border(l.window.window(), self.border);
        l.entries.set_vec(entries);
        l.window.set_icons(icons);
        l.window.set_highlighted(-1);
        l.window.set_open_row(-1);
        l.window.set_scroll(0.0);
        l.window.set_outline(!win::draws_menu_frame());
        l.window
            .set_height_limit((area.bottom - area.top) as f32 / scale);
        true
    }

    /// Shows `level` at `spot`: placed now by the size it has, and again as that changes.
    fn show_level(&mut self, level: usize, spot: Spot) -> bool {
        let l = &self.levels[level];
        l.spot.set(Some(spot));
        l.rect.set(locate(&l.window, spot));
        if let Err(e) = l.window.show() {
            log!("cannot show a menu: {e}");
            return false;
        }
        true
    }

    /// Opens the menu of folder line `row` of `level` beside it, closing any deeper one.
    fn open_beside(&mut self, level: usize, row: usize) -> bool {
        self.close_from(level + 1);
        let opens = self
            .lines_at(level)
            .get(row)
            .is_some_and(|l| l.entry.submenu && l.entry.enabled);
        if !opens {
            return false;
        }
        let (parent, scroll) = {
            let l = &self.levels[level];
            (l.rect.get(), l.window.get_scroll())
        };
        let top = row_top(&self.entries_at(level), row) + scroll;
        let line_top = parent.top + (top * self.scale).round() as i32;
        let area = win::work_area_at((parent.right, line_top));
        self.path.push(row);
        let spot = Spot {
            at: At::Beside { parent, line_top },
            area,
            scale: self.scale,
        };
        if !self.fill(level + 1, area) || !self.show_level(level + 1, spot) {
            self.path.pop();
            return false;
        }
        let parent = &self.levels[level].window;
        parent.set_open_row(row as i32);
        parent.set_highlighted(row as i32);
        true
    }

    /// Closes the levels from `level` on (1 or more): the folder menus beside the one below.
    fn close_from(&mut self, level: usize) {
        if level == 0 || level > self.path.len() {
            return;
        }
        for l in &self.levels[level..=self.path.len()] {
            let _ = l.window.hide();
        }
        self.path.truncate(level - 1);
        self.levels[level - 1].window.set_open_row(-1);
        self.key_level = self.key_level.min(level - 1);
    }

    /// A click or Enter on line `row` of `level`: a folder opens beside, anything else is picked.
    fn activate(&mut self, level: usize, row: usize, new_tab: bool) -> Outcome {
        let Some(entry) = self.lines_at(level).get(row).map(|l| l.entry.clone()) else {
            return Outcome::Nothing;
        };
        if !entry.enabled || entry.separator {
            return Outcome::Nothing;
        }
        if entry.submenu {
            if self.path.get(level) != Some(&row) {
                self.open_beside(level, row);
            }
            return Outcome::Nothing;
        }
        Outcome::Picked {
            id: entry.id,
            new_tab,
        }
    }

    /// The pointer rested on line `row` of `level`: its folder opens, or the one open closes.
    fn hover(&mut self, level: usize, row: usize) {
        let folder = self
            .lines_at(level)
            .get(row)
            .is_some_and(|l| l.entry.submenu && l.entry.enabled);
        if !folder {
            self.close_from(level + 1);
        } else if self.path.get(level) != Some(&row) {
            self.open_beside(level, row);
        }
    }

    fn key(&mut self, key: &str) -> Outcome {
        let level = self.key_level.min(self.path.len());
        let current = self.levels[level].window.get_highlighted();
        let row = usize::try_from(current).ok();
        match key {
            "close" => {
                self.close();
                Outcome::Closed
            }
            "escape" if level == 0 => {
                self.close();
                Outcome::Closed
            }
            "escape" | "left" => {
                self.close_from(level);
                Outcome::Nothing
            }
            "right" | "enter" => {
                let Some(row) = row else {
                    return Outcome::Nothing;
                };
                let folder = self
                    .lines_at(level)
                    .get(row)
                    .is_some_and(|l| l.entry.submenu);
                if folder {
                    if self.path.get(level) == Some(&row) || self.open_beside(level, row) {
                        self.key_level = level + 1;
                        let first = step(&self.entries_at(level + 1), -1, "first");
                        self.levels[level + 1].window.set_highlighted(first);
                    }
                    Outcome::Nothing
                } else if key == "enter" {
                    self.activate(level, row, false)
                } else {
                    Outcome::Nothing
                }
            }
            _ => {
                let to = step(&self.entries_at(level), current, key);
                if to != current {
                    self.close_from(level + 1);
                    self.levels[level].window.set_highlighted(to);
                    self.scroll_to(level, to);
                }
                Outcome::Nothing
            }
        }
    }

    /// Scrolls a long menu so that line `row` shows.
    fn scroll_to(&self, level: usize, row: i32) {
        let Ok(row) = usize::try_from(row) else {
            return;
        };
        let window = &self.levels[level].window;
        let top = row_top(&self.entries_at(level), row);
        let view = window.get_natural_height().min(window.get_height_limit());
        let shown = -window.get_scroll();
        if top - PAD < shown {
            window.set_scroll(-(top - PAD));
        } else if top + LINE + PAD > shown + view {
            window.set_scroll(-(top + LINE + PAD - view));
        }
    }

    fn dismissed(&mut self, how: Dismissal) -> Outcome {
        match how {
            Dismissal::Key => {
                self.close();
                Outcome::Closed
            }
            Dismissal::FocusLost(press) => {
                // A click on a folder menu beside the first can still hand it the focus: the
                // menu stays open.
                let now = win::foreground_window();
                if self.levels.iter().any(|l| l.hwnd.get() == Some(now)) {
                    return Outcome::Nothing;
                }
                if !self.hide_all() {
                    return Outcome::Nothing;
                }
                self.closed_by_press =
                    press.map(|at| (Instant::now(), self.over, self.kind.clone(), at));
                Outcome::Closed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<MenuEntry> {
        let off = enabled(line(3, "Reopen closed tab", "", ""), false);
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

    #[test]
    fn a_menu_with_nothing_to_pick_has_no_highlight() {
        let only = enabled(line(0, "Restarting", "", ""), false);
        assert_eq!(step(&[gap(), only], -1, "down"), -1);
        assert_eq!(step(&[], 2, "e"), -1);
    }

    #[test]
    fn lines_and_gaps_stack_from_the_top_padding() {
        let e = entries();
        assert_eq!(row_top(&e, 0), PAD);
        assert_eq!(row_top(&e, 3), PAD + 2.0 * LINE + SEPARATOR);
        assert_eq!(row_top(&e, 99), PAD + 5.0 * LINE + 2.0 * SEPARATOR);
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Bounds {
        Bounds {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_menu_hangs_from_its_button_and_stays_on_the_screen() {
        let area = rect(0, 0, 1920, 1040);
        let button = rect(1800, 40, 1832, 72);
        let below = |right_aligned| Anchor::Below {
            button,
            right_aligned,
        };
        assert_eq!(place(below(true), (300, 500), area, 4), (1532, 76));
        // Left-aligned would run off the right edge: it is pushed back in.
        assert_eq!(place(below(false), (300, 500), area, 4), (1620, 76));
        // No room below: above the button instead.
        let low = Anchor::Below {
            button: rect(100, 900, 132, 932),
            right_aligned: false,
        };
        assert_eq!(place(low, (300, 500), area, 4), (100, 396));
        // The ⋮ menu wider than the room left of its button: kept on the monitor.
        let dots = |button| Anchor::Below {
            button,
            right_aligned: true,
        };
        assert_eq!(
            place(dots(rect(100, 36, 132, 68)), (295, 600), area, 4),
            (0, 72)
        );
        // On a monitor left of the main one.
        assert_eq!(
            place(
                dots(rect(-40, 36, -8, 68)),
                (295, 600),
                rect(-1920, 0, 0, 1040),
                4
            ),
            (-303, 72)
        );
    }

    #[test]
    fn a_right_click_menu_opens_away_from_the_screen_edges() {
        let area = rect(0, 0, 1920, 1040);
        assert_eq!(
            place(Anchor::Pointer((500, 300)), (220, 400), area, 4),
            (500, 300)
        );
        assert_eq!(
            place(Anchor::Pointer((1800, 900)), (220, 400), area, 4),
            (1580, 500)
        );
        // Taller than the room above too: it keeps to the top of the screen.
        assert_eq!(
            place(Anchor::Pointer((10, 900)), (220, 1100), area, 4),
            (10, 0)
        );
    }

    #[test]
    fn a_folder_opens_beside_its_line_or_on_the_left_at_the_screen_edge() {
        let area = rect(0, 0, 1920, 1040);
        let parent = rect(1000, 100, 1300, 600);
        assert_eq!(
            place_beside(parent, 238, (280, 300), area, 2, 6),
            (1298, 232)
        );
        let edge = rect(1500, 100, 1800, 600);
        assert_eq!(place_beside(edge, 238, (280, 300), area, 2, 6), (1222, 232));
        // Near the bottom it moves up to fit.
        assert_eq!(
            place_beside(parent, 1000, (280, 300), area, 2, 6),
            (1298, 740)
        );
    }

    #[test]
    fn every_action_is_found_again_by_its_id() {
        for &a in MainAction::ALL {
            assert_eq!(MainAction::from_id(a.id()), Some(a));
        }
        for &a in TabAction::ALL {
            assert_eq!(TabAction::from_id(a.id()), Some(a));
        }
        assert_eq!(AddressAction::from_id(-1), None);
        assert_eq!(FolderAction::from_id(FolderAction::ALL.len() as i32), None);
    }

    #[test]
    fn a_tab_menu_offers_only_what_the_tab_can_do() {
        let lone = tab_menu_entries(&TabMenu {
            discard: "Discard tab".into(),
            ..Default::default()
        });
        let off: Vec<&str> = lone
            .iter()
            .filter(|e| !e.enabled && !e.separator)
            .map(|e| e.label.as_str())
            .collect();
        assert_eq!(
            off,
            [
                "Discard tab",
                "Move left",
                "Move right",
                "Move to new window",
                "Close other tabs",
                "Close tabs to the right",
                "Reopen closed tab",
            ]
        );
        assert!(!lone.iter().any(|e| e.label.contains("agent")));
        let busy = tab_menu_entries(&TabMenu {
            pinned: true,
            muted: true,
            discard: "Discard tab (120 MB)".into(),
            can_discard: true,
            can_move_left: true,
            can_move_right: true,
            tabs_to_right: true,
            others: true,
            can_reopen: true,
            agent_tabs: 3,
            can_keep: true,
            agent_busy: true,
        });
        assert!(busy.iter().all(|e| e.enabled || e.separator));
        let labels: Vec<&str> = busy.iter().map(|e| e.label.as_str()).collect();
        assert!(labels.contains(&"Keep this tab") && labels.contains(&"Stop current agent task"));
        assert!(labels.contains(&"Unpin tab") && labels.contains(&"Unmute tab"));
        assert_eq!(labels.last(), Some(&"Close all agent tabs (3)"));
    }
}
