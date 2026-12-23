//! Plugins: programs that extend Tachyon itself. Each lives in a folder of its own under
//! `plugins/` in the data folder, named by its ID, with a `plugin.toml`:
//!
//! ```toml
//! name = "Event log"
//! run = "node plugin.mjs"            # started in the plugin's folder; any language
//! start = "on_demand"                # or "startup"
//! events = ["page_loaded"]           # tab_opened, tab_closed, page_loaded, download_finished
//!
//! [[commands]]
//! id = "page-title"
//! title = "Log page title"           # in the ⋮ menu, under the plugin's name
//! shortcut = "Ctrl+Shift+Y"          # optional
//! ```
//!
//! Tachyon writes the events a plugin asked for, and its commands as they are picked, to its
//! stdin as JSON lines. The plugin acts on the browser through the local MCP server, whose URL
//! and the plugin's own identity it finds in its environment, so it shows as "plugin <name>"
//! wherever agents are named. What it prints goes to `plugin.log` in its folder, which moves to
//! `plugin.old.log` at 4 MB and as the plugin starts again.
//!
//! With no plugin installed this costs nothing: no thread, timer, watcher or process. A running
//! plugin has three threads that sleep until there is work: one writes to its stdin, one copies
//! its output to its log, one waits for it to exit. It ends with Tachyon, also when Tachyon
//! crashes on Windows (a job object) and Linux (a parent-death signal); elsewhere its stdin
//! closes and it should exit then.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::shortcuts::Chord;

pub const MANIFEST: &str = "plugin.toml";
pub const LOG: &str = "plugin.log";
/// The output before the last `MAX_LOG_BYTES`, or from the run before.
pub const OLD_LOG: &str = "plugin.old.log";
/// What a plugin prints is kept to this much, as `tachyon.log` is. A plugin that wants more writes
/// a file of its own.
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;
/// When the old copy cannot be replaced, the log grows this much more before it tries again.
const RETRY_BYTES: u64 = 1024 * 1024;
/// Which plugins are switched off, by ID, as the extensions folder keeps its own.
const STATE: &str = ".tachyon-plugins.json";
/// Raised when a message changes in a way an existing plugin could misread.
pub const PROTOCOL: u32 = 1;
/// The end of `plugin.log` that a notice's Copy details carries.
const LOG_TAIL_LINES: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// As Tachyon starts.
    Startup,
    /// When one of its events or commands first fires.
    OnDemand,
}

impl Start {
    pub fn name(self) -> &'static str {
        match self {
            Start::Startup => "startup",
            Start::OnDemand => "on_demand",
        }
    }
}

/// What a plugin can ask to hear about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    TabOpened,
    TabClosed,
    PageLoaded,
    DownloadFinished,
}

impl EventKind {
    pub const ALL: [EventKind; 4] = [
        EventKind::TabOpened,
        EventKind::TabClosed,
        EventKind::PageLoaded,
        EventKind::DownloadFinished,
    ];

