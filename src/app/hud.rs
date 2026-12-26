//! Owned windows above the native page. Only the zoom controls accept pointer input.

use super::*;
use slint::winit_030::{EventResult, WinitWindowAccessor};

#[derive(Default)]
pub(super) struct Huds {
    link: Option<Popup>,
    transient: Option<Popup>,
    timeout: slint::Timer,
}

struct Popup(BrowserHud);

impl Drop for Popup {
    fn drop(&mut self) {
        if let Err(e) = self.0.hide() {
            log!("Cannot hide browser popup: {e}");
        }
    }
}

fn percent(factor: f64) -> i32 {
    (factor * 100.0).round() as i32
}

fn position(
    kind: HudKind,
    area: Bounds,
    size: (i32, i32),
    anchor: (i32, i32),
    scale: f32,
) -> (i32, i32) {
    let (w, h) = size;
    match kind {
        HudKind::Link => (area.left, area.bottom - h),
        HudKind::Fullscreen => (
            area.left + (area.width() - w) / 2,
            area.top + (16.0 * scale).round() as i32,
        ),
        HudKind::Zoom => (
            (anchor.0 - w).max(0),
            anchor.1 + (4.0 * scale).round() as i32,
        ),
    }
}

impl App {
    fn hud_foreground(&self) -> bool {
        !self.minimized
            && !self.occluded
            && self.focused == self.win
            && self
                .hwnd
                .is_some_and(|owner| owner == win::foreground_window())
    }

    fn make_hud(&self, owner: NativeWindow, kind: HudKind) -> Result<Popup, slint::PlatformError> {
        let color = self.ui.global::<Theme>().get_popup_border();
        win::own_later_windows(owner);
        let popup = win::make_menu(
            (color.red(), color.green(), color.blue()),
            false,
            BrowserHud::new,
        )?;
        theme_globals(&self.theme, &popup.global::<Theme>());
        popup.set_kind(kind);
        popup.set_outline(!win::draws_menu_frame());
        let win = self.win;
        popup.on_resized(move || post(Event::Ui(win, UiEvent::PlaceHuds)));
        popup.on_zoom(move |step| {
            let action = match step {
                -1 => Shortcut::ZoomOut,
                0 => Shortcut::ResetZoom,
                _ => Shortcut::ZoomIn,
            };
            post(Event::Ui(win, UiEvent::Command(action)));
        });
        let ready = Cell::new(false);
        popup.window().on_winit_window_event(move |window, _| {
            if !ready.get() {
                if let Some(_native) = win::window_of(window) {
                    #[cfg(windows)]
                    win::quiet_notice(_native);
                    #[cfg(target_os = "linux")]
                    win::set_menu_owner(_native, owner);
                    if kind != HudKind::Zoom {
                        #[cfg(windows)]
                        win::pass_through(_native);
                        #[cfg(not(windows))]
                        window.with_winit_window(|w| {
                            if let Err(e) = w.set_cursor_hittest(false) {
                                log!("Cannot make browser popup transparent to clicks: {e}");
                            }
                        });
                    }
                    ready.set(true);
                }
            }
            EventResult::Propagate
        });
        Ok(Popup(popup))
    }

    pub(super) fn place_huds(&self) {
        let Some(owner) = self.hwnd else { return };
        for Popup(popup) in self.huds.link.iter().chain(&self.huds.transient) {
            let scale = self.ui.window().scale_factor();
            let px = |n: f32| (n * scale).round() as i32;
            let (origin, width) = win::client_origin_and_width(owner);
            let area = self.web_view_bounds();
            let kind = popup.get_kind();
            let available = if kind == HudKind::Link {
                area.width()
            } else {
                width
            };
            popup.set_available_width(available.max(1) as f32 / scale);
            let size = (
                px(popup.get_natural_width()),
                px(popup.get_natural_height()),
            );
            let anchor = (px(self.ui.get_zoom_right()), px(self.ui.get_zoom_bottom()));
            let area = if kind == HudKind::Fullscreen {
                Bounds {
                    right: width,
                    ..Default::default()
                }
            } else {
                area
            };
            let (x, y) = position(kind, area, size, anchor, scale);
            popup
                .window()
                .set_position(slint::PhysicalPosition::new(origin.0 + x, origin.1 + y));
        }
    }

    fn show_hud(&mut self, kind: HudKind, message: SharedString) {
        let Some(owner) = self.hwnd else { return };
        if !self.hud_foreground() {
            self.dismiss_huds();
            return;
        }
        let link = kind == HudKind::Link;
        let slot = if link {
            &mut self.huds.link
        } else {
            &mut self.huds.transient
        };
        if let Some(Popup(popup)) = slot.as_ref().filter(|p| p.0.get_kind() == kind) {
            popup.set_message(message);
        } else {
            let popup = match self.make_hud(owner, kind) {
                Ok(popup) => popup,
                Err(e) => {
                    log!("Cannot create browser popup: {e}");
                    return;
                }
            };
            popup.0.set_message(message);
            if !link {
                self.ui.set_zoom_open(kind == HudKind::Zoom);
            }
            let window = popup.0.clone_strong();
            if link {
                self.huds.link = Some(popup);
            } else {
                self.huds.transient = Some(popup);
            }
            self.place_huds();
            if let Err(e) = window.show() {
                log!("Cannot show browser popup: {e}");
                self.dismiss_huds();
                return;
            }
        }
        if !link {
            let win = self.win;
            self.huds.timeout.start(
                slint::TimerMode::SingleShot,
                Duration::from_secs(3),
                move || {
                    post(Event::Ui(win, UiEvent::HudTimeout));
                },
            );
        }
    }

