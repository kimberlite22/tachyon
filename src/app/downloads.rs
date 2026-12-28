use super::*;
use cef::ImplDownloadItemCallback;
use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
use webview::DownloadUpdate;

pub(super) enum Audience {
    User {
        private: bool,
        pending: Option<Control>,
    },
    Agent {
        callback: Option<cef::DownloadItemCallback>,
        pending_cancel: bool,
    },
    Unlisted,
}

#[derive(Debug)]
pub enum Action {
    Toggle,
    Dismiss(Option<(i32, i32)>),
    Control(u64, Control),
    Open(u64),
    Reveal(u64),
}

#[derive(Clone, Copy, Debug)]
pub enum Control {
    Pause,
    Resume,
    Cancel,
}

impl Control {
    fn apply(self, callback: &cef::DownloadItemCallback) {
        match self {
            Self::Pause => callback.pause(),
            Self::Resume => callback.resume(),
            Self::Cancel => callback.cancel(),
        }
    }
}

#[derive(Default)]
pub(super) struct Downloads {
    ordinary: History,
    private: History,
    popup: Option<Popup>,
    closed_by_press: Option<(Instant, WinId, (i32, i32))>,
}

#[derive(Default)]
struct History {
    entries: VecDeque<DownloadUpdate>,
    unseen: bool,
}

struct Popup {
    window: DownloadsPopup,
    rows: Rc<VecModel<DownloadRow>>,
    owner: WinId,
    private: bool,
}

