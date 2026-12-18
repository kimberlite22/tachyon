//! Browser keyboard shortcuts, as in Chrome. The same commands arrive from three places: Win32
//! virtual keys while a web page has focus, Slint key events while the browser's own UI has it,
//! and the mouse's back and forward buttons (`WM_APPCOMMAND`). One table serves them all.
//!
//! Like Chrome, a few shortcuts belong to the browser outright (new tab, close tab, switch tab):
//! the page never sees them. The rest go to the page first, and run only if the page leaves them
//! alone, so web apps keep theirs (Ctrl+D or Ctrl+H in an editor, Ctrl+= in a drawing app).
//!
//! Plugins add shortcuts of their own (see `plugins`). Tachyon's own keys always win: a plugin
//! shortcut that is already taken is refused where the plugin is listed.

use std::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortcut {
    NewTab,
    NewWindow,
    NewPrivateTab,
    CloseTab,
    CloseWindow,
    ReopenClosedTab,
    NextTab,
    PrevTab,
    /// Ctrl+1..8 (0-based index).
    SelectTab(usize),
    /// Ctrl+9
    LastTab,
    /// Ctrl+Shift+PgUp / PgDn: the current tab trades places with its neighbour.
    MoveTabLeft,
    MoveTabRight,
    FocusAddress,
    /// Ctrl+K / Ctrl+E: an empty address bar, ready for a search.
    FocusSearch,
    Back,
    Forward,
    /// Alt+Home: the new tab page in this tab.
    Home,
    Reload,
    /// Shift+F5, Ctrl+F5, Ctrl+Shift+R: reload without the cache.
    HardReload,
    Stop,
    /// An Esc nothing else wanted: closes the find bar, else stops a page that is loading.
    Escape,
    /// Ctrl+F: the find bar.
    Find,
    /// F3, Ctrl+G (and Enter in the find bar): the next match.
    FindNext,
    /// Shift+F3, Ctrl+Shift+G (and Shift+Enter in the find bar): the previous match.
    FindPrevious,
    ToggleBookmark,
    ToggleBookmarksBar,
    ShowBookmarks,
    ShowHistory,
    ShowDownloads,
    /// Ctrl+Shift+Delete: where history is cleared.
    ClearBrowsingData,
    /// Ctrl+O: open a file from disk in this tab.
    OpenFile,
    /// Ctrl+S: save the page to disk.
    SavePage,
    Print,
    /// Ctrl+U: the page's source in a new tab.
    ViewSource,
    ZoomIn,
    ZoomOut,
    /// Reset site zoom to 100%.
    ResetZoom,
    ToggleFullScreen,
    ExitFullScreen,
    ToggleDevtools,
    /// Ctrl+Shift+J / Ctrl+Shift+C: open DevTools, leaving them open if they are.
    OpenDevtools,
    /// Alt+F, Alt+E, F10: the ⋮ menu.
    OpenMainMenu,
    /// Ctrl+Alt+R: hot-reload theme.toml and user.css.
    ReloadTheme,
    /// A plugin command's shortcut.
    Plugin(Chord),
}

impl Shortcut {
    /// Whether the browser takes the key before the page sees it. Chrome reserves the shortcuts
    /// that open, close and switch tabs and windows; Tachyon also keeps DevTools, F11 and its
    /// theme reload, so a page cannot lock the user out of them.
    pub fn before_page(self) -> bool {
        use Shortcut::*;
        matches!(
            self,
            NewTab
                | NewWindow
                | NewPrivateTab
                | CloseTab
                | CloseWindow
                | ReopenClosedTab
                | NextTab
                | PrevTab
                | ToggleFullScreen
                | ExitFullScreen
                | ToggleDevtools
                | OpenDevtools
                | ReloadTheme
                // As a Chrome extension's command, a plugin's works whatever page has the focus.
                | Plugin(_)
        )
    }