    pub fn name(self) -> &'static str {
        match self {
            EventKind::TabOpened => "tab_opened",
            EventKind::TabClosed => "tab_closed",
            EventKind::PageLoaded => "page_loaded",
            EventKind::DownloadFinished => "download_finished",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub id: String,
    pub title: String,
    pub shortcut: Option<Chord>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub description: String,
    /// The program and its arguments.
    pub run: Vec<String>,
    pub start: Start,
    pub commands: Vec<Command>,
    pub events: Vec<EventKind>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    name: String,
    #[serde(default)]
    description: String,
    run: String,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    events: Vec<String>,
    #[serde(default)]
    commands: Vec<RawCommand>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    id: String,
    title: String,
    #[serde(default)]
    shortcut: Option<String>,
}

/// Plain text of at most `limit` characters on one line.
fn one_line(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let raw: RawManifest =
            toml::from_str(text).map_err(|e| e.to_string().trim().to_string())?;
        let name = one_line(&raw.name, 48);
        if name.is_empty() {
            return Err("Give the plugin a name".into());
        }
        let run = split_command_line(&raw.run)?;
        if run.is_empty() {
            return Err("Say in run which program starts the plugin".into());
        }
        let start = match raw.start.as_deref() {
            None | Some("on_demand") => Start::OnDemand,
            Some("startup") => Start::Startup,
            Some(other) => {
                return Err(format!(
                    "Unknown start \"{other}\": use \"startup\" or \"on_demand\""
                ))
            }
        };
        let mut events = Vec::new();
        for name in &raw.events {
            let kind = EventKind::parse(name).ok_or_else(|| {
                let known: Vec<_> = EventKind::ALL.iter().map(|k| k.name()).collect();
                format!("Unknown event \"{name}\": use {}", known.join(", "))
            })?;
            if !events.contains(&kind) {
                events.push(kind);
            }
        }
        let mut commands: Vec<Command> = Vec::new();
        for raw in raw.commands {
            let valid = !raw.id.is_empty()
                && raw.id.len() <= 64
                && raw
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
            if !valid {
                return Err(format!(
                    "Command ID \"{}\" must be 1 to 64 letters, digits, dots, dashes or underscores",
                    raw.id
                ));
            }
            if commands.iter().any(|c| c.id == raw.id) {
                return Err(format!("Command ID \"{}\" is used twice", raw.id));
            }
            let title = one_line(&raw.title, 64);
            if title.is_empty() {
                return Err(format!("Give command \"{}\" a title", raw.id));
            }
            let shortcut = raw.shortcut.as_deref().map(Chord::parse).transpose()?;
            commands.push(Command {
                id: raw.id,
                title,
                shortcut,
            });
        }
        Ok(Manifest {
            name,
            description: one_line(&raw.description, 200),
            run,
            start,
            commands,
            events,
        })
    }
}

/// `run` split into the program and its arguments: spaces separate them, and double quotes keep
/// spaces in one ("C:\Program Files\nodejs\node.exe" plugin.mjs). Backslashes are kept as they
/// are, so Windows paths need no escaping.
pub fn split_command_line(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err("run has a quote that is not closed".into());
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

/// A tab as an event names it. What a plugin may see of it is decided per plugin: like an agent,
/// it sees the user's tabs and its own agent tabs in full, and of a private tab or another agent's
/// tab only that it is one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabInfo {
    pub tab: u64,
    pub url: String,
    pub title: String,
    pub private: bool,
    /// The agent session that owns the tab, for an agent's tab.
    pub agent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadEnd {
    Completed,
    Canceled,
    Interrupted,
}

impl DownloadEnd {
    fn name(self) -> &'static str {
        match self {
            DownloadEnd::Completed => "completed",
            DownloadEnd::Canceled => "canceled",
            DownloadEnd::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    TabOpened(TabInfo),
    TabClosed(TabInfo),
    PageLoaded(TabInfo),
    DownloadFinished {
        download: u64,
        end: DownloadEnd,
        path: String,
        tab: TabInfo,
    },
}

impl Event {
    pub fn kind(&self) -> EventKind {
        match self {
            Event::TabOpened(_) => EventKind::TabOpened,
            Event::TabClosed(_) => EventKind::TabClosed,
            Event::PageLoaded(_) => EventKind::PageLoaded,
            Event::DownloadFinished { .. } => EventKind::DownloadFinished,
        }
    }

    /// The JSON line plugin `session` reads, without its newline.
    pub fn line(&self, session: &str) -> String {
        let tab = match self {
            Event::TabOpened(tab)
            | Event::TabClosed(tab)
            | Event::PageLoaded(tab)
            | Event::DownloadFinished { tab, .. } => tab,
        };
        let mut message = json!({"type": self.kind().name(), "tab": tab.tab});
        let hidden = if tab.private {
            Some("private")
        } else if tab.agent.as_deref().is_some_and(|owner| owner != session) {
            Some("agent")
        } else {
            None
        };
        match hidden {
            Some(flag) => message[flag] = json!(true),
            None => {
                if !matches!(self, Event::DownloadFinished { .. }) {
                    message["url"] = json!(tab.url);
                    message["title"] = json!(tab.title);
                }
                if tab.agent.is_some() {
                    message["mine"] = json!(true);
                }
            }
        }
        if let Event::DownloadFinished {
            download,
            end,
            path,
            ..
        } = self
        {
            message["download"] = json!(download);
            message["state"] = json!(end.name());
            if hidden.is_none() {
                message["path"] = json!(path);
            }
        }
        message.to_string()
    }
}

/// The JSON line for a command picked from the menu, its shortcut or by an agent.
pub fn command_line(command: &str, tab: Option<u64>) -> String {
    json!({"type": "command", "command": command, "tab": tab}).to_string()
}

/// How a plugin process ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Exit {
    pub success: bool,
    /// "exit code 3", as the user reads it.
    pub status: String,
}

impl Exit {
    fn of(status: std::io::Result<std::process::ExitStatus>) -> Exit {
        match status {
            Ok(status) if status.success() => Exit {
                success: true,
                status: "exit code 0".into(),
            },
            Ok(status) => Exit {
                success: false,
                status: match status.code() {
                    Some(code) => format!("exit code {code}"),
                    None => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::process::ExitStatusExt;
                            format!("signal {}", status.signal().unwrap_or_default())
                        }
                        #[cfg(not(unix))]
                        {
                            "an unknown status".to_string()
                        }
                    }
                },
            },
            Err(e) => Exit {
                success: false,
                status: format!("an error while waiting for it: {e}"),
            },
        }
    }
}

