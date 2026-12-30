//! User settings stored in `config.toml`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevtoolsDock {
    Bottom,
    Left,
    Right,
}

/// How Settings shows a Chromium feature Tachyon turns off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    /// Off by default, with a switch in Settings and in config.toml's `[chromium]` table.
    Switch,
    /// Tachyon has no place to show it, so a switch would change nothing.
    NotInTachyon,
    /// It would send data to Google, so it stays off.
    Always,
}

/// A Chromium feature Tachyon turns off: what people notice, why, and what turns it off.
#[derive(Debug)]
pub struct Feature {
    /// Its name in config.toml's `[chromium]` table; empty without a switch.
    pub key: &'static str,
    pub name: &'static str,
    /// Why it is off, when its group's sentence in Settings does not say: empty otherwise.
    pub why: &'static str,
    pub off: Off,
    /// Turning it on breaks Tachyon, so its line is a warning.
    pub warning: bool,
    /// Its names in `--disable-features`.
    pub disables: &'static [&'static str],
    /// Its own command-line switches.
    pub switches: &'static [&'static str],
    /// What Tachyon adds to `--enable-features` for it.
    pub enables: &'static [&'static str],
}

const fn switch(
    key: &'static str,
    name: &'static str,
    why: &'static str,
    disables: &'static [&'static str],
    switches: &'static [&'static str],
) -> Feature {
    Feature {
        key,
        name,
        why,
        off: Off::Switch,
        warning: false,
        disables,
        switches,
        enables: &[],
    }
}

const fn listed(
    off: Off,
    name: &'static str,
    why: &'static str,
    disables: &'static [&'static str],
    switches: &'static [&'static str],
) -> Feature {
    Feature {
        key: "",
        name,
        why,
        off,
        warning: false,
        disables,
        switches,
        enables: &[],
    }
}