    /// Whether holding the keys down runs it again and again (the rest run once per press).
    pub fn repeats(self) -> bool {
        use Shortcut::*;
        matches!(
            self,
            NextTab
                | PrevTab
                | MoveTabLeft
                | MoveTabRight
                | ZoomIn
                | ZoomOut
                | FindNext
                | FindPrevious
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// A key and the modifiers held with it, as a plugin names a shortcut: "Ctrl+Shift+Y", "Alt+1",
/// "F7". On a Mac, Ctrl also means Command, as for Tachyon's own shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    /// The Win32 virtual key: A to Z, 0 to 9 or F1 to F12.
    pub key: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Chord {
    pub fn parse(text: &str) -> Result<Chord, String> {
        let mut chord = Chord {
            key: 0,
            ctrl: false,
            shift: false,
            alt: false,
        };
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key = parts.pop().unwrap_or_default();
        for modifier in parts {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => chord.ctrl = true,
                "shift" => chord.shift = true,
                "alt" => chord.alt = true,
                _ => {
                    return Err(format!(
                        "Unknown modifier \"{modifier}\" in shortcut \"{text}\""
                    ))
                }
            }
        }
        let upper = key.to_ascii_uppercase();
        chord.key = match upper.as_bytes() {
            [c] if c.is_ascii_alphanumeric() => {
                if !chord.ctrl && !chord.alt {
                    return Err(format!(
                        "Shortcut \"{text}\" needs Ctrl or Alt, or it would take a key from typing"
                    ));
                }
                u32::from(*c)
            }
            [b'F', ..] => match upper[1..].parse::<u32>() {
                Ok(n @ 1..=12) => VK_F1 + n - 1,
                _ => return Err(format!("Unknown key \"{key}\" in shortcut \"{text}\"")),
            },
            _ => {
                return Err(format!(
                    "Unknown key \"{key}\" in shortcut \"{text}\": use A to Z, 0 to 9 or F1 to F12"
                ))
            }
        };
        Ok(chord)
    }

    fn modifiers(self) -> Modifiers {
        Modifiers {
            ctrl: self.ctrl,
            shift: self.shift,
            alt: self.alt,
        }
    }

    /// Tachyon's own command on these keys, which keeps them.
    pub fn taken(self) -> Option<Shortcut> {
        builtin(self.key, self.modifiers())
    }
}

impl std::fmt::Display for Chord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (held, name) in [
            (self.ctrl, "Ctrl+"),
            (self.shift, "Shift+"),
            (self.alt, "Alt+"),
        ] {
            if held {
                f.write_str(name)?;
            }
        }
        match self.key {
            k @ VK_F1..=VK_F12 => write!(f, "F{}", k - VK_F1 + 1),
            k => write!(f, "{}", char::from_u32(k).unwrap_or('?')),
        }
    }
}

thread_local! {
    /// The plugin shortcuts in force: the plugin host sets them as plugins load and change. Keys
    /// arrive on the UI thread only, from Slint and from CEF's message pump alike.
    static PLUGIN_KEYS: RefCell<Vec<Chord>> = const { RefCell::new(Vec::new()) };
}

pub fn set_plugin_keys(keys: Vec<Chord>) {
    PLUGIN_KEYS.with(|held| *held.borrow_mut() = keys);
}

fn plugin_key(vk: u32, m: Modifiers) -> Option<Shortcut> {
    let chord = Chord {
        key: vk,
        ctrl: m.ctrl,
        shift: m.shift,
        alt: m.alt,
    };
    PLUGIN_KEYS
        .with(|held| held.borrow().contains(&chord))
        .then_some(Shortcut::Plugin(chord))
}

const VK_TAB: u32 = 0x09;
const VK_ESCAPE: u32 = 0x1B;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;
const VK_DELETE: u32 = 0x2E;
const VK_NUMPAD0: u32 = 0x60;
const VK_ADD: u32 = 0x6B;
const VK_SUBTRACT: u32 = 0x6D;
const VK_F1: u32 = 0x70;
const VK_F2: u32 = 0x71;
const VK_F3: u32 = 0x72;
const VK_F4: u32 = 0x73;
const VK_F5: u32 = 0x74;
const VK_F6: u32 = 0x75;
const VK_F7: u32 = 0x76;
const VK_F8: u32 = 0x77;
const VK_F9: u32 = 0x78;
const VK_F10: u32 = 0x79;
const VK_F11: u32 = 0x7A;
const VK_F12: u32 = 0x7B;
const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_MINUS: u32 = 0xBD;

