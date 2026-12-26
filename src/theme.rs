//! User-customizable UI theme (`theme.toml`) and global website CSS (`user.css`).
//!
//! Editing `theme.toml` and pressing Reload in Settings (or Ctrl+Alt+R) applies every color
//! and bar height immediately with zero restart. `user.css` is injected into every web page loaded
//! in Chromium.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    /// Tab strip background.
    pub frame: String,
    /// Active tab and toolbar background.
    pub surface: String,
    /// New tab and internal page background.
    pub page: String,
    /// Address bar / input field background.
    pub field: String,
    /// Address bar hover background.
    pub field_hover: String,
    /// Primary text color.
    pub text: String,
    /// Icon and inactive tab text color.
    pub icon: String,
    /// Muted/secondary text color.
    pub dim: String,
    /// Subtle borders and dividers.
    pub border: String,
    /// Hovered inactive tab fill.
    pub tab_hover: String,
    /// Primary accent color (focus rings, buttons, active icons).
    pub accent: String,
    /// Destructive / warning color.
    pub danger: String,
    /// Background tint for agent-opened tabs and their tab groups.
    pub agent_bg: String,
    /// Mixed into the tint for a hovered agent tab.
    pub agent_accent: String,
    /// An agent tab group's chip.
    pub agent_badge_bg: String,
    /// The label on an agent tab group's chip.
    pub agent_badge_fg: String,
    /// Tab strip height in logical pixels (28..52).
    pub tab_height: i32,
    /// Toolbar height in logical pixels (34..56).
    pub toolbar_height: i32,
}

impl Default for ThemeConfig {
    /// Tachyon's black look: a dark grey tab strip over black, greys and white, with color only
    /// for agent tabs and danger.
    fn default() -> Self {
        Self {
            frame: "#1a1a1a".into(),
            surface: "#000000".into(),
            page: "#000000".into(),
            field: "#141414".into(),
            field_hover: "#1c1c1c".into(),
            text: "#ededed".into(),
            icon: "#8a8a8a".into(),
            dim: "#666666".into(),
            border: "#1c1c1c".into(),
            tab_hover: "#262626".into(),
            accent: "#ffffff".into(),
            danger: "#e34234".into(),
            agent_bg: "#140d1f".into(),
            agent_accent: "#a855f7".into(),
            agent_badge_bg: "#7c3aed".into(),
            agent_badge_fg: "#f5f3ff".into(),
            tab_height: 36,
            toolbar_height: 42,
        }
    }
}

impl ThemeConfig {
    /// The defaults earlier versions wrote to `theme.toml`, dark and light. A file still equal to
    /// one of them was never edited, so it moves to the current default instead of keeping the
    /// old look forever.
    fn legacy_defaults() -> [Self; 2] {
        let dark = Self {
            frame: "#111317".into(),
            surface: "#1a1d24".into(),
            page: "#111317".into(),
            field: "#13161c".into(),
            field_hover: "#20242e".into(),
            text: "#e6ebf2".into(),
            icon: "#a4aec0".into(),
            dim: "#7a8499".into(),
            border: "#272c37".into(),
            tab_hover: "#171a21".into(),
            accent: "#7c9cff".into(),
            danger: "#f87171".into(),
            agent_bg: "#251a38".into(),
            agent_accent: "#a855f7".into(),
            agent_badge_bg: "#7c3aed".into(),
            agent_badge_fg: "#f5f3ff".into(),
            tab_height: 36,
            toolbar_height: 42,
        };
        let light = Self {
            frame: "#dde3e9".into(),
            surface: "#ffffff".into(),
            page: "#f3f6fb".into(),
            field: "#edf2fa".into(),
            field_hover: "#e2e8f1".into(),
            text: "#1f1f1f".into(),
            icon: "#474747".into(),
            dim: "#5e5e5e".into(),
            border: "#e1e3e1".into(),
            tab_hover: "#ecf0f3".into(),
            accent: "#0b57d0".into(),
            danger: "#c42b1c".into(),
            agent_bg: "#efe8ff".into(),
            agent_accent: "#7c3aed".into(),
            agent_badge_bg: "#7c3aed".into(),
            agent_badge_fg: "#ffffff".into(),
            tab_height: 36,
            toolbar_height: 42,
        };
        [dark, light]
    }

