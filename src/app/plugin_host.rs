//! The browser's side of plugins (see `crate::plugins`): what happens in it becomes their events,
//! their commands join the ⋮ menu and the keyboard, and Settings and agents switch, reload and
//! run them. With no plugin installed every hook here returns at its first check.

use super::*;
use crate::plugins::{self, DownloadEnd, Event as PluginEvent, EventKind, TabInfo};
use crate::shortcuts::Chord;
use serde_json::{json, Value};

/// The ⋮ menu's lines from this ID on are plugin commands, by their place in `App::plugin_menu`.
pub(super) const MENU_BASE: i32 = 1000;

use crate::mcp::agent::PluginAction;

/// The plugin host for `paths`. A plugin's exit reaches the UI thread as an event.
pub(super) fn host(paths: &Paths) -> plugins::Host {
    plugins::Host::new(
        paths.plugins_dir(),
        Arc::new(|id, generation, exit| {
            let _ = slint::invoke_from_event_loop(move || {
                post(Event::PluginExited(id, generation, exit))
            });
        }),
    )
}

impl Tab {
    fn plugin_info(&self) -> TabInfo {
        TabInfo {
            tab: self.id,
            url: self.url.clone(),
            title: self.title.clone(),
            private: self.private,
            agent: self.agent.then(|| {
                self.work
                    .owner
                    .as_ref()
                    .map(|o| o.session.clone())
                    .unwrap_or_default()
            }),
        }
    }
}

impl App {
    /// Reads the plugins folder once the MCP server runs, so the plugins that start with Tachyon
    /// get its URL.
    pub(super) fn load_plugins(&mut self) {
        self.plugins.mcp = plugins::Mcp {
            url: self.mcp_url.clone(),
            key: self.mcp_key,
        };
        self.plugins.load();
        if !self.plugins.plugins.is_empty() {
            log!(
                "plugins: {} in {}",
                self.plugins.plugins.len(),
                self.plugins.dir.display()
            );
        }
        self.after_plugins();
    }

    /// Shows the user what went wrong, each plugin in a notice of its own, and puts the plugins'
    /// state where Settings reads it. Returns what went wrong, for an agent that asked.
    fn after_plugins(&mut self) -> Vec<String> {
        let problems = self.plugins.take_problems();
        for problem in &problems {
            log!("plugin {}: {}", problem.id, problem.text);
            self.show_notice(
                notices::Topic::plugin(&problem.id),
                problem.text.clone(),
                Some(problem.details.clone()),
            );
        }
        let rows: Vec<PluginData> = self
            .plugins
            .plugins
            .iter()
            .map(|p| PluginData {
                id: p.id.as_str().into(),
                name: p.name().into(),
                enabled: p.enabled,
                error: p.error.as_deref().unwrap_or_default().into(),
            })
            .collect();
        self.models.plugins.set_vec(rows);
        problems.into_iter().map(|p| p.text).collect()
    }

    pub(super) fn plugin_exited(&mut self, id: String, generation: u64, exit: plugins::Exit) {
        debug!(
            "plugin {id}: process {generation} ended with {}",
            exit.status
        );
        self.plugins.exited(&id, generation, exit);
        self.after_plugins();
    }

    fn deliver(&mut self, event: PluginEvent) {
        self.plugins.deliver(&event);
        self.after_plugins();
    }

    // -----------------------------------------------------------------------------------------
    // Events

    /// A new tab. Who owns it and what it loads are settled after it is made, so the event goes
    /// out once the current event is handled, or before any later event about the same tab.
    pub(super) fn plugin_tab_opened(&mut self, id: TabId) {
        if !self.plugins.wants(EventKind::TabOpened) {
            return;
        }
        if self.plugin_opened.is_empty() {
            post(Event::PluginTabsOpened);
        }
        self.plugin_opened.push(id);
    }

    pub(super) fn flush_opened_tabs(&mut self) {
        for id in std::mem::take(&mut self.plugin_opened) {
            let info = self.all_tabs().find(|t| t.id == id).map(Tab::plugin_info);
            if let Some(info) = info {
                self.deliver(PluginEvent::TabOpened(info));
            }
        }
    }

    /// Tab `idx` of the window in hand is about to close.
    pub(super) fn plugin_tab_closing(&mut self, idx: usize) {
        self.flush_opened_tabs();
        if !self.plugins.wants(EventKind::TabClosed) {
            return;
        }
        if let Some(info) = self.tabs.get(idx).map(Tab::plugin_info) {
            self.deliver(PluginEvent::TabClosed(info));
        }
    }

    pub(super) fn plugin_page_loaded(&mut self, idx: usize) {
        self.flush_opened_tabs();
        if !self.plugins.wants(EventKind::PageLoaded) {
            return;
        }
        if let Some(info) = self.tabs.get(idx).map(Tab::plugin_info) {
            self.deliver(PluginEvent::PageLoaded(info));
        }
    }