/// The browser command for a Win32 virtual key, whichever side of the page it runs on.
pub fn from_virtual_key(vk: u32, m: Modifiers) -> Option<Shortcut> {
    builtin(vk, m).or_else(|| plugin_key(vk, m))
}

/// Tachyon's own command for a key.
fn builtin(vk: u32, m: Modifiers) -> Option<Shortcut> {
    use Shortcut::*;
    let key = char::from_u32(vk).filter(|c| c.is_ascii_alphanumeric());
    // Ctrl with + or -, Shift or not: zoom, as Chrome does on every layout.
    if m.ctrl && !m.alt {
        match vk {
            VK_OEM_PLUS | VK_ADD => return Some(ZoomIn),
            VK_OEM_MINUS | VK_SUBTRACT => return Some(ZoomOut),
            _ => {}
        }
    }
    match (m.ctrl, m.shift, m.alt) {
        (true, false, false) => match (vk, key) {
            (_, Some('T')) => Some(NewTab),
            (_, Some('N')) => Some(NewWindow),
            (_, Some('W')) | (VK_F4, _) => Some(CloseTab),
            (_, Some('L')) => Some(FocusAddress),
            (_, Some('K')) | (_, Some('E')) => Some(FocusSearch),
            (_, Some('R')) => Some(Reload),
            (VK_F5, _) => Some(HardReload),
            (_, Some('D')) => Some(ToggleBookmark),
            (_, Some('H')) => Some(ShowHistory),
            (_, Some('J')) => Some(ShowDownloads),
            (_, Some('O')) => Some(OpenFile),
            (_, Some('S')) => Some(SavePage),
            (_, Some('P')) => Some(Print),
            (_, Some('U')) => Some(ViewSource),
            (_, Some('F')) => Some(Find),
            (_, Some('G')) | (VK_F3, _) => Some(FindNext),
            (VK_TAB, _) | (VK_NEXT, _) => Some(NextTab),
            (VK_PRIOR, _) => Some(PrevTab),
            (_, Some(c @ '1'..='8')) => Some(SelectTab(c as usize - '1' as usize)),
            (_, Some('9')) => Some(LastTab),
            (_, Some('0')) | (VK_NUMPAD0, _) => Some(ResetZoom),
            _ => None,
        },
        (true, true, false) => match (vk, key) {
            (_, Some('N')) => Some(NewPrivateTab),
            (_, Some('T')) => Some(ReopenClosedTab),
            (_, Some('W')) => Some(CloseWindow),
            (_, Some('O')) => Some(ShowBookmarks),
            (_, Some('B')) => Some(ToggleBookmarksBar),
            (_, Some('R')) | (VK_F5, _) => Some(HardReload),
            (_, Some('I')) => Some(ToggleDevtools),
            (_, Some('J')) | (_, Some('C')) => Some(OpenDevtools),
            (VK_TAB, _) => Some(PrevTab),
            (VK_PRIOR, _) => Some(MoveTabLeft),
            (VK_NEXT, _) => Some(MoveTabRight),
            (VK_DELETE, _) => Some(ClearBrowsingData),
            (_, Some('G')) | (VK_F3, _) => Some(FindPrevious),
            _ => None,
        },
        (true, false, true) if key == Some('R') => Some(ReloadTheme),
        (false, false, true) => match (vk, key) {
            (_, Some('D')) => Some(FocusAddress),
            (_, Some('F')) | (_, Some('E')) => Some(OpenMainMenu),
            (VK_LEFT, _) => Some(Back),
            (VK_RIGHT, _) => Some(Forward),
            (VK_HOME, _) => Some(Home),
            _ => None,
        },
        (false, true, false) => match vk {
            VK_F5 => Some(HardReload),
            VK_F3 => Some(FindPrevious),
            _ => None,
        },
        (false, false, false) => match vk {
            VK_ESCAPE => Some(Escape),
            VK_F3 => Some(FindNext),
            VK_F5 => Some(Reload),
            VK_F6 => Some(FocusAddress),
            VK_F10 => Some(OpenMainMenu),
            VK_F11 => Some(ToggleFullScreen),
            VK_F12 => Some(ToggleDevtools),
            _ => None,
        },
        _ => None,
    }
}