/// Something the user must see: a notice about plugin `id`, with Copy details.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub id: String,
    pub text: String,
    pub details: String,
}

/// Called from a plugin's waiting thread when its process ends: plugin ID, start number, how.
pub type OnExit = Arc<dyn Fn(String, u64, Exit) + Send + Sync>;

pub struct Plugin {
    pub id: String,
    pub folder: PathBuf,
    pub manifest: Result<Manifest, String>,
    pub enabled: bool,
    /// What went wrong last, until it starts again.
    pub error: Option<String>,
    /// It stopped with an error: its events no longer start it, only a command or a reload.
    pub failed: bool,
    /// Counts its starts, so an exit report from an earlier process is told apart.
    pub generation: u64,
    process: Option<Process>,
}

impl Plugin {
    pub fn name(&self) -> &str {
        self.manifest.as_ref().map_or(&self.id, |m| &m.name)
    }

    pub fn running(&self) -> bool {
        self.process.is_some()
    }

    /// The agent session it acts as through the MCP server: the same on every start, so its
    /// tabs come back to it after a restart.
    pub fn session(&self) -> String {
        session_of(&self.id)
    }

    fn wants(&self, kind: EventKind) -> bool {
        self.enabled
            && self
                .manifest
                .as_ref()
                .is_ok_and(|m| m.events.contains(&kind))
    }
}

pub fn session_of(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("tachyon-plugin\0{id}"));
    digest.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// The MCP server a plugin drives Tachyon through, when it runs.
#[derive(Clone, Default)]
pub struct Mcp {
    pub url: String,
    pub key: Option<[u8; 32]>,
}

pub struct Host {
    pub dir: PathBuf,
    pub plugins: Vec<Plugin>,
    pub mcp: Mcp,
    on_exit: OnExit,
    problems: Vec<Problem>,
    /// Plugin shortcuts in force: the chord, plugin ID and command ID.
    keys: Vec<(Chord, String, String)>,
}

impl Host {
    pub fn new(dir: PathBuf, on_exit: OnExit) -> Self {
        Self {
            dir,
            plugins: Vec::new(),
            mcp: Mcp::default(),
            on_exit,
            problems: Vec::new(),
            keys: Vec::new(),
        }
    }

    /// What went wrong since the last call, for notices.
    pub fn take_problems(&mut self) -> Vec<Problem> {
        std::mem::take(&mut self.problems)
    }