    /// Reads `theme.toml` text. One that still holds an old default comes back as the current
    /// default, with `true` so the caller writes it back.
    fn parse(text: &str) -> Result<(Self, bool), String> {
        let theme = toml::from_str::<Self>(text)
            .map_err(|e| format!("theme.toml parse error, using defaults: {e}"))?;
        if Self::legacy_defaults().contains(&theme) {
            return Ok((Self::default(), true));
        }
        Ok((theme, false))
    }

    /// Loads `theme.toml`, creating a clean documented default when missing, and moving one that
    /// still holds an old default to the current one. A file that cannot be read or used is
    /// left as it is, and the error says why.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let def = Self::default();
                def.save(path)
                    .map_err(|e| format!("Could not create theme.toml: {e}"))?;
                return Ok(def);
            }
            Err(e) => return Err(format!("Could not read theme.toml: {e}")),
        };
        let (theme, migrated) = Self::parse(&text)?;
        if migrated {
            let _ = theme.save(path);
        }
        Ok(theme)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let body = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let header = "# Tachyon custom UI theme\n\
                      # Edit any hex color (#RRGGBB or #RRGGBBAA) or bar height, then press Ctrl+Alt+R\n\
                      # (or click Reload in Settings, Appearance) to apply immediately.\n\n";
        crate::paths::write_atomic(path, format!("{header}{body}").as_bytes())
    }
}

/// Parses `#RGB`, `#RRGGBB`, or `#RRGGBBAA` into `(a, r, g, b)`.
pub fn parse_hex_color(s: &str) -> Option<(u8, u8, u8, u8)> {
    let hex = s.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some((255, r, g, b))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((255, r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some((a, r, g, b))
        }
        _ => None,
    }
}