/// Every Chromium feature Tachyon turns off, in the order Settings lists them. Each one's
/// switches and feature names come from here, so none is off without a line in Settings.
pub const FEATURES: &[Feature] = &[
    // Alloy tabs have no Chrome browser window, so CEF 158 dereferences null in
    // IdentityDialogController::TrySetAccountView and takes down the browser process once a
    // page's Google One Tap prompt has fetched accounts. Without it, Google's sign-in script
    // falls back to its iframe prompt.
    Feature {
        warning: true,
        ..switch(
            "sign_in_prompt",
            "Sign in with Google prompt",
            "Turning it on crashes Tachyon when a site shows the prompt, in this Chromium version. Sites show their own sign-in box instead.",
            &["FedCm"],
            &[],
        )
    },
    switch(
        "widevine",
        "Widevine for protected media",
        "After restart, Chromium contacts Google to download Widevine and update other components.",
        &[],
        &["--disable-component-update"],
    ),
    switch(
        "print_preview",
        "Print preview",
        "",
        &[],
        &["--disable-print-preview"],
    ),
    switch(
        "back_forward_cache",
        "Instant Back and Forward",
        "",
        &["BackForwardCache"],
        &[],
    ),
    switch(
        "prerender",
        "Load pages before you open them",
        "Off to save memory and data.",
        &["Prerender2"],
        &[],
    ),
    switch(
        "paint_holding",
        "Keep a page on screen until the next one shows",
        "",
        &["PaintHolding"],
        &[],
    ),
    switch(
        "spare_page_process",
        "Keep a page process ready",
        "",
        &["SpareRendererForSitePerProcess"],
        &[],
    ),
    switch(
        "media_keys",
        "Media keys control websites",
        "Off so these keys stay with your other apps.",
        &["HardwareMediaKeyHandling"],
        &[],
    ),
    switch(
        "frequent_site_autoplay",
        "Sound autoplay on sites you watch often",
        "Off so no site starts playing sound by itself.",
        &["MediaEngagementBypassAutoplayPolicies"],
        &[],
    ),
    Feature {
        enables: &[
            "IntensiveWakeUpThrottling:grace_period_seconds/10",
            "QuickIntensiveTimerThrottlingAfterLoading",
        ],
        ..switch(
            "background_tab_timers",
            "Full speed for background tabs during their first 5 minutes",
            "Off to save power: Tachyon slows background tabs after 10 seconds, so chats there can update late.",
            &[],
            &[],
        )
    },
    listed(
        Off::NotInTachyon,
        "Translate",
        "",
        &["Translate"],
        &[],
    ),
    listed(
        Off::NotInTachyon,
        "Live Caption",
        "",
        &["LiveCaption"],
        &[],
    ),
    listed(
        Off::NotInTachyon,
        "Google Lens",
        "",
        &["LensOverlay"],
        &[],
    ),
    listed(
        Off::NotInTachyon,
        "Casting to TVs and the media controls popup",
        "",
        &[
            "MediaRouter",
            "DialMediaRouteProvider",
            "GlobalMediaControls",
        ],
        &[],
    ),
    listed(
        Off::Always,
        "Web Speech recognition",
        "",
        &[],
        &["--disable-speech-api"],
    ),
    listed(
        Off::Always,
        "Other Chromium background requests",
        "",
        &[],
        &["--disable-background-networking"],
    ),
    listed(
        Off::Always,
        "Network error reports",
        "",
        &[],
        &["--disable-domain-reliability"],
    ),
    listed(
        Off::Always,
        "Chrome sync",
        "",
        &[],
        &["--disable-sync"],
    ),
    listed(
        Off::Always,
        "Usage statistics",
        "",
        &[],
        &["--metrics-recording-only"],
    ),
    listed(
        Off::Always,
        "Chromium crash reports",
        "Tachyon keeps its own crash records on this PC.",
        &[],
        &["--disable-breakpad", "--disable-crash-reporter"],
    ),
    listed(
        Off::Always,
        "Form field lookups",
        "",
        &["AutofillServerCommunication"],
        &[],
    ),
    listed(
        Off::Always,
        "Page hints",
        "",
        &["OptimizationHints"],
        &[],
    ),
    listed(
        Off::Always,
        "Google's article suggestions",
        "",
        &["InterestFeedContentSuggestions"],
        &[],
    ),
    listed(
        Off::Always,
        "Chromium's profiler",
        "It samples Chromium's own code for reports Tachyon never sends.",
        &[],
        &["--disable-stack-profiler"],
    ),
    listed(
        Off::Always,
        "Background performance traces",
        "",
        &["BackgroundTracing"],
        &[],
    ),
    listed(
        Off::Always,
        "Chrome's built-in apps",
        "They would add Google's web apps.",
        &[],
        &["--disable-default-apps"],
    ),
    listed(
        Off::Always,
        "Chromium's notifications",
        "",
        &[],
        &["--disable-notifications"],
    ),
    listed(
        Off::Always,
        "Link tracking pings",
        "",
        &[],
        &["--disable-pings"],
    ),
];