fn size(bytes: i64) -> String {
    let mut value = bytes.max(0) as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if value < 1024.0 || unit == "TB" {
            return if unit == "B" {
                format!("{value} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    unreachable!()
}

fn name(item: &DownloadUpdate) -> &str {
    Path::new(&item.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Download")
}

pub(super) fn row(item: &DownloadUpdate) -> DownloadRow {
    let received = size(item.received);
    let paused = item.state == DownloadState::InProgress && item.paused;
    let mut status = match item.state {
        DownloadState::InProgress if item.total > 0 => {
            format!("{received} of {}", size(item.total))
        }
        DownloadState::InProgress => format!("{received} received"),
        DownloadState::Completed => format!("Completed, {received}"),
        DownloadState::Canceled => format!("Canceled, {received}"),
        DownloadState::Interrupted => format!("Interrupted, {received}"),
    };
    if paused {
        status.insert_str(0, "Paused, ");
    }
    DownloadRow {
        paused,
        id: item.id.to_string().into(),
        name: name(item).into(),
        status: status.into(),
        running: item.state == DownloadState::InProgress,
        completed: item.state == DownloadState::Completed && Path::new(&item.path).is_absolute(),
        progress: if item.total > 0 {
            (item.received as f32 / item.total as f32).clamp(0., 1.)
        } else {
            -1.
        },
    }
}

impl History {
    fn running(&self) -> usize {
        self.entries
            .iter()
            .take_while(|d| d.state == DownloadState::InProgress)
            .count()
    }

    fn set_button(&self, ui: &AppWindow) {
        ui.set_downloads_visible(!self.entries.is_empty());
        ui.set_downloading(self.running() > 0);
        ui.set_download_done(self.unseen);
    }

    // Active first, then most recently finished. Ordinary progress changes just one visible row.
    fn update(&mut self, mut item: DownloadUpdate, popup: Option<&Popup>) {
        let active = item.state == DownloadState::InProgress;
        let old = self
            .entries
            .iter()
            .take(self.running())
            .position(|d| d.id == item.id);
        if let Some(i) = old {
            let previous = &mut self.entries[i];
            if item.path.is_empty() && item.state != DownloadState::Completed {
                item.path = std::mem::take(&mut previous.path);
            }
            if active {
                if item.callback.is_none() {
                    item.callback = previous.callback.take();
                }
                *previous = item;
                if let Some(p) = popup {
                    p.rows.set_row_data(i, row(previous));
                }
                return;
            }
            self.entries.remove(i);
            if let Some(p) = popup {
                p.rows.remove(i);
            }
        }
        let index = if active { 0 } else { self.running() };
        if !active {
            self.unseen = popup.is_none();
        }
        self.entries.insert(index, item);
        if let Some(p) = popup {
            p.rows.insert(index, row(&self.entries[index]));
        }
    }
}

impl Downloads {
    fn history(&self, private: bool) -> &History {
        if private {
            &self.private
        } else {
            &self.ordinary
        }
    }

    fn hide(&mut self) {
        if let Some(p) = self.popup.take() {
            let _ = p.window.hide();
        }
    }
}

impl App {
    fn private_downloads(&self) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.private)
    }

    pub(super) fn forget_private_downloads(&mut self) {
        if !self.all_tabs().any(|t| t.private) {
            self.downloads.private = History::default();
            for audience in self.downloads_running.values_mut() {
                if matches!(audience, Audience::User { private: true, .. }) {
                    *audience = Audience::Unlisted;
                }
            }
            if self.downloads.popup.as_ref().is_some_and(|p| p.private) {
                self.downloads.hide();
            }
        }
    }

    pub(super) fn sync_download_button(&mut self) {
        let private = self.private_downloads();
        if self
            .downloads
            .popup
            .as_ref()
            .is_some_and(|p| p.owner == self.win && p.private != private)
        {
            self.close_downloads();
        }
        self.downloads.history(private).set_button(&self.ui);
        self.ui.set_downloads_open(
            self.downloads
                .popup
                .as_ref()
                .is_some_and(|p| p.owner == self.win),
        );
    }

    fn update_buttons(&self) {
        let set = |ui: &AppWindow, win, tab: Option<&Tab>| {
            self.downloads
                .history(tab.is_some_and(|t| t.private))
                .set_button(ui);
            ui.set_downloads_open(
                self.downloads
                    .popup
                    .as_ref()
                    .is_some_and(|p| p.owner == win),
            );
        };
        for w in self.windows() {
            set(&w.ui, w.win, w.tabs.get(w.active));
        }
    }

    pub(super) fn on_download(&mut self, item: DownloadUpdate) {
        let id = item.id;
        let state = item.state;
        let tab = item.tab;
        // Save the audience once. A trusted click, tab close or MCP history eviction
        // during the transfer must never move a file to another list.
        let starting = !self.downloads_running.contains_key(&id);
        let user_private = if state != DownloadState::InProgress {
            match self.downloads_running.remove(&id) {
                Some(Audience::User { private, .. }) => {
                    self.plugin_download(id, state, &item.path, tab);
                    Some(private)
                }
                Some(Audience::Agent { .. }) => {
                    self.plugin_download(id, state, &item.path, tab);
                    self.record_download(&item);
                    return;
                }
                Some(Audience::Unlisted) => {
                    self.plugin_download(id, state, &item.path, tab);
                    return;
                }
                None => {
                    // Immediate failures (e.g. 404/network error or agent filesystem rejection)
                    // arrive without a prior InProgress event.
                    self.record_download(&item);
                    return;
                }
            }
        } else if let Some(audience) = self.downloads_running.get_mut(&id) {
            match audience {
                Audience::User { private, pending } => {
                    if let Some(cb) = &item.callback {
                        if let Some(control) = pending.take() {
                            control.apply(cb);
                        }
                    }
                    Some(*private)
                }
                Audience::Agent {
                    callback,
                    pending_cancel,
                } => {
                    if let Some(cb) = &item.callback {
                        if *pending_cancel {
                            cb.cancel();
                            *pending_cancel = false;
                        }
                        *callback = Some(cb.clone());
                    }
                    self.record_download(&item);
                    return;
                }
                Audience::Unlisted => return,
            }
        } else if self.record_download(&item) {
            self.downloads_running.insert(
                id,
                Audience::Agent {
                    callback: item.callback.clone(),
                    pending_cancel: false,
                },
            );
            return;
        } else {
            let audience = self
                .all_tabs()
                .find(|t| t.id == tab && (!t.agent || t.work.important))
                .map_or(Audience::Unlisted, |t| Audience::User {
                    private: t.private,
                    pending: None,
                });
            let private = match audience {
                Audience::User { private, .. } => Some(private),
                _ => None,
            };
            self.downloads_running.insert(id, audience);
            private
        };
        let Some(private) = user_private else {
            return;
        };

        if !private {
            if state == DownloadState::Completed {
                self.set_status(&format!("Downloaded {}", name(&item)));
            } else if state == DownloadState::Interrupted {
                self.notices.add(
                    notices::Topic::Download,
                    format!("{} did not finish downloading.", name(&item)),
                    None,
                );
                self.refresh_notices();
            }
        }
        let history = if private {
            &mut self.downloads.private
        } else {
            &mut self.downloads.ordinary
        };
        history.update(
            item,
            self.downloads
                .popup
                .as_ref()
                .filter(|p| p.private == private),
        );
        if starting || state != DownloadState::InProgress {
            self.update_buttons();
        }
    }

    pub(super) fn cancel_agent_download(
        &mut self,
        who: &mcp::agent::Identity,
        id: u64,
    ) -> Result<serde_json::Value, String> {
        let current = self
            .download_history
            .iter()
            .find(|d| d.id == id && d.owner == who.session)
            .ok_or_else(|| "Download not found".to_string())?;
        if current.state == DownloadState::InProgress {
            if let Some(Audience::Agent {
                callback,
                pending_cancel,
            }) = self.downloads_running.get_mut(&id)
            {
                if let Some(cb) = callback {
                    cb.cancel();
                } else {
                    *pending_cancel = true;
                }
            }
        }
        Ok(serde_json::json!(current))
    }

    pub(super) fn close_downloads(&mut self) {
        if self
            .downloads
            .popup
            .as_ref()
            .is_some_and(|p| p.owner == self.win)
        {
            self.downloads.hide();
            self.ui.set_downloads_open(false);
        }
    }

    pub(super) fn toggle_downloads(&mut self, clicked: bool) {
        let Some(owner) = self.hwnd else { return };
        let private = self.private_downloads();
        if self
            .downloads
            .popup
            .as_ref()
            .is_some_and(|p| p.owner == self.win)
        {
            self.close_downloads();
            return;
        }
        self.downloads.hide();
        if self.downloads.history(private).entries.is_empty() {
            self.open_downloads_folder();
            return;
        }
        let side = self.ui.get_download_size();
        let Some(button) = self.screen_rect([
            self.ui.get_download_x(),
            self.ui.get_download_y(),
            side,
            side,
        ]) else {
            return;
        };
        if self
            .downloads
            .closed_by_press
            .take()
            .is_some_and(|(at, win, (x, y))| {
                clicked
                    && at.elapsed() < menu::TOGGLE_GRACE
                    && win == self.win
                    && (button.left..button.right).contains(&x)
                    && (button.top..button.bottom).contains(&y)
            })
        {
            return;
        }

        let border = menu::rgb(self.ui.global::<Theme>().get_popup_border());
        win::own_later_windows(owner);
        let popup = match win::make_menu(border, true, DownloadsPopup::new) {
            Ok(popup) => popup,
            Err(e) => {
                self.download_error(format!("Could not create Downloads: {e}"));
                return;
            }
        };
        theme_globals(&self.theme, &popup.global::<Theme>());
        popup.set_outline(!win::draws_menu_frame());
        let history = self.downloads.history(private);
        let rows = Rc::new(VecModel::from(
            history.entries.iter().map(row).collect::<Vec<_>>(),
        ));
        popup.set_items(ModelRc::from(rows.clone()));
        let win = self.win;
        let send = move |action| post(Event::Ui(win, UiEvent::Downloads(action)));
        popup.on_dismiss(move || send(Action::Dismiss(None)));
        let control = move |id: SharedString, action| {
            if let Ok(id) = id.parse() {
                send(Action::Control(id, action));
            }
        };
        popup.on_pause(move |id| control(id, Control::Pause));
        popup.on_resume(move |id| control(id, Control::Resume));
        popup.on_cancel(move |id| control(id, Control::Cancel));
        popup.on_open_file(move |id| {
            if let Ok(id) = id.parse() {
                send(Action::Open(id));
            }
        });
        popup.on_show_in_folder(move |id| {
            if let Ok(id) = id.parse() {
                send(Action::Reveal(id));
            }
        });
        popup.window().on_close_requested(move || {
            send(Action::Dismiss(None));
            slint::CloseRequestResponse::KeepWindowShown
        });
        #[cfg(target_os = "linux")]
        let owned = Cell::new(false);
        popup.window().on_winit_window_event(move |_window, event| {
            #[cfg(target_os = "linux")]
            if !owned.get() {
                if let Some(hwnd) = win::window_of(_window) {
                    win::set_menu_owner(hwnd, owner);
                    owned.set(true);
                }
            }
            if let WindowEvent::Focused(false) = event {
                send(Action::Dismiss(
                    win::primary_button_down().then(win::cursor_pos),
                ));
            }
            EventResult::Propagate
        });

        let scale = self.ui.window().scale_factor();
        let area = win::work_area_at((button.right, button.bottom));
        popup.set_height_limit(
            popup
                .get_height_limit()
                .min((area.bottom - area.top) as f32 / scale),
        );
        let px = |v: f32| (v * scale).round() as i32;
        let size = (
            px(popup.get_natural_width()),
            px(popup.get_natural_height()),
        );
        let (x, y) = menu::place(
            Anchor::Below {
                button,
                right_aligned: true,
            },
            size,
            area,
            px(menu::GAP),
        );
        popup
            .window()
            .set_position(slint::PhysicalPosition::new(x, y));
        if let Err(e) = popup.show() {
            self.download_error(format!("Could not show Downloads: {e}"));
            return;
        }
        self.downloads.popup = Some(Popup {
            window: popup,
            rows,
            owner: win,
            private,
        });
        if private {
            self.downloads.private.unseen = false;
        } else {
            self.downloads.ordinary.unseen = false;
        }
        self.update_buttons();
    }

    fn download_error(&mut self, message: String) {
        self.notices.add(notices::Topic::Download, message, None);
        self.refresh_notices();
    }

    fn open_downloads_folder(&mut self) {
        let dir = webview::default_downloads_dir();
        if std::fs::create_dir_all(&dir).is_err() || !win::try_shell_open(&dir) {
            self.download_error("Could not open the downloads folder.".into());
        }
    }

    pub(super) fn download_action(&mut self, action: Action) {
        if matches!(action, Action::Toggle) {
            self.toggle_downloads(true);
            return;
        }
        let Some(p) = self
            .downloads
            .popup
            .as_ref()
            .filter(|p| p.owner == self.win)
        else {
            return;
        };
        let history = if p.private {
            &mut self.downloads.private
        } else {
            &mut self.downloads.ordinary
        };
        match action {
            Action::Toggle => unreachable!(),
            Action::Dismiss(press) => {
                self.downloads.closed_by_press =
                    press.map(|point| (Instant::now(), self.win, point));
                self.close_downloads();
            }
            Action::Control(id, control) => {
                let Some(item) = history
                    .entries
                    .iter()
                    .take_while(|d| d.state == DownloadState::InProgress)
                    .find(|d| d.id == id)
                else {
                    return;
                };
                if let Some(cb) = &item.callback {
                    control.apply(cb);
                } else if let Some(Audience::User { pending, .. }) =
                    self.downloads_running.get_mut(&id)
                {
                    // OnBeforeDownload precedes the first controllable OnDownloadUpdated.
                    if !matches!(pending, Some(Control::Cancel)) {
                        *pending = Some(control);
                    }
                }
            }
            Action::Open(id) | Action::Reveal(id) => {
                let Some(item) = history
                    .entries
                    .iter()
                    .find(|d| d.id == id && d.state == DownloadState::Completed)
                else {
                    return;
                };
                let path = PathBuf::from(&item.path);
                self.close_downloads();
                if !path.is_absolute() || !path.is_file() {
                    self.download_error("The downloaded file is no longer available.".into());
                } else if matches!(action, Action::Reveal(_)) {
                    if !win::show_in_folder(&path) {
                        self.download_error(
                            "Could not show the downloaded file in its folder.".into(),
                        );
                    }
                } else if !win::try_shell_open(&path) {
                    self.download_error("Could not open the downloaded file.".into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_and_pause_follow_the_transfer_until_it_finishes() {
        let mut history = History::default();
        let item = |id, state, path: &str, received, total| DownloadUpdate {
            id,
            state,
            path: path.into(),
            tab: 1,
            received,
            total,
            callback: None,
            paused: false,
            mime_type: String::new(),
            url: String::new(),
            error: None,
            explicit_owner: None,
            request_id: None,
        };
        use DownloadState::*;
        history.update(item(1, InProgress, "one.zip", 0, -1), None);
        history.update(item(2, InProgress, "two.zip", 0, 100), None);
        let mut paused = item(1, InProgress, "", 42, -1);
        paused.paused = true;
        history.update(paused, None);
        assert_eq!(history.entries.len(), 2);
        let first = row(&history.entries[1]);
        assert_eq!(first.name, "one.zip");
        assert!(first.progress < 0.);
        assert!(first.running && first.paused);
        assert!(!row(&history.entries[0]).paused);
        history.update(item(2, InProgress, "saved.zip", 50, 100), None);
        assert_eq!(row(&history.entries[0]).progress, 0.5);
        history.update(item(2, Interrupted, "", 50, 100), None);
        assert_eq!(history.running(), 1);
        assert!(history.unseen);
        assert_eq!(name(&history.entries[1]), "saved.zip");
        history.update(item(1, InProgress, "", 43, -1), None);
        let resumed = row(&history.entries[0]);
        assert!(!resumed.paused && resumed.running);
        assert_eq!(resumed.name, first.name);
        assert_ne!(resumed.status, first.status);
        history.update(item(1, Canceled, "", 42, -1), None);
        assert_eq!(history.running(), 0);
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[0].id, 1);
        assert!(history
            .entries
            .iter()
            .all(|d| !row(d).running && !row(d).paused));
    }
}