    /// Reads the plugins folder again: every plugin stops, and those that start with Tachyon
    /// start again. A missing folder is no plugins.
    pub fn load(&mut self) {
        self.stop_all();
        self.plugins.clear();
        let enabled = self.enabled_map();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.update_keys();
                return;
            }
            Err(e) => {
                self.problems.push(Problem {
                    id: String::new(),
                    text: format!("Could not read the plugins folder: {e}"),
                    details: format!("{}\n{e}", self.dir.display()),
                });
                self.update_keys();
                return;
            }
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|id| !id.starts_with('.'))
            .collect();
        ids.sort();
        for id in ids {
            let on = enabled.get(&id).copied().unwrap_or(true);
            let plugin = self.read(id, on);
            self.plugins.push(plugin);
        }
        self.plugins.sort_by_cached_key(|p| p.name().to_lowercase());
        for i in 0..self.plugins.len() {
            self.report_manifest(i);
        }
        self.update_keys();
        self.start_at_startup(None);
    }

    /// Stops plugin `id` and reads its folder again, also one new since the last load. One whose
    /// folder is gone leaves the list.
    pub fn reload(&mut self, id: &str) -> Result<(), String> {
        let folder = self.dir.join(id);
        if !valid_id(id) || !folder.is_dir() {
            let Some(i) = self.plugins.iter().position(|p| p.id == id) else {
                return Err(format!(
                    "No plugin folder named \"{id}\" in {}",
                    self.dir.display()
                ));
            };
            self.plugins.remove(i);
            self.update_keys();
            return Ok(());
        }
        let on = self.enabled_map().get(id).copied().unwrap_or(true);
        let fresh = self.read(id.to_string(), on);
        let i = match self.plugins.iter().position(|p| p.id == id) {
            Some(i) => {
                let generation = self.plugins[i].generation;
                self.plugins[i] = fresh;
                // An exit report of the process it replaces must not count against it.
                self.plugins[i].generation = generation + 1;
                i
            }
            None => {
                self.plugins.push(fresh);
                self.plugins.len() - 1
            }
        };
        self.report_manifest(i);
        self.update_keys();
        self.start_at_startup(Some(id));
        Ok(())
    }

    fn read(&self, id: String, enabled: bool) -> Plugin {
        let folder = self.dir.join(&id);
        let manifest = match std::fs::read_to_string(folder.join(MANIFEST)) {
            Ok(text) => Manifest::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(format!("{MANIFEST} is missing"))
            }
            Err(e) => Err(format!("Could not read {MANIFEST}: {e}")),
        };
        Plugin {
            error: manifest.as_ref().err().cloned(),
            id,
            folder,
            manifest,
            enabled,
            failed: false,
            generation: 0,
            process: None,
        }
    }

    fn report_manifest(&mut self, i: usize) {
        let p = &self.plugins[i];
        if let (Err(e), true) = (&p.manifest, p.enabled) {
            let first = e.lines().next().unwrap_or_default();
            self.problems.push(Problem {
                id: p.id.clone(),
                text: format!("Plugin {} was not loaded: {first}", p.id),
                details: format!("{}\n\n{e}", p.folder.join(MANIFEST).display()),
            });
        }
    }

    fn start_at_startup(&mut self, only: Option<&str>) {
        for i in 0..self.plugins.len() {
            let p = &self.plugins[i];
            let starts = p.enabled
                && only.is_none_or(|id| id == p.id)
                && p.manifest.as_ref().is_ok_and(|m| m.start == Start::Startup);
            if starts {
                let _ = self.start(i);
            }
        }
    }

    fn state_file(&self) -> PathBuf {
        self.dir.join(STATE)
    }

    fn enabled_map(&self) -> HashMap<String, bool> {
        std::fs::read(self.state_file())
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    /// Switches plugin `id` on or off for good. Off stops it; on starts it if it starts with
    /// Tachyon.
    pub fn set_enabled(&mut self, id: &str, on: bool) -> Result<(), String> {
        let i = self.index(id)?;
        let mut map = self.enabled_map();
        map.insert(id.to_string(), on);
        let bytes = serde_json::to_vec_pretty(&map).map_err(|e| e.to_string())?;
        crate::paths::write_atomic(&self.state_file(), &bytes)
            .map_err(|e| format!("Could not save the plugin switch: {e}"))?;
        self.plugins[i].enabled = on;
        self.plugins[i].failed = false;
        if on {
            self.plugins[i].error = self.plugins[i].manifest.as_ref().err().cloned();
            self.report_manifest(i);
            self.start_at_startup(Some(id));
        } else {
            self.stop(i);
            self.plugins[i].error = None;
        }
        self.update_keys();
        Ok(())
    }

    fn index(&self, id: &str) -> Result<usize, String> {
        self.plugins
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| format!("No plugin \"{id}\". Reload to pick up a new folder."))
    }

    /// Whether any plugin listens for `kind`: callers skip building the event otherwise.
    pub fn wants(&self, kind: EventKind) -> bool {
        self.plugins.iter().any(|p| p.wants(kind))
    }

    /// Hands `event` to every plugin that asked for it, starting those not running. One that
    /// stopped with an error is left alone until a command or a reload starts it again.
    pub fn deliver(&mut self, event: &Event) {
        let kind = event.kind();
        for i in 0..self.plugins.len() {
            let p = &self.plugins[i];
            if !p.wants(kind) || (!p.running() && p.failed) {
                continue;
            }
            if self.start(i).is_ok() {
                let p = &self.plugins[i];
                let line = event.line(&p.session());
                self.send(i, line);
            }
        }
    }

    /// Sends command `command` of plugin `id` with the tab in front, starting the plugin if needed.
    pub fn run(&mut self, id: &str, command: &str, tab: Option<u64>) -> Result<(), String> {
        let i = self.index(id)?;
        let p = &self.plugins[i];
        if !p.enabled {
            return Err(format!("Plugin {id} is switched off"));
        }
        let manifest = p
            .manifest
            .as_ref()
            .map_err(|e| format!("Plugin {id}: {e}"))?;
        if !manifest.commands.iter().any(|c| c.id == command) {
            let known: Vec<_> = manifest.commands.iter().map(|c| c.id.as_str()).collect();
            return Err(format!(
                "Plugin {id} has no command \"{command}\". Its commands: {}",
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            ));
        }
        self.start(i)?;
        self.send(i, command_line(command, tab));
        Ok(())
    }

    /// The plugin command a plugin shortcut runs.
    pub fn shortcut(&self, chord: Chord) -> Option<(String, String)> {
        self.keys
            .iter()
            .find(|(c, ..)| *c == chord)
            .map(|(_, id, command)| (id.clone(), command.clone()))
    }

    /// The shortcut command `command` of plugin `id` holds, if it got the one it asked for.
    pub fn key_of(&self, id: &str, command: &str) -> Option<Chord> {
        self.keys
            .iter()
            .find(|(_, i, c)| i == id && c == command)
            .map(|(k, ..)| *k)
    }

    fn send(&mut self, i: usize, line: String) {
        let p = &mut self.plugins[i];
        if let Some(process) = &p.process {
            // A full stop of its input means it ended; its exit report says how.
            process.send(line);
        }
    }

    /// Starts plugin `i` unless it runs. A failure is kept as its error and reported.
    fn start(&mut self, i: usize) -> Result<(), String> {
        if self.plugins[i].running() {
            return Ok(());
        }
        let env = self.environment(i);
        let on_exit = self.on_exit.clone();
        let p = &mut self.plugins[i];
        let manifest = p.manifest.as_ref().map_err(Clone::clone)?;
        p.generation += 1;
        let (id, generation) = (p.id.clone(), p.generation);
        let exit = Box::new(move |exit| on_exit(id, generation, exit));
        match Process::spawn(&p.folder, &manifest.run, env, exit) {
            Ok(process) => {
                p.process = Some(process);
                p.failed = false;
                p.error = None;
                Ok(())
            }
            Err(e) => {
                p.failed = true;
                p.error = Some(format!("Could not start: {e}"));
                let name = p.name().to_string();
                self.problems.push(Problem {
                    id: p.id.clone(),
                    text: format!("Plugin {name} could not start: {e}"),
                    details: format!(
                        "Plugin: {name}\nFolder: {}\nrun: {}\n\n{e}",
                        p.folder.display(),
                        manifest.run.join(" "),
                    ),
                });
                Err(e)
            }
        }
    }

    /// What a plugin finds in its environment, besides Tachyon's own.
    fn environment(&self, i: usize) -> Vec<(String, String)> {
        let p = &self.plugins[i];
        let mut env = vec![
            ("TACHYON_PLUGIN_ID".to_string(), p.id.clone()),
            ("TACHYON_PLUGIN_PROTOCOL".to_string(), PROTOCOL.to_string()),
            (
                "TACHYON_VERSION".to_string(),
                crate::update::VERSION.to_string(),
            ),
        ];
        if let (Some(key), false) = (self.mcp.key, self.mcp.url.is_empty()) {
            env.push(("TACHYON_MCP_URL".into(), self.mcp.url.clone()));
            env.push((
                "TACHYON_MCP_META".into(),
                mcp_meta(&key, &p.session(), p.name()).to_string(),
            ));
        }
        env
    }

    /// Plugin `id`'s process `generation` ended.
    pub fn exited(&mut self, id: &str, generation: u64, exit: Exit) {
        let Some(p) = self
            .plugins
            .iter_mut()
            .find(|p| p.id == id && p.generation == generation)
        else {
            return;
        };
        p.process = None;
        if exit.success {
            return;
        }
        p.failed = true;
        p.error = Some(format!("Stopped with {}", exit.status));
        let name = p.name().to_string();
        let log = p.folder.join(LOG);
        self.problems.push(Problem {
            id: p.id.clone(),
            text: format!(
                "Plugin {name} stopped with {}. Its commands and a reload start it again.",
                exit.status
            ),
            details: format!(
                "Plugin: {name}\nFolder: {}\nStopped with {}\n\nLast lines of {}:\n{}",
                p.folder.display(),
                exit.status,
                log.display(),
                log_tail(&log)
            ),
        });
    }

    fn stop(&mut self, i: usize) {
        let p = &mut self.plugins[i];
        if p.process.take().is_some() {
            // Its exit report comes too late to count.
            p.generation += 1;
        }
    }

    /// Ends every plugin process, as Tachyon closes.
    pub fn stop_all(&mut self) {
        for i in 0..self.plugins.len() {
            self.stop(i);
        }
    }

    /// Takes the shortcuts of the plugins that are on: Tachyon's own keys and a key an earlier
    /// plugin holds are refused, each with a notice.
    fn update_keys(&mut self) {
        let mut keys: Vec<(Chord, String, String)> = Vec::new();
        let mut problems = Vec::new();
        for p in self.plugins.iter_mut().filter(|p| p.enabled) {
            let Ok(manifest) = &p.manifest else { continue };
            for command in &manifest.commands {
                let Some(chord) = command.shortcut else {
                    continue;
                };
                let holder = if chord.taken().is_some() {
                    Some("Tachyon".to_string())
                } else {
                    keys.iter()
                        .find(|(c, ..)| *c == chord)
                        .map(|(_, id, _)| format!("plugin {id}"))
                };
                match holder {
                    Some(holder) => {
                        let text = format!("{chord} already belongs to {holder}");
                        p.error = Some(text.clone());
                        problems.push(Problem {
                            id: p.id.clone(),
                            text: format!(
                                "Plugin {}: {text}, so \"{}\" has no shortcut.",
                                manifest.name, command.title
                            ),
                            details: format!("{}\n\n{text}", p.folder.join(MANIFEST).display()),
                        });
                    }
                    None => keys.push((chord, p.id.clone(), command.id.clone())),
                }
            }
        }
        self.problems.extend(problems);
        crate::shortcuts::set_plugin_keys(keys.iter().map(|(c, ..)| *c).collect());
        self.keys = keys;
    }

    /// What `plugins` tells an agent.
    pub fn status(&self) -> Value {
        let plugins: Vec<Value> = self
            .plugins
            .iter()
            .map(|p| {
                let mut row = json!({
                    "id": p.id,
                    "name": p.name(),
                    "enabled": p.enabled,
                    "running": p.running(),
                    "folder": p.folder,
                    "log": p.folder.join(LOG),
                    "old_log": p.folder.join(OLD_LOG),
                    "error": p.error,
                    "agent_name": format!("plugin {}", p.name()),
                });
                if let Ok(m) = &p.manifest {
                    row["description"] = json!(m.description);
                    row["start"] = json!(m.start.name());
                    row["run"] = json!(m.run.join(" "));
                    row["events"] = json!(m.events.iter().map(|e| e.name()).collect::<Vec<_>>());
                    row["commands"] = m
                        .commands
                        .iter()
                        .map(|c| {
                            let keys = self.key_of(&p.id, &c.id).map(|k| k.to_string());
                            json!({"id": c.id, "title": c.title, "shortcut": keys})
                        })
                        .collect();
                }
                if p.failed {
                    row["starts_on_events"] = json!(false);
                }
                row
            })
            .collect();
        json!({
            "folder": self.dir,
            "plugins": plugins,
            "mcp": !self.mcp.url.is_empty(),
            "protocol": PROTOCOL,
            "events": EventKind::ALL.iter().map(|e| e.name()).collect::<Vec<_>>(),
        })
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id.len() <= 128
        && !id.contains(['/', '\\', ':'])
        && id != ".."
}