/// What Tachyon adds to `--enable-features` whatever the switches say: background tabs use
/// Windows' efficiency mode, and their timers wake together.
const ENABLES: &[&str] = &[
    "UseEcoQoSForBackgroundProcess",
    "BatterySaverModeAlignWakeUps",
    "ThrottleUnimportantFrameTimers",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Search URL used when the address bar input is not a URL. `{}` is replaced by the query.
    pub search_url: String,
    /// Maximum number of tabs that keep a WebView (running or frozen), including the current tab.
    pub max_live_tabs: usize,
    /// A background tab is frozen after this many seconds.
    pub suspend_after_secs: u64,
    /// Unload (discard) background tabs that sit unused for `unload_after_mins`. They keep their
    /// place in the tab strip and reload when opened.
    pub unload_idle_tabs: bool,
    /// Minutes a background tab may sit unused before it is unloaded.
    pub unload_after_mins: u64,
    /// Tabs of sites allowed to show notifications keep running in the background, neither
    /// frozen nor unloaded, so their notifications arrive. Off, they freeze like other tabs and
    /// notify only while awake.
    pub notify_in_background: bool,
    /// When the whole browser uses more than this, the largest background tab is discarded.
    pub memory_budget_mb: u64,
    /// The tab limit and memory budget don't discard the two most recently used background tabs
    /// within this many minutes; they are only frozen.
    pub discard_grace_mins: u64,
    /// Block requests to known ad / tracker domains.
    pub adblock: bool,
    /// Use software rendering for the browser UI and pass `--disable-gpu` to CEF.
    /// Needs a restart.
    pub disable_gpu: bool,
    /// Most frames a second pages draw on a monitor much faster than that; 0 keeps the monitor's
    /// rate. Every frame costs CPU in the page, the GPU process and Tachyon. Windows only, and
    /// Chromium ignores it with `disable_gpu`. Needs a restart.
    pub frame_rate_limit: u32,
    /// While no button is down, handle the mouse twice a frame rather than on each of the 1,000
    /// or more reports a second it can send. Windows merges the reports between, so the newest
    /// position always counts. Windows only. Needs a restart.
    pub merge_mouse_moves: bool,
    /// Draw a page's stepped CSS animations only when a step is due, not on every screen refresh.
    /// They look the same and cost less CPU. Used by tabs opened afterwards.
    pub hold_stepped_animations: bool,
    /// Let a page's endless CSS animations rest while their element is scrolled out of view. Used
    /// by tabs opened afterwards.
    pub rest_unseen_animations: bool,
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
    /// Remote debugging (CDP) port for CEF (e.g. 9222, or 0 for automatic). Needs a restart.
    pub cdp_port: u16,
    /// Reopen the tabs from last time (as discarded tabs, so they cost no memory until opened).
    pub restore_session: bool,
    /// Show Save As before saving a user download.
    pub ask_where_to_save: bool,
    /// Show the bookmarks bar under the toolbar.
    pub show_bookmarks_bar: bool,
    /// Show the bottom status/RAM bar. Off by default for a clean minimal look.
    pub show_status_bar: bool,
    /// Hide the search box and tiles on new tabs.
    pub minimal_new_tab: bool,
    /// Turn the vortex while a new tab is visible.
    pub home_animation: bool,
    /// Dark browser UI, and pages that have a dark look are asked for it.
    pub dark_mode: bool,
    /// Sites, by origin, that are asked for less motion as if the system preferred it. Those with
    /// such a look drop decoration that never stops moving, which costs less CPU.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub reduced_motion_sites: BTreeSet<String>,
    /// Extra Chromium command-line switches for CEF. Needs a restart.
    pub extra_browser_args: String,
    /// Legacy lists consumed by sanitize. Only site_permissions is written after migration.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub microphone_origins: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_microphone_origins: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub site_permissions: crate::webview::permissions::Decisions,
    /// How much goes into tachyon.log: "info", "debug" or "trace".
    pub log_level: String,
    /// Address bar `!bang` shortcuts (e.g. `!yt rust` -> YouTube search). `{}` is replaced by query.
    pub bangs: BTreeMap<String, String>,
    /// Chromium features Tachyon turns off, by their names in [`FEATURES`]: true turns one back
    /// on. Needs a restart.
    pub chromium: BTreeMap<String, bool>,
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
            max_live_tabs: 3,
            suspend_after_secs: 5,
            unload_idle_tabs: true,
            unload_after_mins: 2,
            notify_in_background: true,
            memory_budget_mb: 600,
            discard_grace_mins: 1,
            adblock: true,
            disable_gpu: false,
            frame_rate_limit: 0,
            merge_mouse_moves: true,
            hold_stepped_animations: true,
            rest_unseen_animations: true,
            devtools_dock: DevtoolsDock::Bottom,
            auto_update: false,
            mcp_enabled: true,
            mcp_host: "127.0.0.1".into(),
            mcp_port: 9340,
            cdp_port: 9222,
            restore_session: true,
            ask_where_to_save: true,
            show_bookmarks_bar: false,
            show_status_bar: false,
            minimal_new_tab: true,
            home_animation: true,
            dark_mode: true,
            reduced_motion_sites: BTreeSet::new(),
            extra_browser_args: String::new(),
            microphone_origins: Vec::new(),
            blocked_microphone_origins: Vec::new(),
            site_permissions: BTreeMap::new(),
            log_level: "info".into(),
            bangs: default_bangs(),
            // Every switch, off, so config.toml shows what can be turned on.
            chromium: FEATURES
                .iter()
                .filter(|f| f.off == Off::Switch)
                .map(|f| (f.key.to_string(), false))
                .collect(),
        }
    }
}