    pub(super) fn plugin_download(
        &mut self,
        id: u64,
        state: DownloadState,
        path: &str,
        tab: TabId,
    ) {
        let end = match state {
            DownloadState::Completed => DownloadEnd::Completed,
            DownloadState::Canceled => DownloadEnd::Canceled,
            DownloadState::Interrupted => DownloadEnd::Interrupted,
            DownloadState::InProgress => return,
        };
        self.flush_opened_tabs();
        if !self.plugins.wants(EventKind::DownloadFinished) {
            return;
        }
        // A download outlives its tab; without it, it counts as private.
        let info = self.all_tabs().find(|t| t.id == tab).map_or_else(
            || TabInfo {
                tab,
                private: true,
                ..Default::default()
            },
            Tab::plugin_info,
        );
        self.deliver(PluginEvent::DownloadFinished {
            download: id,
            end,
            path: path.to_string(),
            tab: info,
        });
    }

    // -----------------------------------------------------------------------------------------
    // Commands

    /// Sends a plugin command, with `tab` or else the tab in front of the window in hand.
    pub(super) fn run_plugin_command(
        &mut self,
        id: &str,
        command: &str,
        tab: Option<TabId>,
    ) -> Result<TabId, String> {
        let tab = tab.or_else(|| self.tabs.get(self.active).map(|t| t.id));
        let result = self.plugins.run(id, command, tab);
        self.after_plugins();
        result.map(|_| tab.unwrap_or_default())
    }

    pub(super) fn run_plugin_shortcut(&mut self, chord: Chord) {
        if let Some((id, command)) = self.plugins.shortcut(chord) {
            if let Err(e) = self.run_plugin_command(&id, &command, None) {
                self.set_status(&e);
            }
        }
    }

    /// The ⋮ menu's plugin lines: one per plugin that is on and has commands, opening its
    /// commands beside it.
    pub(super) fn plugin_menu_lines(&mut self) -> Vec<Line> {
        self.plugin_menu.clear();
        let mut lines = Vec::new();
        for p in self.plugins.plugins.iter().filter(|p| p.enabled) {
            let Ok(manifest) = &p.manifest else { continue };
            if manifest.commands.is_empty() {
                continue;
            }
            let sub = manifest
                .commands
                .iter()
                .map(|c| {
                    let id = MENU_BASE + self.plugin_menu.len() as i32;
                    self.plugin_menu.push((p.id.clone(), c.id.clone()));
                    let keys = self
                        .plugins
                        .key_of(&p.id, &c.id)
                        .map(|k| k.to_string())
                        .unwrap_or_default();
                    Line {
                        entry: menu::line(id, &c.title, &keys, ""),
                        sub: Vec::new(),
                    }
                })
                .collect();
            lines.push(menu::plugin_line(&manifest.name, sub));
        }
        lines
    }

    pub(super) fn plugin_menu_picked(&mut self, id: i32) {
        let picked = usize::try_from(id - MENU_BASE)
            .ok()
            .and_then(|i| self.plugin_menu.get(i).cloned());
        if let Some((plugin, command)) = picked {
            if let Err(e) = self.run_plugin_command(&plugin, &command, None) {
                self.set_status(&e);
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Settings

    pub(super) fn toggle_plugin(&mut self, id: String, on: bool) {
        if let Err(e) = self.plugins.set_enabled(&id, on) {
            self.set_status(&e);
        }
        self.after_plugins();
    }

    /// Opens a plugin's folder, or the plugins folder (made on the way) for an empty ID.
    pub(super) fn open_plugin_folder(&mut self, id: String) {
        let folder = self.plugins.dir.join(&id);
        if !id.is_empty() && !plugins::valid_id(&id) {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&folder) {
            self.set_status(&format!("Could not make the plugins folder: {e}"));
            return;
        }
        win::shell_open(&folder);
    }

    /// Stops every plugin and reads the folder again.
    pub(super) fn reload_plugins(&mut self) {
        self.plugins.load();
        let count = self.plugins.plugins.len();
        self.after_plugins();
        self.set_status(&match count {
            0 => "No plugins installed".to_string(),
            1 => "Reloaded 1 plugin".to_string(),
            n => format!("Reloaded {n} plugins"),
        });
    }

    // -----------------------------------------------------------------------------------------
    // Agents

    /// The `plugins` tool. Whatever went wrong also shows to the user.
    pub(super) fn plugins_op(
        &mut self,
        action: PluginAction,
        tab: Option<TabId>,
    ) -> Result<Value, String> {
        let done = match action {
            PluginAction::List => json!("listed"),
            PluginAction::Enable(id, on) => {
                self.plugins.set_enabled(&id, on)?;
                json!(if on { "enabled" } else { "disabled" })
            }
            PluginAction::Reload(None) => {
                self.plugins.load();
                json!("reloaded all")
            }
            PluginAction::Reload(Some(id)) => {
                self.plugins.reload(&id)?;
                json!("reloaded")
            }
            PluginAction::Run { plugin, command } => {
                let tab = self.run_plugin_command(&plugin, &command, tab)?;
                json!({"sent": command, "plugin": plugin, "tab": tab})
            }
        };
        let problems = self.after_plugins();
        let mut status = self.plugins.status();
        status["done"] = done;
        if !problems.is_empty() {
            status["problems"] = json!(problems);
        }
        Ok(status)
    }
}