/// While the browser itself is full screen (F11), Esc leaves it before the page sees it. Any
/// other time Esc goes to the page first, which uses it to close its own dialogs and menus.
pub fn from_virtual_key_in_fullscreen(vk: u32, m: Modifiers) -> Option<Shortcut> {
    if vk == VK_ESCAPE && !m.ctrl && !m.shift && !m.alt {
        return Some(Shortcut::ExitFullScreen);
    }
    from_virtual_key(vk, m)
}

/// The virtual key for the text of a Slint key event, for the keys the table uses.
fn virtual_key_of_slint_text(text: &str) -> Option<u32> {
    use slint::platform::Key;
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if c.is_ascii_alphanumeric() {
        return Some(c.to_ascii_uppercase() as u32);
    }
    let special = [
        (Key::Tab, VK_TAB),
        // Shift+Tab arrives as Backtab, with Shift still held.
        (Key::Backtab, VK_TAB),
        (Key::Escape, VK_ESCAPE),
        (Key::PageUp, VK_PRIOR),
        (Key::PageDown, VK_NEXT),
        (Key::Home, VK_HOME),
        (Key::LeftArrow, VK_LEFT),
        (Key::RightArrow, VK_RIGHT),
        (Key::Delete, VK_DELETE),
        (Key::F1, VK_F1),
        (Key::F2, VK_F2),
        (Key::F3, VK_F3),
        (Key::F4, VK_F4),
        (Key::F5, VK_F5),
        (Key::F6, VK_F6),
        (Key::F7, VK_F7),
        (Key::F8, VK_F8),
        (Key::F9, VK_F9),
        (Key::F10, VK_F10),
        (Key::F11, VK_F11),
        (Key::F12, VK_F12),
    ];
    if let Some(&(_, vk)) = special.iter().find(|(k, _)| char::from(*k) == c) {
        return Some(vk);
    }
    match c {
        '=' | '+' => Some(VK_OEM_PLUS),
        '-' | '_' => Some(VK_OEM_MINUS),
        _ => None,
    }
}

/// The browser command for a key typed while Slint has the focus (address bar, internal pages).
pub fn from_slint_key(text: &str, m: Modifiers) -> Option<Shortcut> {
    from_virtual_key(virtual_key_of_slint_text(text)?, m)
}

/// The browser command for a `WM_APPCOMMAND`: the mouse's back and forward buttons, and the
/// browser keys some keyboards have. Chrome's list.
pub fn from_app_command(command: u32) -> Option<Shortcut> {
    use Shortcut::*;
    Some(match command {
        1 => Back,          // APPCOMMAND_BROWSER_BACKWARD
        2 => Forward,       // APPCOMMAND_BROWSER_FORWARD
        3 => Reload,        // APPCOMMAND_BROWSER_REFRESH
        4 => Stop,          // APPCOMMAND_BROWSER_STOP
        5 => FocusSearch,   // APPCOMMAND_BROWSER_SEARCH
        6 => ShowBookmarks, // APPCOMMAND_BROWSER_FAVORITES
        7 => Home,          // APPCOMMAND_BROWSER_HOME
        29 => NewTab,       // APPCOMMAND_NEW
        30 => OpenFile,     // APPCOMMAND_OPEN
        31 => CloseTab,     // APPCOMMAND_CLOSE
        32 => SavePage,     // APPCOMMAND_SAVE
        33 => Print,        // APPCOMMAND_PRINT
        _ => return None,
    })
}