impl Config {
    /// Loads the config, writing a default one when the file is missing.
    /// A broken or unreadable file falls back to defaults but is left untouched so the user can
    /// fix it. The messages say what was wrong and which values Tachyon could not use as written.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(mut cfg) => {
                    let changed = cfg.sanitize();
                    (cfg, changed)
                }
                Err(e) => (
                    Config::default(),
                    vec![format!("config.toml parse error, using defaults: {e}")],
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cfg = Config::default();
                let problems = match cfg.save(path) {
                    Ok(()) => Vec::new(),
                    Err(e) => vec![format!(
                        "Could not create config.toml, so changed settings may not be kept: {e}"
                    )],
                };
                (cfg, problems)
            }
            Err(e) => (
                Config::default(),
                vec![format!(
                    "config.toml could not be read, using defaults: {e}"
                )],
            ),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::paths::write_atomic(path, text.as_bytes())
    }

    /// Replaces values Tachyon cannot use and says what it changed, one message per value.
    /// Nothing has an upper limit: a larger number only waits, keeps or allows more.
    pub fn sanitize(&mut self) -> Vec<String> {
        use crate::notifications::{origin_of, Decision};
        use crate::webview::permissions::Permission;

        fn valid(site: &str, name: &str, changed: &mut Vec<String>) -> bool {
            let exact = origin_of(site).as_deref() == Some(site);
            if !exact {
                changed.push(format!(
                    "Ignored {site:?} in {name}. Use an exact origin without a path."
                ));
            }
            exact
        }

        let mut changed = Vec::new();
        self.site_permissions
            .retain(|site, _| valid(site, "site_permissions", &mut changed));
        self.reduced_motion_sites
            .retain(|site| valid(site, "reduced_motion_sites", &mut changed));
        for (name, sites, answer) in [
            (
                "microphone_origins",
                &mut self.microphone_origins,
                Decision::Allow,
            ),
            (
                "blocked_microphone_origins",
                &mut self.blocked_microphone_origins,
                Decision::Block,
            ),
        ] {
            for origin in std::mem::take(sites) {
                if !valid(&origin, name, &mut changed) {
                    continue;
                }
                let permissions = self.site_permissions.entry(origin.clone()).or_default();
                let saved = permissions.entry(Permission::Microphone).or_insert(answer);
                if *saved != answer {
                    *saved = Decision::Block;
                    changed.push(format!(
                        "Microphone access for {origin} was both allowed and blocked. Kept Block."
                    ));
                }
            }
        }
        at_least(&mut changed, "max_live_tabs", &mut self.max_live_tabs, 1);
        at_least(
            &mut changed,
            "suspend_after_secs",
            &mut self.suspend_after_secs,
            5,
        );
        at_least(
            &mut changed,
            "unload_after_mins",
            &mut self.unload_after_mins,
            1,
        );
        at_least(
            &mut changed,
            "memory_budget_mb",
            &mut self.memory_budget_mb,
            100,
        );
        let defaults = Config::default();
        if !self.search_url.contains("{}") {
            changed.push(format!(
                "In config.toml, search_url has no {{}} for the search words, so Tachyon uses {}.",
                defaults.search_url
            ));
            self.search_url = defaults.search_url;
        }
        match self.mcp_host.trim().parse::<std::net::IpAddr>() {
            Ok(ip) => self.mcp_host = ip.to_string(),
            Err(_) => {
                changed.push(format!(
                    "In config.toml, mcp_host = \"{}\" is not an IP address, so Tachyon uses {}.",
                    self.mcp_host, defaults.mcp_host
                ));
                self.mcp_host = defaults.mcp_host;
            }
        }
        let level = crate::logging::Level::from_name(self.log_level.trim()).name();
        if level != self.log_level.trim() {
            changed.push(format!(
                "In config.toml, log_level = \"{}\" is not info, debug or trace, so Tachyon uses {level}.",
                self.log_level
            ));
        }
        self.log_level = level.into();
        self.chromium.retain(|key, _| {
            let known = FEATURES.iter().any(|f| f.off == Off::Switch && f.key == key);
            if !known {
                changed.push(format!(
                    "In config.toml, [chromium] has no switch named {key}, so Tachyon leaves it out."
                ));
            }
            known
        });
        changed
    }

    /// Whether the feature with this `[chromium]` name is turned back on.
    pub fn feature_on(&self, key: &str) -> bool {
        self.chromium.get(key).copied().unwrap_or(false)
    }

    fn turned_on(&self, feature: &Feature) -> bool {
        feature.off == Off::Switch && self.feature_on(feature.key)
    }

    pub const RENDERER_PROCESS_LIMIT_RANGE: [usize; 2] = [2, 8];

    /// Effective `--renderer-process-limit` derived from `max_live_tabs` and whether clamping applied.
    pub fn renderer_process_limit(&self) -> (usize, bool) {
        let [min, max] = Self::RENDERER_PROCESS_LIMIT_RANGE;
        let cap = self.max_live_tabs.clamp(min, max);
        (cap, cap != self.max_live_tabs)
    }

    /// Stripped, low-CPU and low-RAM Chromium/CEF command-line switches.
    pub fn browser_args(&self) -> String {
        let (renderer_cap, _) = self.renderer_process_limit();
        // Avoid retaining whole prior pages or starting unused Chromium services; FEATURES says
        // why for each, and Settings lists them.
        let off: Vec<&Feature> = FEATURES.iter().filter(|f| !self.turned_on(f)).collect();
        let mut disabled: Vec<String> = off
            .iter()
            .flat_map(|f| f.disables)
            .map(|s| s.to_string())
            .collect();
        let mut enabled: Vec<String> = off
            .iter()
            .flat_map(|f| f.enables)
            .chain(ENABLES)
            .map(|s| s.to_string())
            .collect();
        let mut extras = Vec::new();
        for token in self.extra_browser_args.split_whitespace() {
            if let Some(list) = token
                .strip_prefix("--disable-features=")
                .or_else(|| token.strip_prefix("-disable-features="))
            {
                merge_features(&mut disabled, list);
            } else if let Some(list) = token
                .strip_prefix("--enable-features=")
                .or_else(|| token.strip_prefix("-enable-features="))
            {
                merge_features(&mut enabled, list);
            } else {
                extras.push(token);
            }
        }
        let mut args = vec![
            format!("--disable-features={}", disabled.join(",")),
            format!("--enable-features={}", enabled.join(",")),
        ];
        args.extend(off.iter().flat_map(|f| f.switches).map(|s| s.to_string()));
        args.extend([
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            // Share renderers per site and limit process count. V8's space for new objects may
            // grow to 8 MB: --optimize-for-size held it at 1 MB, and pages that make many objects
            // then used nearly twice the CPU for no less memory. Chromium sizes its disk caches by
            // free space: held at 100 MB, they lost compiled scripts within hours, and pages
            // fetched and compiled them again.
            "--process-per-site".into(),
            format!("--renderer-process-limit={renderer_cap}"),
            "--js-flags=--max-semi-space-size=8".into(),
        ]);
        if self.disable_gpu {
            args.push("--disable-gpu".into());
        } else {
            args.push("--enable-gpu-rasterization".into());
            args.push("--enable-zero-copy".into());
            args.push("--enable-accelerated-video-decode".into());
            args.push("--num-raster-threads=1".into());
        }
        if !extras.is_empty() {
            args.extend(extras.into_iter().map(str::to_string));
        }
        args.join(" ")
    }
}