/// Ensures `user.css` exists with a short comment and returns a JS snippet that injects it into
/// every loaded document when non-empty.
pub fn load_user_css_script(path: &Path) -> Option<String> {
    if !path.exists() {
        let _ = crate::paths::write_atomic(
            path,
            b"/* Tachyon global website CSS.\n * Rules added here are injected into every web page on load.\n * Example:\n *   *, *::before, *::after { scroll-behavior: auto !important; }\n */\n",
        );
        return None;
    }
    let css = std::fs::read_to_string(path).ok()?;
    let trimmed = css.trim();
    if trimmed.is_empty() {
        return None;
    }
    // A universal selector is a real rule. Skip only a comment-only file.
    if trimmed
        .strip_prefix("/*")
        .and_then(|s| s.split_once("*/"))
        .is_some_and(|(_, rest)| rest.trim().is_empty())
    {
        return None;
    }
    let json_css = serde_json::to_string(&css).ok()?;
    Some(format!(
        "(() => {{\
            const css = {json_css};\
            const apply = () => {{\
                const old = document.getElementById('tachyon-user-css'); if (old) {{ if (old.textContent !== css) old.textContent = css; return; }}\
                const s = document.createElement('style');\
                s.id = 'tachyon-user-css';\
                s.textContent = css;\
                (document.head || document.documentElement).appendChild(s);\
            }};\
            if (document.head || document.documentElement) apply();\
            else document.addEventListener('DOMContentLoaded', apply, {{ once: true }});\
        }})();"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_window_matches_the_default_theme() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{Platform, PlatformError, WindowAdapter};
        use slint::ComponentHandle;

        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<std::rc::Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
            }
        }

        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let window = crate::app::AppWindow::new().unwrap();
        let ui = window.global::<crate::app::Theme>();
        let config = ThemeConfig::default();
        assert_eq!(ui.get_tab_height(), config.tab_height as f32);
        assert_eq!(ui.get_toolbar_height(), config.toolbar_height as f32);
        // Check the standalone palette and the initial values used for custom themes.
        for custom in [false, true] {
            ui.set_use_custom(custom);
            for (hex, actual) in [
                (&config.frame, ui.get_frame()),
                (&config.surface, ui.get_surface()),
                (&config.page, ui.get_page()),
                (&config.field, ui.get_field()),
                (&config.field_hover, ui.get_field_hover()),
                (&config.text, ui.get_text()),
                (&config.icon, ui.get_icon()),
                (&config.dim, ui.get_dim()),
                (&config.border, ui.get_border()),
                (&config.tab_hover, ui.get_tab_hover()),
                (&config.accent, ui.get_accent()),
                (&config.danger, ui.get_danger()),
                (&config.agent_bg, ui.get_agent_bg()),
                (&config.agent_accent, ui.get_agent_accent()),
                (&config.agent_badge_bg, ui.get_agent_badge_bg()),
                (&config.agent_badge_fg, ui.get_agent_badge_fg()),
            ] {
                let (a, r, g, b) = parse_hex_color(hex).unwrap();
                assert_eq!(actual, slint::Color::from_argb_u8(a, r, g, b));
            }
        }
    }

    #[test]
    fn an_unreadable_theme_is_left_as_it_is() {
        let dir = crate::storage::TestDir::new();
        let path = dir.join("theme.toml");
        std::fs::write(&path, b"frame = \"#000\"\n\xff").unwrap();
        assert!(ThemeConfig::load(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"frame = \"#000\"\n\xff");
    }

    #[test]
    fn untouched_old_defaults_move_to_the_black_default() {
        for old in ThemeConfig::legacy_defaults() {
            let text = toml::to_string_pretty(&old).unwrap();
            let (theme, migrated) = ThemeConfig::parse(&text).unwrap();
            assert!(migrated);
            assert_eq!(theme, ThemeConfig::default());
        }
    }

    #[test]
    fn edited_themes_are_kept() {
        let [mut edited, _] = ThemeConfig::legacy_defaults();
        edited.accent = "#ff8800".into();
        let text = toml::to_string_pretty(&edited).unwrap();
        let (theme, migrated) = ThemeConfig::parse(&text).unwrap();
        assert!(!migrated);
        assert_eq!(theme, edited);
    }

    /// The UI asks for its font by family name, and Slint quietly draws in a system font when no
    /// loaded font has that name, so the bundled file has to carry the name app.slint asks for.
    #[test]
    fn bundled_font_is_the_one_the_ui_asks_for() {
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("import \"../assets/fonts/TachyonInter.ttf\";"));
        let family = slint
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("out property <string> font-family: \"")
            })
            .and_then(|rest| rest.strip_suffix("\";"))
            .expect("Theme.font-family in app.slint");
        let face = ttf_parser::Face::parse(include_bytes!("../assets/fonts/TachyonInter.ttf"), 0)
            .expect("the bundled font parses");
        let names: Vec<String> = face
            .names()
            .into_iter()
            .filter(|name| name.name_id == ttf_parser::name_id::FAMILY)
            .filter_map(|name| name.to_string())
            .collect();
        assert!(
            names.iter().any(|name| name == family),
            "{names:?} has no {family}"
        );

        // Regular, semibold and bold all come from the one variable font.
        let weight = face
            .variation_axes()
            .into_iter()
            .find(|axis| axis.tag == ttf_parser::Tag::from_bytes(b"wght"))
            .expect("a weight axis");
        assert!(weight.min_value <= 400.0 && weight.max_value >= 700.0);

        // Latin with accents, Greek, Cyrillic, Vietnamese, and the symbols the UI writes.
        for c in "Tachyon äöüß ÆØ ŁŞ Ωλ Жя ệ •…—→±×°»".chars() {
            assert!(
                c == ' ' || face.glyph_index(c).is_some(),
                "no glyph for {c}"
            );
        }
    }
}