/// Chrome's zoom levels, as factors: Ctrl+= and Ctrl+- step through them.
const ZOOM_LEVELS: [f64; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// The next zoom level in or out from `factor`; a factor between two levels goes to the next
/// one past it, and the ends stay where they are.
pub fn zoom_step(factor: f64, zoom_in: bool) -> f64 {
    const CLOSE: f64 = 0.005;
    let next = if zoom_in {
        ZOOM_LEVELS.iter().find(|&&z| z > factor + CLOSE)
    } else {
        ZOOM_LEVELS.iter().rev().find(|&&z| z < factor - CLOSE)
    };
    next.copied().unwrap_or(factor)
}

/// Names used by the Slint UI (`root.command("new-tab")`).
pub fn from_name(name: &str) -> Option<Shortcut> {
    Some(match name {
        "new-tab" => Shortcut::NewTab,
        "new-private-tab" => Shortcut::NewPrivateTab,
        "close-tab" => Shortcut::CloseTab,
        "reopen-tab" => Shortcut::ReopenClosedTab,
        "next-tab" => Shortcut::NextTab,
        "prev-tab" => Shortcut::PrevTab,
        "last-tab" => Shortcut::LastTab,
        "focus-address" => Shortcut::FocusAddress,
        "bookmark" => Shortcut::ToggleBookmark,
        "bookmarks" => Shortcut::ShowBookmarks,
        "history" => Shortcut::ShowHistory,
        "downloads" => Shortcut::ShowDownloads,
        "reload" => Shortcut::Reload,
        "reload-theme" => Shortcut::ReloadTheme,
        "fullscreen" => Shortcut::ToggleFullScreen,
        "exit-fullscreen" => Shortcut::ExitFullScreen,
        _ => {
            let n: usize = name.strip_prefix("tab-")?.parse().ok()?;
            Shortcut::SelectTab(n.checked_sub(1)?)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::Key;
    use Shortcut::*;

    const NONE: Modifiers = Modifiers {
        ctrl: false,
        shift: false,
        alt: false,
    };
    const CTRL: Modifiers = Modifiers {
        ctrl: true,
        shift: false,
        alt: false,
    };
    const CTRL_SHIFT: Modifiers = Modifiers {
        ctrl: true,
        shift: true,
        alt: false,
    };
    const ALT: Modifiers = Modifiers {
        ctrl: false,
        shift: false,
        alt: true,
    };
    const SHIFT: Modifiers = Modifiers {
        ctrl: false,
        shift: true,
        alt: false,
    };

    fn key(c: char, m: Modifiers) -> Option<Shortcut> {
        from_virtual_key(c as u32, m)
    }

    #[test]
    fn virtual_keys() {
        assert_eq!(key('R', CTRL), Some(Reload));
        assert_eq!(from_virtual_key(VK_F5, NONE), Some(Reload));
        assert_eq!(key('T', CTRL), Some(NewTab));
        assert_eq!(key('T', CTRL_SHIFT), Some(ReopenClosedTab));
        assert_eq!(key('N', CTRL_SHIFT), Some(NewPrivateTab));
        assert_eq!(from_name("new-private-tab"), Some(NewPrivateTab));
        assert_eq!(from_virtual_key(VK_TAB, CTRL), Some(NextTab));
        assert_eq!(from_virtual_key(VK_TAB, CTRL_SHIFT), Some(PrevTab));
        assert_eq!(key('3', CTRL), Some(SelectTab(2)));
        assert_eq!(key('9', CTRL), Some(LastTab));
        assert_eq!(from_virtual_key(VK_F6, NONE), Some(FocusAddress));
        assert_eq!(key('D', ALT), Some(FocusAddress));
    }

    #[test]
    fn chromes_other_shortcuts() {
        assert_eq!(key('N', CTRL), Some(NewWindow));
        assert_eq!(key('W', CTRL_SHIFT), Some(CloseWindow));
        assert_eq!(from_virtual_key(VK_PRIOR, CTRL_SHIFT), Some(MoveTabLeft));
        assert_eq!(from_virtual_key(VK_NEXT, CTRL_SHIFT), Some(MoveTabRight));
        assert_eq!(from_virtual_key(VK_LEFT, ALT), Some(Back));
        assert_eq!(from_virtual_key(VK_RIGHT, ALT), Some(Forward));
        assert_eq!(from_virtual_key(VK_HOME, ALT), Some(Home));
        assert_eq!(key('K', CTRL), Some(FocusSearch));
        assert_eq!(key('E', CTRL), Some(FocusSearch));
        assert_eq!(from_virtual_key(VK_F5, SHIFT), Some(HardReload));
        assert_eq!(from_virtual_key(VK_F5, CTRL), Some(HardReload));
        assert_eq!(key('R', CTRL_SHIFT), Some(HardReload));
        assert_eq!(key('O', CTRL), Some(OpenFile));
        assert_eq!(key('S', CTRL), Some(SavePage));
        assert_eq!(key('P', CTRL), Some(Print));
        assert_eq!(key('U', CTRL), Some(ViewSource));
        assert_eq!(key('B', CTRL_SHIFT), Some(ToggleBookmarksBar));
        assert_eq!(
            from_virtual_key(VK_DELETE, CTRL_SHIFT),
            Some(ClearBrowsingData)
        );
        assert_eq!(key('F', ALT), Some(OpenMainMenu));
        assert_eq!(key('E', ALT), Some(OpenMainMenu));
        assert_eq!(from_virtual_key(VK_F10, NONE), Some(OpenMainMenu));
        assert_eq!(from_virtual_key(VK_ESCAPE, NONE), Some(Escape));
    }

    #[test]
    fn find_in_page() {
        assert_eq!(key('F', CTRL), Some(Find));
        assert_eq!(from_virtual_key(VK_F3, NONE), Some(FindNext));
        assert_eq!(key('G', CTRL), Some(FindNext));
        assert_eq!(from_virtual_key(VK_F3, SHIFT), Some(FindPrevious));
        assert_eq!(key('G', CTRL_SHIFT), Some(FindPrevious));
        assert_eq!(from_virtual_key(VK_F3, CTRL_SHIFT), Some(FindPrevious));
        // Editors and docs have their own find: the page gets Ctrl+F first.
        assert!(!Find.before_page());
        assert!(FindNext.repeats(), "holding F3 walks through the matches");
        assert_eq!(from_slint_key("f", CTRL), Some(Find));
        assert_eq!(
            from_slint_key(&char::from(Key::F3).to_string(), SHIFT),
            Some(FindPrevious)
        );
    }

    #[test]
    fn devtools_keys_are_taken_from_the_page() {
        for k in [
            from_virtual_key(VK_F12, NONE),
            key('I', CTRL_SHIFT),
            key('J', CTRL_SHIFT),
            key('C', CTRL_SHIFT),
        ] {
            assert!(k.is_some_and(Shortcut::before_page), "{k:?}");
        }
        assert_eq!(key('I', CTRL), None, "italic in editors");
    }

    #[test]
    fn web_apps_get_their_keys_first() {
        // Chrome reserves only the keys that open, close and switch tabs and windows.
        for reserved in [
            key('T', CTRL),
            key('N', CTRL),
            key('W', CTRL),
            key('T', CTRL_SHIFT),
            key('N', CTRL_SHIFT),
            key('W', CTRL_SHIFT),
            from_virtual_key(VK_TAB, CTRL),
            from_virtual_key(VK_NEXT, CTRL),
        ] {
            assert!(reserved.is_some_and(Shortcut::before_page), "{reserved:?}");
        }
        // An editor's Ctrl+D, Ctrl+H, Ctrl+S, Ctrl+1; a drawing app's Ctrl+=; a dialog's Esc.
        for page_first in [
            key('D', CTRL),
            key('H', CTRL),
            key('S', CTRL),
            key('P', CTRL),
            key('1', CTRL),
            key('L', CTRL),
            from_virtual_key(VK_OEM_PLUS, CTRL),
            from_virtual_key(VK_LEFT, ALT),
            from_virtual_key(VK_ESCAPE, NONE),
        ] {
            assert!(
                page_first.is_some_and(|s| !s.before_page()),
                "{page_first:?}"
            );
        }
    }

    #[test]
    fn full_screen() {
        assert_eq!(from_virtual_key(VK_F11, NONE), Some(ToggleFullScreen));
        assert_eq!(from_name("fullscreen"), Some(ToggleFullScreen));

        // Esc goes to the page first, unless the browser is full screen.
        assert_eq!(from_virtual_key(VK_ESCAPE, NONE), Some(Escape));
        assert_eq!(
            from_virtual_key_in_fullscreen(VK_ESCAPE, NONE),
            Some(ExitFullScreen)
        );
        assert_eq!(
            from_virtual_key_in_fullscreen(VK_ESCAPE, CTRL_SHIFT),
            None,
            "the page keeps Ctrl+Shift+Esc"
        );
        // Everything else works the same either way.
        assert_eq!(
            from_virtual_key_in_fullscreen('T' as u32, CTRL),
            Some(NewTab)
        );
    }

    #[test]
    fn zoom_keys() {
        assert_eq!(key('0', CTRL), Some(ResetZoom));
        assert_eq!(from_virtual_key(VK_NUMPAD0, CTRL), Some(ResetZoom));
        for m in [CTRL, CTRL_SHIFT] {
            assert_eq!(from_virtual_key(VK_OEM_PLUS, m), Some(ZoomIn));
            assert_eq!(from_virtual_key(VK_ADD, m), Some(ZoomIn));
            assert_eq!(from_virtual_key(VK_OEM_MINUS, m), Some(ZoomOut));
            assert_eq!(from_virtual_key(VK_SUBTRACT, m), Some(ZoomOut));
        }
        assert_eq!(from_virtual_key(VK_OEM_PLUS, NONE), None, "typing");
    }

    #[test]
    fn zoom_steps_through_chromes_levels() {
        assert_eq!(zoom_step(1.0, true), 1.1);
        assert_eq!(zoom_step(1.1, true), 1.25);
        assert_eq!(zoom_step(1.0, false), 0.9);
        assert_eq!(zoom_step(0.67, false), 0.5);
        // In between two levels: on to the next one past it.
        assert_eq!(zoom_step(1.2, true), 1.25);
        assert_eq!(zoom_step(1.2, false), 1.1);
        // A factor stored with rounding error still counts as its level.
        assert_eq!(zoom_step(1.0999, true), 1.25);
        // The ends hold.
        assert_eq!(zoom_step(5.0, true), 5.0);
        assert_eq!(zoom_step(0.25, false), 0.25);
    }

    #[test]
    fn page_shortcuts_are_left_alone() {
        assert_eq!(key('C', CTRL), None, "copy");
        assert_eq!(key('A', CTRL), None, "select all");
        assert_eq!(key('T', NONE), None, "typing");
        assert_eq!(from_virtual_key(VK_DELETE, NONE), None, "typing");
        assert_eq!(from_virtual_key(VK_HOME, NONE), None, "typing");
        assert_eq!(from_virtual_key(VK_LEFT, CTRL), None, "word left");
        // AltGr is Ctrl+Alt: AltGr+E types € on a German keyboard.
        assert_eq!(
            key(
                'E',
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: true
                }
            ),
            None
        );
    }

    #[test]
    fn slint_keys_use_the_same_table() {
        let text = |k: Key| char::from(k).to_string();
        assert_eq!(from_slint_key("t", CTRL), Some(NewTab));
        assert_eq!(from_slint_key("T", CTRL_SHIFT), Some(ReopenClosedTab));
        assert_eq!(
            from_slint_key(&text(Key::Backtab), CTRL_SHIFT),
            Some(PrevTab)
        );
        assert_eq!(
            from_slint_key(&text(Key::PageDown), CTRL_SHIFT),
            Some(MoveTabRight)
        );
        assert_eq!(from_slint_key(&text(Key::LeftArrow), ALT), Some(Back));
        assert_eq!(from_slint_key(&text(Key::F5), NONE), Some(Reload));
        assert_eq!(from_slint_key(&text(Key::F12), NONE), Some(ToggleDevtools));
        assert_eq!(from_slint_key(&text(Key::Escape), NONE), Some(Escape));
        assert_eq!(from_slint_key("=", CTRL), Some(ZoomIn));
        assert_eq!(from_slint_key("+", CTRL_SHIFT), Some(ZoomIn));
        assert_eq!(from_slint_key("-", CTRL), Some(ZoomOut));
        assert_eq!(from_slint_key("4", CTRL), Some(SelectTab(3)));
        // Text editing stays with the field.
        assert_eq!(from_slint_key("a", CTRL), None);
        assert_eq!(from_slint_key("v", CTRL), None);
        assert_eq!(from_slint_key(&text(Key::LeftArrow), CTRL), None);
        assert_eq!(from_slint_key(&text(Key::Delete), NONE), None);
        assert_eq!(from_slint_key("x", NONE), None);
        assert_eq!(from_slint_key("€", CTRL), None);
    }

    #[test]
    fn mouse_and_keyboard_browser_buttons() {
        assert_eq!(from_app_command(1), Some(Back));
        assert_eq!(from_app_command(2), Some(Forward));
        assert_eq!(from_app_command(3), Some(Reload));
        assert_eq!(from_app_command(7), Some(Home));
        assert_eq!(from_app_command(8), None, "volume mute is not ours");
    }

    #[test]
    fn plugin_shortcuts_parse_print_and_never_take_tachyons_keys() {
        let chord = Chord::parse("ctrl + shift + y").unwrap();
        assert_eq!(chord.to_string(), "Ctrl+Shift+Y");
        assert_eq!(chord.taken(), None);
        assert_eq!(Chord::parse("F7").unwrap().to_string(), "F7");
        assert_eq!(
            Chord::parse("Alt+Shift+F12").unwrap().to_string(),
            "Shift+Alt+F12"
        );
        assert_eq!(Chord::parse("Ctrl+T").unwrap().taken(), Some(NewTab));
        assert_eq!(Chord::parse("F5").unwrap().taken(), Some(Reload));
        for bad in [
            "Y",
            "Shift+Y",
            "Ctrl+",
            "Ctrl+Space",
            "Hyper+Y",
            "F13",
            "Ctrl+YY",
        ] {
            assert!(Chord::parse(bad).is_err(), "{bad} was accepted");
        }

        // Only while a plugin holds them, and Tachyon's own keys first.
        let mine = Chord::parse("Ctrl+Alt+7").unwrap();
        let function = Chord::parse("F9").unwrap();
        let ctrl_alt = Modifiers {
            ctrl: true,
            shift: false,
            alt: true,
        };
        assert_eq!(key('7', ctrl_alt), None);
        set_plugin_keys(vec![mine, function, Chord::parse("Ctrl+T").unwrap()]);
        assert_eq!(key('7', ctrl_alt), Some(Plugin(mine)));
        assert_eq!(from_slint_key("7", ctrl_alt), Some(Plugin(mine)));
        assert_eq!(
            from_slint_key(&char::from(Key::F9).to_string(), NONE),
            Some(Plugin(function))
        );
        assert_eq!(key('T', CTRL), Some(NewTab));
        assert!(Plugin(mine).before_page() && !Plugin(mine).repeats());
        set_plugin_keys(Vec::new());
        assert_eq!(key('7', ctrl_alt), None);
    }

    #[test]
    fn names() {
        assert_eq!(from_name("new-tab"), Some(NewTab));
        assert_eq!(from_name("tab-1"), Some(SelectTab(0)));
        assert_eq!(from_name("tab-0"), None);
        assert_eq!(from_name("nope"), None);
    }
}