fn merge_features(target: &mut Vec<String>, csv: &str) {
    for raw in csv.split(',') {
        let name = raw.trim();
        if !name.is_empty() && !target.iter().any(|existing| existing == name) {
            target.push(name.to_string());
        }
    }
}

/// The switch that slows Chromium's frame clock to about `limit` frames a second, or `None` when
/// the fastest monitor runs under 1.5 times that: the clock is a timer, not the monitor's own
/// refresh, so there it would save little and make motion uneven.
pub fn frame_rate_switch(limit: u32, monitor_hz: u32) -> Option<String> {
    if limit == 0 || u64::from(monitor_hz) * 2 < u64::from(limit) * 3 {
        return None;
    }
    // Chromium waits whole milliseconds, rounded up. Asked for 60 it waits 17 ms and drops frames
    // of 60 fps video, so ask for the 16 ms rate.
    let ms = (1000 / limit).max(1);
    Some(format!("--fake-vsync-rate={}", 1000.0 / f64::from(ms)))
}

/// Raises `value` to `min`, the lowest Tachyon can work with, and says so.
fn at_least<T: PartialOrd + Copy + std::fmt::Display>(
    changed: &mut Vec<String>,
    name: &str,
    value: &mut T,
    min: T,
) {
    if *value < min {
        changed.push(format!(
            "In config.toml, {name} = {value} is below {min}, the lowest Tachyon can use, so it uses {min}."
        ));
        *value = min;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_microphone_lists_migrate_and_round_trip_as_site_permissions() {
        use crate::notifications::Decision::{Allow, Block};
        use crate::webview::permissions::Permission::Microphone;
        let mut cfg: Config = toml::from_str(
            r#"
            microphone_origins = ["http://127.0.0.1:8000", "https://both.test"]
            blocked_microphone_origins = ["https://deny.test", "https://both.test"]
        "#,
        )
        .unwrap();
        assert_eq!(cfg.sanitize().len(), 1);
        assert_eq!(cfg.site_permissions.len(), 3);
        assert_eq!(
            cfg.site_permissions["http://127.0.0.1:8000"][&Microphone],
            Allow
        );
        assert_eq!(
            cfg.site_permissions["https://deny.test"][&Microphone],
            Block
        );
        assert_eq!(
            cfg.site_permissions["https://both.test"][&Microphone],
            Block
        );
        assert!(cfg.microphone_origins.is_empty() && cfg.blocked_microphone_origins.is_empty());
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert_eq!(toml::from_str::<Config>(&saved).unwrap(), cfg);
    }

    #[test]
    fn permission_migration_never_expands_a_path_or_wildcard_to_a_site() {
        let mut cfg: Config = toml::from_str(
            r#"
            microphone_origins = ["https://example.com/chat", "*"]
            blocked_microphone_origins = ["https://example.com/", "file:///path"]
            [site_permissions."https://example.com/chat"]
            camera = "allow"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.sanitize().len(), 5);
        assert!(cfg.site_permissions.is_empty());
    }

    #[test]
    fn sites_with_reduced_motion_are_kept_by_exact_origin() {
        let mut cfg: Config = toml::from_str(
            r#"reduced_motion_sites = ["http://127.0.0.1:3773", "https://example.com/chat"]"#,
        )
        .unwrap();
        assert_eq!(cfg.sanitize().len(), 1, "the path is reported");
        let saved = toml::to_string_pretty(&cfg).unwrap();
        let read: Config = toml::from_str(&saved).unwrap();
        assert_eq!(read, cfg);
        assert!(read
            .reduced_motion_sites
            .iter()
            .eq(["http://127.0.0.1:3773"]));
    }

    #[test]
    fn an_unreadable_config_is_never_replaced_by_defaults() {
        let dir = crate::import::test_dir("config-unreadable");
        let path = dir.join("config.toml");
        // Not UTF-8, so it cannot be read as text.
        std::fs::write(&path, b"max_live_tabs = 3\n\xff\xfe").unwrap();
        let (cfg, problems) = Config::load(&path);
        assert_eq!(cfg, Config::default());
        assert!(problems[0].starts_with("config.toml could not be read"));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"max_live_tabs = 3\n\xff\xfe"
        );

        let missing = dir.join("new.toml");
        assert_eq!(Config::load(&missing).1, Vec::<String>::new());
        assert!(missing.is_file(), "a missing config is created");
    }

    #[test]
    fn only_widevine_opt_in_allows_component_updates() {
        let mut cfg = Config::default();
        assert!(cfg.browser_args().contains("--disable-component-update"));
        cfg.chromium.insert("widevine".into(), true);
        assert!(!cfg.browser_args().contains("--disable-component-update"));
        assert!(cfg
            .browser_args()
            .contains("--disable-background-networking"));
    }

    #[test]
    fn browser_args_keep_security_privacy_and_crash_guards() {
        let args = Config::default().browser_args();
        assert!(!args.contains("--no-sandbox"));
        assert!(!args.contains("remote-allow-origins=*"));
        assert!(!args.contains("disable-client-side-phishing-detection"));
        assert!(args.contains("--disable-background-networking"));
        assert!(args.contains("--metrics-recording-only"));
        let disabled = args
            .split_whitespace()
            .find_map(|a| a.strip_prefix("--disable-features="))
            .unwrap();
        assert!(disabled.split(',').any(|f| f == "FedCm"));
        assert!(args.contains("--js-flags=--max-semi-space-size=8"));
    }

    #[test]
    fn extra_browser_args_merge_feature_switches_without_replacing_defaults() {
        let cfg = Config {
            extra_browser_args: "--enable-features=CustomOne,UseEcoQoSForBackgroundProcess \
                --disable-features=CustomOff,FedCm --lang=en-US --enable-features=CustomTwo"
                .into(),
            ..Config::default()
        };
        let args = cfg.browser_args();
        let tokens: Vec<&str> = args.split_whitespace().collect();
        let enable_flags: Vec<&str> = tokens
            .iter()
            .filter_map(|t| t.strip_prefix("--enable-features="))
            .collect();
        let disable_flags: Vec<&str> = tokens
            .iter()
            .filter_map(|t| t.strip_prefix("--disable-features="))
            .collect();
        assert_eq!(enable_flags.len(), 1);
        assert_eq!(disable_flags.len(), 1);
        let enabled: Vec<&str> = enable_flags[0].split(',').collect();
        let disabled: Vec<&str> = disable_flags[0].split(',').collect();
        assert!(enabled.contains(&"UseEcoQoSForBackgroundProcess"));
        assert!(enabled.contains(&"CustomOne"));
        assert!(enabled.contains(&"CustomTwo"));
        assert_eq!(
            enabled
                .iter()
                .filter(|&&f| f == "UseEcoQoSForBackgroundProcess")
                .count(),
            1
        );
        assert!(disabled.contains(&"FedCm"));
        assert!(disabled.contains(&"CustomOff"));
        assert_eq!(disabled.iter().filter(|&&f| f == "FedCm").count(), 1);
        assert!(tokens.contains(&"--lang=en-US"));
    }

    #[test]
    fn the_frame_rate_limit_only_slows_faster_monitors() {
        let switch = |limit, hz| frame_rate_switch(limit, hz);
        assert_eq!(switch(60, 240).as_deref(), Some("--fake-vsync-rate=62.5"));
        assert_eq!(switch(60, 144), switch(60, 240));
        assert_eq!(switch(60, 60), None);
        assert_eq!(switch(60, 75), None);
        assert_eq!(switch(0, 240), None);
        // Chromium turns the rate into microseconds and rounds up to milliseconds: each must
        // come back as the wait it was made from.
        for limit in 1..=1000 {
            let switch = switch(limit, u32::MAX).unwrap();
            let rate: f64 = switch.rsplit('=').next().unwrap().parse().unwrap();
            let micros = (1_000_000.0 / rate) as u32;
            assert_eq!(micros.div_ceil(1000), 1000 / limit, "{limit}");
        }
        assert_eq!(switch(5000, u32::MAX), switch(1000, u32::MAX));
        assert_eq!(switch(u32::MAX, u32::MAX), None);
        // Nobody gets fewer frames than their monitor shows without choosing it.
        assert_eq!(Config::default().frame_rate_limit, 0);
    }

    #[test]
    fn large_values_stay_and_replaced_ones_are_reported() {
        let mut config: Config = toml::from_str(
            "max_live_tabs = 500\nsuspend_after_secs = 18446744073709551615\n\
             unload_after_mins = 100000\nmemory_budget_mb = 50\nlog_level = \"loud\"\n",
        )
        .unwrap();
        let changed = config.sanitize();
        assert_eq!(config.max_live_tabs, 500);
        assert_eq!(config.suspend_after_secs, u64::MAX);
        assert_eq!(config.unload_after_mins, 100_000);
        assert_eq!(config.memory_budget_mb, 100);
        assert_eq!(config.log_level, "info");
        assert_eq!(changed.len(), 2);
        assert!(changed.iter().any(|m| m.contains("memory_budget_mb")));
        assert!(changed.iter().any(|m| m.contains("log_level")));
        let policy = crate::tabs::Policy::from_config(&config);
        assert_eq!(policy.suspend_after_ms, u64::MAX);
        assert!(Config::default().sanitize().is_empty());
    }

    #[test]
    fn every_feature_tachyon_turns_off_has_a_line_and_its_switch_turns_it_back_on() {
        let flags = |args: &str, prefix: &str| -> Vec<String> {
            let mut list: Vec<String> = args
                .split_whitespace()
                .find_map(|a| a.strip_prefix(prefix))
                .unwrap_or_default()
                .split(',')
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect();
            list.sort();
            list
        };
        let default = Config::default().browser_args();
        let mut expected_disabled: Vec<String> = FEATURES
            .iter()
            .flat_map(|f| f.disables)
            .copied()
            .map(str::to_owned)
            .collect();
        expected_disabled.sort();
        assert_eq!(flags(&default, "--disable-features="), expected_disabled);
        let mut expected_enabled: Vec<String> = FEATURES
            .iter()
            .flat_map(|f| f.enables)
            .chain(ENABLES)
            .copied()
            .map(str::to_owned)
            .collect();
        expected_enabled.sort();
        assert_eq!(flags(&default, "--enable-features="), expected_enabled);
        for feature in FEATURES {
            // A line says why where the section's own sentence does not.
            assert!(!feature.name.is_empty() && (!feature.warning || !feature.why.is_empty()));
            assert_eq!(feature.off == Off::Switch, !feature.key.is_empty());
            assert!(
                !(feature.disables.is_empty()
                    && feature.switches.is_empty()
                    && feature.enables.is_empty()),
                "{} turns nothing off",
                feature.name
            );
            for switch in feature.switches {
                assert!(default.split_whitespace().any(|a| a == *switch), "{switch}");
            }
        }

        // Every switch on: only what has no switch stays off.
        let mut all = Config::default();
        for value in all.chromium.values_mut() {
            *value = true;
        }
        let args = all.browser_args();
        let mut always_disabled: Vec<String> = FEATURES
            .iter()
            .filter(|f| f.off != Off::Switch)
            .flat_map(|f| f.disables)
            .copied()
            .map(str::to_owned)
            .collect();
        always_disabled.sort();
        assert_eq!(flags(&args, "--disable-features="), always_disabled);
        let mut always_enabled: Vec<String> = FEATURES
            .iter()
            .filter(|f| f.off != Off::Switch)
            .flat_map(|f| f.enables)
            .chain(ENABLES)
            .copied()
            .map(str::to_owned)
            .collect();
        always_enabled.sort();
        assert_eq!(flags(&args, "--enable-features="), always_enabled);
        for feature in FEATURES {
            for switch in feature.switches {
                let present = args.split_whitespace().any(|a| a == *switch);
                assert_eq!(present, feature.off != Off::Switch, "{switch}");
            }
        }
    }

    #[test]
    fn chromium_switches_are_in_config_toml_and_unknown_ones_are_reported() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(text.contains("[chromium]"));
        assert!(text.contains("print_preview = false"));
        assert!(!text.contains("Translate") && !text.contains("voice_input"));
        let mut config: Config = toml::from_str(
            "[chromium]\nprint_preview = true\ntranslate = true\nprint_previw = true\n",
        )
        .unwrap();
        let changed = config.sanitize();
        assert!(config.feature_on("print_preview"));
        assert!(!config.feature_on("prerender"));
        assert_eq!(changed.len(), 2);
        assert!(changed.iter().any(|m| m.contains("print_previw")));
        assert!(changed.iter().any(|m| m.contains("translate")));
        assert!(config.browser_args().contains("Translate"));
        assert!(!config.browser_args().contains("--disable-print-preview"));
    }

    #[test]
    fn keeps_existing_limits_and_gpu_preference() {
        let config: Config =
            toml::from_str("max_live_tabs = 6\nmemory_budget_mb = 900\ndisable_gpu = true\n")
                .unwrap();
        assert_eq!(config.memory_budget_mb, 900);
        assert!(config.browser_args().contains("--renderer-process-limit=6"));
        assert!(config.browser_args().contains("--disable-gpu"));
        assert!(!config.browser_args().contains("--enable-gpu-rasterization"));
        assert!(!config.browser_args().contains("--num-raster-threads=1"));
        assert_eq!(config.renderer_process_limit(), (6, false));
        let high = Config {
            max_live_tabs: 20,
            ..Config::default()
        };
        assert_eq!(high.renderer_process_limit(), (8, true));
        let low = Config {
            max_live_tabs: 1,
            ..Config::default()
        };
        assert_eq!(low.renderer_process_limit(), (2, true));
    }
}