    pub(super) fn dismiss_transient(&mut self) {
        self.huds.timeout.stop();
        self.huds.transient = None;
        self.ui.set_zoom_open(false);
    }

    pub(super) fn hud_timeout(&mut self) {
        // Another zoom command may have restarted the timer while this event was queued.
        if !self.huds.timeout.running() {
            self.dismiss_transient();
        }
    }

    pub(super) fn dismiss_huds(&mut self) {
        self.dismiss_transient();
        self.dismiss_link();
    }

    pub(super) fn dismiss_link(&mut self) {
        if self.huds.link.take().is_some() {
            self.with_active_view(WebView::clear_status);
        }
    }

    pub(super) fn dismiss_on_source_change(&mut self) {
        // Keep the fullscreen exit hint for its full timer so pushState cannot hide it.
        let fullscreen = self
            .huds
            .transient
            .as_ref()
            .is_some_and(|p| p.0.get_kind() == HudKind::Fullscreen);
        if !fullscreen {
            self.dismiss_transient();
        }
        self.dismiss_link();
    }

    pub(super) fn hover_url(&mut self, url: String) {
        if url.is_empty() || !self.web_shown() || self.tabs[self.active].agent {
            self.huds.link = None;
        } else {
            self.show_hud(HudKind::Link, url.into());
        }
    }

    pub(super) fn fullscreen_hint(&mut self) {
        self.dismiss_huds();
        if self.page_fullscreen || self.user_fullscreen {
            let key = if self.page_fullscreen { "Esc" } else { "F11" };
            self.show_hud(
                HudKind::Fullscreen,
                format!("Press {key} to exit full screen").into(),
            );
        }
    }

    pub(super) fn refresh_zoom(&self) {
        let zoom = self
            .tabs
            .get(self.active)
            .filter(|t| t.blocked.is_none() && t.cert_error.is_none())
            .and_then(|t| t.view.as_ref())
            .map_or(0, |v| percent(v.zoom()));
        if zoom == self.ui.get_zoom_percent() {
            return;
        }
        self.ui.set_zoom_percent(zoom);
        if self.ui.get_zoom_open() {
            if let Some(Popup(popup)) = &self.huds.transient {
                popup.set_message(format!("{zoom}%").into());
            }
        }
    }

    pub(super) fn show_zoom(&mut self) {
        self.refresh_zoom();
        if self.web_shown() && !self.ui.get_fullscreen() && self.ui.get_zoom_percent() > 0 {
            self.show_hud(
                HudKind::Zoom,
                format!("{}%", self.ui.get_zoom_percent()).into(),
            );
        }
    }

    pub(super) fn scale_changed(&mut self) {
        if let Some(view) = &self.tabs[self.active].view {
            let factor = view.zoom();
            if percent(factor) != self.ui.get_zoom_percent() {
                self.set_site_zoom(self.active, factor);
                self.show_zoom();
            }
        }
    }
}

#[cfg(all(test, windows))]
impl Huds {
    pub(super) fn has_transient(&self, kind: HudKind) -> bool {
        self.transient
            .as_ref()
            .is_some_and(|p| p.0.get_kind() == kind)
    }

    pub(super) fn has_link(&self) -> bool {
        self.link.is_some()
    }

    pub(super) fn timer_running(&self) -> bool {
        self.timeout.running()
    }

    pub(super) fn seed_transient(&mut self, kind: HudKind) {
        let popup = BrowserHud::new().unwrap();
        popup.set_kind(kind);
        popup.show().unwrap();
        self.transient = Some(Popup(popup));
        self.timeout
            .start(slint::TimerMode::SingleShot, Duration::from_secs(3), || {});
    }

    pub(super) fn seed_link(&mut self) {
        let popup = BrowserHud::new().unwrap();
        popup.set_kind(HudKind::Link);
        popup.show().unwrap();
        self.link = Some(Popup(popup));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_follow_the_docked_view_and_scaled_toolbar() {
        let area = Bounds {
            left: 320,
            top: 120,
            right: 1320,
            bottom: 840,
        };
        let locate = |kind| position(kind, area, (300, 48), (1100, 100), 1.5);
        assert_eq!(locate(HudKind::Link), (320, 792));
        assert_eq!(locate(HudKind::Zoom), (800, 106));
        assert_eq!(locate(HudKind::Fullscreen), (670, 144));
        assert_eq!(percent(1.099999), 110);
    }
}