/// What a plugin puts in `params._meta` of its MCP requests: its session, signed with this run's
/// key, and the name agents and the user see.
pub fn mcp_meta(key: &[u8; 32], session: &str, name: &str) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).expect("any key length");
    mac.update(session.as_bytes());
    json!({
        "tachyon/session": session,
        "tachyon/sessionProof": STANDARD.encode(mac.finalize().into_bytes()),
        "tachyon/agent": format!("plugin {name}"),
    })
}

/// The last lines of a plugin's log, read from its end.
pub fn log_tail(path: &Path) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return "(no log)".into();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(8 * 1024)));
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n");
    if tail.trim().is_empty() {
        "(empty)".into()
    } else {
        tail
    }
}

/// Where a plugin's output goes: `plugin.log`, which moves to `plugin.old.log` when it holds
/// `MAX_LOG_BYTES` and as the plugin starts again, as `tachyon.log` does.
struct Output {
    path: PathBuf,
    file: std::fs::File,
    len: u64,
    /// The size at which it moves aside next.
    limit: u64,
}

impl Output {
    fn start(folder: &Path) -> std::io::Result<Output> {
        let path = folder.join(LOG);
        let (file, len, limit) = Output::fresh(&path)?;
        Ok(Output {
            path,
            file,
            len,
            limit,
        })
    }

