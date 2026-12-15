//! User settings stored in `config.toml`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevtoolsDock {
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Search URL used when the address bar input is not a URL. `{}` is replaced by the query.
    pub search_url: String,
    /// Maximum number of tabs that keep a WebView (running or frozen), including the current tab.
    pub max_live_tabs: usize,
    /// A background tab is frozen (TrySuspend) after this many seconds.
    pub suspend_after_secs: u64,
    /// Unload (discard) background tabs that sit unused for `unload_after_mins`. They keep their
    /// place in the tab strip and reload when opened.
    pub unload_idle_tabs: bool,
    /// Minutes a background tab may sit unused before it is unloaded. Replaces the old
    /// `discard_after_mins` (20 by default), so existing configs move to the new 5 minutes.
    pub unload_after_mins: u64,
    /// When the whole browser uses more than this, the largest background tab is discarded.
    pub memory_budget_mb: u64,
    /// The tab limit and memory budget don't discard the two most recently used background tabs
    /// within this many minutes; they are only frozen.
    pub discard_grace_mins: u64,
    /// When the machine has less free memory than this, background tabs are discarded right away.
    pub low_memory_free_mb: u64,
    /// Block requests to known ad / tracker domains.
    pub adblock: bool,
    /// Pass `--disable-gpu` to WebView2. Saves a process, but some sites' bot checks need WebGL,
    /// so this is off by default. Needs a restart.
    pub disable_gpu: bool,
    /// Which side of the page DevTools dock on.
    pub devtools_dock: DevtoolsDock,
    /// Check GitHub for a newer release at startup (off by default for custom builds).
    pub auto_update: bool,
    /// Serve an MCP endpoint so an LLM can drive the browser. Needs a restart.
    pub mcp_enabled: bool,
    /// IP address the MCP endpoint listens on: 127.0.0.1 = this machine only.
    pub mcp_host: String,
    /// Port for the MCP endpoint; 0 picks a free one.
    pub mcp_port: u16,
    /// Remote debugging (CDP) port for WebView2 (e.g. 9222, or 0 for automatic). Needs a restart.
    pub cdp_port: u16,
    /// Reopen the tabs from last time (as discarded tabs, so they cost no memory until opened).
    pub restore_session: bool,
    /// Show the bookmarks bar under the toolbar.
    pub show_bookmarks_bar: bool,
    /// Show the bottom status/RAM bar. Off by default for a clean minimal look.
    pub show_status_bar: bool,
    /// Hide the search box and tiles on new tabs.
    pub minimal_new_tab: bool,
    /// Show the one-shot Horizon opening on new tabs.
    pub home_animation: bool,
    /// Dark browser UI, and pages that have a dark look are asked for it.
    pub dark_mode: bool,
    /// Extra Chromium command-line switches for WebView2. Needs a restart.
    pub extra_browser_args: String,
    /// How much goes into tachyon.log: "info", "debug" or "trace".
    pub log_level: String,
    /// Address bar `!bang` shortcuts (e.g. `!yt rust` -> YouTube search). `{}` is replaced by query.
    pub bangs: BTreeMap<String, String>,
}

pub fn default_bangs() -> BTreeMap<String, String> {
    [
        ("g", "https://www.google.com/search?q={}"),
        ("ddg", "https://duckduckgo.com/?q={}"),
        ("yt", "https://www.youtube.com/results?search_query={}"),
        ("gh", "https://github.com/search?q={}"),
        ("r", "https://www.reddit.com/search/?q={}"),
        ("w", "https://en.wikipedia.org/w/index.php?search={}"),
        ("mdn", "https://developer.mozilla.org/en-US/search?q={}"),
        ("crate", "https://crates.io/search?q={}"),
        ("docs", "https://docs.rs/releases/search?query={}"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            search_url: "https://www.google.com/search?q={}".into(),
            max_live_tabs: 8,
            suspend_after_secs: 60,
            unload_idle_tabs: true,
            unload_after_mins: 5,
            memory_budget_mb: 1200,
            discard_grace_mins: 5,
            low_memory_free_mb: 250,
            adblock: true,
            disable_gpu: false,
            devtools_dock: DevtoolsDock::Bottom,
            auto_update: false,
            mcp_enabled: true,
            mcp_host: "127.0.0.1".into(),
            mcp_port: 9340,
            cdp_port: 9222,
            restore_session: true,
            show_bookmarks_bar: false,
            show_status_bar: false,
            minimal_new_tab: true,
            home_animation: true,
            dark_mode: true,
            extra_browser_args: String::new(),
            log_level: "info".into(),
            bangs: default_bangs(),
        }
    }
}

impl Config {
    /// Loads the config, writing a default one when the file is missing.
    /// A broken file falls back to defaults but is left untouched so the user can fix it.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str::<Config>(&text)
                .map(Config::sanitized)
                .map_err(|e| format!("config.toml parse error, using defaults: {e}")),
            Err(_) => {
                let cfg = Config::default();
                let _ = cfg.save(path);
                Ok(cfg)
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::paths::write_atomic(path, text.as_bytes())
    }

    pub fn sanitized(mut self) -> Self {
        self.max_live_tabs = self.max_live_tabs.clamp(1, 32);
        self.suspend_after_secs = self.suspend_after_secs.clamp(5, 24 * 3600);
        self.unload_after_mins = self.unload_after_mins.clamp(1, 24 * 60);
        self.memory_budget_mb = self.memory_budget_mb.clamp(100, 64 * 1024);
        self.discard_grace_mins = self.discard_grace_mins.min(24 * 60);
        self.low_memory_free_mb = self.low_memory_free_mb.clamp(50, 8 * 1024);
        if !self.search_url.contains("{}") {
            self.search_url = Config::default().search_url;
        }
        self.mcp_host = match self.mcp_host.trim().parse::<std::net::IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => Config::default().mcp_host,
        };
        self.log_level = crate::logging::Level::from_name(self.log_level.trim())
            .name()
            .into();
        self
    }

    /// Command line switches handed to the WebView2 browser process.
    pub fn browser_args(&self) -> String {
        // Strip Edge mini-menus, sidebar/shopping/collections bloat, and background telemetry/sync.
        let mut args = vec![
            "--disable-features=msWebOOUI,msPdfOOUI,msEdgeSidebarV2,msHubApps,msUndersideButton,msEdgeShoppingAssistant,msEdgeCollections,Translate".to_string(),
            "--disable-background-networking".into(),
            "--disable-component-update".into(),
            "--disable-domain-reliability".into(),
            "--disable-sync".into(),
            "--metrics-recording-only".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
        ];
        if self.disable_gpu {
            args.push("--disable-gpu --enable-unsafe-swiftshader".into());
        } else {
            args.push("--enable-gpu-rasterization".into());
            args.push("--enable-zero-copy".into());
        }
        let extra = self.extra_browser_args.trim();
        if !extra.is_empty() {
            args.push(extra.to_string());
        }
        args.join(" ")
    }
}