    /// `path` after moving what it holds to `plugin.old.log`, with its size and the size at which
    /// it moves aside next. Should the old copy be locked (open in an editor), `path` is kept and
    /// grows instead, rather than lose what it holds, and tries again after `RETRY_BYTES` more.
    fn fresh(path: &Path) -> std::io::Result<(std::fs::File, u64, u64)> {
        let append = || {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        };
        match std::fs::rename(path, path.with_file_name(OLD_LOG)) {
            Ok(()) => Ok((append()?, 0, MAX_LOG_BYTES)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((append()?, 0, MAX_LOG_BYTES)),
            Err(e) => {
                let mut file = append()?;
                let mut len = file.metadata().map(|m| m.len()).unwrap_or(0);
                let note = format!(
                    "\n[Tachyon could not move this log to {OLD_LOG} ({e}), so it keeps growing and \
                     tries again after {} MB more]\n",
                    RETRY_BYTES >> 20
                );
                if file.write_all(note.as_bytes()).is_ok() {
                    len += note.len() as u64;
                }
                Ok((file, len, len + RETRY_BYTES))
            }
        }
    }

    /// Copies `from` until the plugin and everything it started have closed it.
    fn copy(mut self, mut from: impl Read) {
        let mut chunk = [0u8; 8 * 1024];
        loop {
            match from.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => self.write(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        if self.len + bytes.len() as u64 > self.limit {
            match Output::fresh(&self.path) {
                Ok((file, len, limit)) => (self.file, self.len, self.limit) = (file, len, limit),
                // Moved but no new file: keep the handle, which now writes the old copy.
                Err(_) => self.limit = self.len + RETRY_BYTES,
            }
        }
        if self.file.write_all(bytes).is_ok() {
            self.len += bytes.len() as u64;
        }
    }
}

/// A running plugin program.
struct Process {
    input: Option<mpsc::Sender<String>>,
    /// The process and everything it starts; closing it ends them all.
    #[cfg(windows)]
    _job: Job,
    #[cfg(unix)]
    pid: u32,
    #[cfg(unix)]
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Process {
    fn spawn(
        folder: &Path,
        run: &[String],
        env: Vec<(String, String)>,
        on_exit: Box<dyn FnOnce(Exit) + Send>,
    ) -> Result<Process, String> {
        let log = Output::start(folder).map_err(|e| format!("Could not write {LOG}: {e}"))?;
        let (output, printed) =
            std::io::pipe().map_err(|e| format!("Could not read its output: {e}"))?;
        let errors = printed.try_clone().map_err(|e| e.to_string())?;
        // A program named by a path runs from the plugin's folder; a bare name from PATH.
        let program = Path::new(&run[0]);
        let program = if program.components().count() > 1 || folder.join(program).is_file() {
            folder.join(program)
        } else {
            program.to_path_buf()
        };
        let mut command = std::process::Command::new(&program);
        command
            .args(&run[1..])
            .current_dir(folder)
            .envs(env)
            .stdin(std::process::Stdio::piped())
            .stdout(printed)
            .stderr(errors);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
            // Suspended until it is in its job, so nothing it starts can escape it.
            command.creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            #[cfg(target_os = "linux")]
            // SAFETY: prctl is async-signal-safe and touches no memory of the parent.
            unsafe {
                command.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    Ok(())
                });
            }
        }
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{} was not found", run[0]),
            _ => format!("{}: {e}", run[0]),
        })?;
        // Its copies of the output pipe close here, so the output ends when the plugin's do.
        drop(command);
        #[cfg(windows)]
        let job = match Job::hold(&child) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let mut stdin = child.stdin.take().ok_or("No input pipe")?;
        let (input, lines) = mpsc::channel::<String>();
        #[cfg(unix)]
        let (pid, done) = (
            child.id(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        #[cfg(unix)]
        let ended = done.clone();
        let process = Process {
            input: Some(input),
            #[cfg(windows)]
            _job: job,
            #[cfg(unix)]
            pid,
            #[cfg(unix)]
            done,
        };
        // Small stacks: two only copy, the third only waits. If one cannot start, dropping
        // `process` ends the plugin.
        let (copied, written) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("plugin output".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                log.copy(output);
                drop(copied);
            })
            .map_err(|e| format!("Could not read its output: {e}"))?;
        std::thread::Builder::new()
            .name("plugin input".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                for mut line in lines {
                    line.push('\n');
                    if stdin
                        .write_all(line.as_bytes())
                        .and_then(|_| stdin.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|e| format!("Could not feed the plugin: {e}"))?;
        std::thread::Builder::new()
            .name("plugin exit".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let status = child.wait();
                #[cfg(unix)]
                ended.store(true, std::sync::atomic::Ordering::SeqCst);
                // Its last lines reach plugin.log before the exit is reported with them. A
                // program it started may hold the output open, so this waits only briefly.
                let _ = written.recv_timeout(std::time::Duration::from_millis(500));
                on_exit(Exit::of(status));
            })
            .map_err(|e| format!("Could not watch the plugin: {e}"))?;
        Ok(process)
    }

    fn send(&self, line: String) -> bool {
        self.input.as_ref().is_some_and(|i| i.send(line).is_ok())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Its input closes first, so a plugin that reads it sees the end.
        self.input.take();
        // On Windows the job ends the process tree as it drops.
        #[cfg(unix)]
        if !self.done.load(std::sync::atomic::Ordering::SeqCst) {
            // SAFETY: plain syscall. The group is the plugin's own (process_group(0)), and its
            // waiter has not reaped it yet, so the ID still names it.
            unsafe {
                libc::killpg(self.pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

/// A Windows job object that ends every process in it when it closes, also when Tachyon ends
/// without closing it.
#[cfg(windows)]
struct Job(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Job {
    /// Puts `child`, started suspended, in a new job and lets it run.
    fn hold(child: &std::process::Child) -> Result<Job, String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        // SAFETY: plain Win32 calls on a handle this function owns, and on the child's process
        // handle, which outlives the call.
        unsafe {
            let job = Job(CreateJobObjectW(None, windows::core::PCWSTR::null())
                .map_err(|e| format!("Could not create a job for it: {e}"))?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .map_err(|e| format!("Could not tie it to Tachyon: {e}"))?;
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))
                .map_err(|e| format!("Could not tie it to Tachyon: {e}"))?;
            resume(child.id())?;
            Ok(job)
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: the handle is this job's own and closed only here.
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Lets the suspended process `pid` run: resumes its threads.
#[cfg(windows)]
fn resume(pid: u32) -> Result<(), String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    // SAFETY: plain Win32 calls; every handle opened here is closed here.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
            .map_err(|e| format!("Could not start it: {e}"))?;
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = 0;
        let mut more = Thread32First(snapshot, &mut entry).is_ok();
        while more {
            if entry.th32OwnerProcessID == pid {
                if let Ok(thread) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) {
                    if ResumeThread(thread) != u32::MAX {
                        resumed += 1;
                    }
                    let _ = CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        if resumed == 0 {
            return Err("Could not start it: its first thread did not resume".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
