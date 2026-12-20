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
        "Voice input for websites",
        "",
        &[],
        &["--disable-speech-api"],
    ),
    listed(
        Off::Always,
        "Chromium's own background requests",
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
    /// Minimum gap between agent page requests to the same host; 0 turns it off.
    pub agent_interval_ms: u64,
    /// The same gap for YouTube, TikTok and Google Search; 0 turns it off.
    pub agent_sensitive_interval_ms: u64,
    /// Longest an agent request waits for its turn before it is told the site is busy.
    pub agent_max_wait_ms: u64,
    /// How long every agent stays off a site after one of them hit a captcha or rate limit
    /// there. 0, the default, only refuses that page: other pages and agents carry on.
    pub agent_cooldown_secs: u64,
    /// Remote debugging (CDP) port for CEF (e.g. 9222, or 0 for automatic). Needs a restart.
    pub cdp_port: u16,
    /// Reopen the tabs from last time (as discarded tabs, so they cost no memory until opened).
    pub restore_session: bool,
    /// Show the bookmarks bar under the toolbar.
    pub show_bookmarks_bar: bool,
    /// Show the bottom status/RAM bar. Off by default for a clean minimal look.
    pub show_status_bar: bool,
    /// Hide the search box and tiles on new tabs.
    pub minimal_new_tab: bool,
    /// Animate Horizon while a new tab is visible.
    pub home_animation: bool,
    /// Dark browser UI, and pages that have a dark look are asked for it.
    pub dark_mode: bool,
    /// Extra Chromium command-line switches for CEF. Needs a restart.
    pub extra_browser_args: String,
    /// Exact origins with microphone access in top-level pages of the default profile.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub microphone_origins: Vec<String>,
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
            devtools_dock: DevtoolsDock::Bottom,
            auto_update: false,
            mcp_enabled: true,
            mcp_host: "127.0.0.1".into(),
            mcp_port: 9340,
            agent_interval_ms: 0,
            agent_sensitive_interval_ms: 0,
            agent_max_wait_ms: 10000,
            agent_cooldown_secs: 0,
            cdp_port: 9222,
            restore_session: true,
            show_bookmarks_bar: false,
            show_status_bar: false,
            minimal_new_tab: true,
            home_animation: true,
            dark_mode: true,
            extra_browser_args: String::new(),
            microphone_origins: Vec::new(),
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
        let mut changed = Vec::new();
        self.microphone_origins.retain(|site| {
            let valid = crate::notifications::origin_of(site).as_ref() == Some(site);
            if !valid {
                changed.push(format!(
                    "Ignored {site:?} in microphone_origins. Use an exact origin such as https://example.com without a path."
                ));
            }
            valid
        });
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

    /// Stripped, low-CPU and low-RAM Chromium/CEF command-line switches.
    pub fn browser_args(&self) -> String {
        let renderer_cap = self.max_live_tabs.clamp(2, 8);
        // Avoid retaining whole prior pages or starting unused Chromium services; FEATURES says
        // why for each, and Settings lists them.
        let off: Vec<&Feature> = FEATURES.iter().filter(|f| !self.turned_on(f)).collect();
        let disabled: Vec<&str> = off.iter().flat_map(|f| f.disables).copied().collect();
        let enabled: Vec<&str> = off
            .iter()
            .flat_map(|f| f.enables)
            .chain(ENABLES)
            .copied()
            .collect();
        let mut args = vec![
            format!("--disable-features={}", disabled.join(",")),
            format!("--enable-features={}", enabled.join(",")),
        ];
        args.extend(off.iter().flat_map(|f| f.switches).map(|s| s.to_string()));
        args.extend([
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            // Share renderers per site, limit process count and caches, and favor smaller V8 heaps.
            "--process-per-site".into(),
            format!("--renderer-process-limit={renderer_cap}"),
            "--js-flags=--optimize-for-size".into(),
            "--disk-cache-size=104857600".into(),
            "--media-cache-size=33554432".into(),
        ]);
        if self.disable_gpu {
            args.push("--disable-gpu".into());
        } else {
            args.push("--enable-gpu-rasterization".into());
            args.push("--enable-zero-copy".into());
            args.push("--enable-accelerated-video-decode".into());
            args.push("--num-raster-threads=1".into());
        }
        let extra = self.extra_browser_args.trim();
        if !extra.is_empty() {
            args.push(extra.to_string());
        }
        args.join(" ")
    }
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
    fn microphone_is_opt_in_and_never_expands_a_path_to_a_whole_site() {
        assert!(Config::default().microphone_origins.is_empty());
        let mut cfg: Config = toml::from_str(
            r#"microphone_origins = ["http://127.0.0.1:8000", "https://example.com/chat", "*"]"#,
        )
        .unwrap();
        assert_eq!(cfg.sanitize().len(), 2);
        assert_eq!(cfg.microphone_origins, ["http://127.0.0.1:8000"]);
        let saved = toml::to_string(&cfg).unwrap();
        assert_eq!(toml::from_str::<Config>(&saved).unwrap(), cfg);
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
    fn browser_args_include_low_cpu_and_stripped_flags() {
        let cfg = Config::default();
        let args = cfg.browser_args();
        assert!(args.contains("--process-per-site"));
        assert!(args.contains("--renderer-process-limit=3"));
        assert!(args.contains("--disable-background-networking"));
        assert!(args.contains("BackForwardCache"));
        let disabled = args
            .split_whitespace()
            .find_map(|a| a.strip_prefix("--disable-features="))
            .unwrap();
        assert!(disabled.split(',').any(|f| f == "FedCm"));
        assert!(args.contains("IntensiveWakeUpThrottling:grace_period_seconds/10"));
        assert!(args.contains("QuickIntensiveTimerThrottlingAfterLoading"));
        assert!(args.contains("UseEcoQoSForBackgroundProcess"));
        assert!(args.contains("--num-raster-threads=1"));
        assert!(args.contains("--enable-accelerated-video-decode"));
        assert!(args.contains("--js-flags=--optimize-for-size"));
        assert!(!args.contains("--no-sandbox"));
        assert!(!args.contains("remote-allow-origins=*"));
        assert!(!args.contains("disable-client-side-phishing-detection"));
    }

    #[test]
    fn large_values_stay_and_replaced_ones_are_reported() {
        let mut config: Config = toml::from_str(
            "max_live_tabs = 500\nsuspend_after_secs = 18446744073709551615\n\
             unload_after_mins = 100000\nmemory_budget_mb = 50\nagent_interval_ms = 0\n\
             agent_max_wait_ms = 600000\nagent_cooldown_secs = 0\nlog_level = \"loud\"\n",
        )
        .unwrap();
        let changed = config.sanitize();
        assert_eq!(config.max_live_tabs, 500);
        assert_eq!(config.suspend_after_secs, u64::MAX);
        assert_eq!(config.unload_after_mins, 100_000);
        assert_eq!(config.agent_interval_ms, 0);
        assert_eq!(config.agent_max_wait_ms, 600_000);
        assert_eq!(config.agent_cooldown_secs, 0);
        assert_eq!(config.memory_budget_mb, 100);
        assert_eq!(config.log_level, "info");
        assert_eq!(
            changed,
            [
                "In config.toml, memory_budget_mb = 50 is below 100, the lowest Tachyon can use, so it uses 100.",
                "In config.toml, log_level = \"loud\" is not info, debug or trace, so Tachyon uses info.",
            ]
        );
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
        // The same Chromium as before the list: nothing is turned on or off by default.
        let mut before: Vec<String> = "Translate,OptimizationHints,MediaRouter,DialMediaRouteProvider,InterestFeedContentSuggestions,AutofillServerCommunication,BackForwardCache,GlobalMediaControls,HardwareMediaKeyHandling,PaintHolding,SpareRendererForSitePerProcess,LiveCaption,LensOverlay,BackgroundTracing,MediaEngagementBypassAutoplayPolicies,Prerender2,FedCm"
            .split(',')
            .map(str::to_owned)
            .collect();
        before.sort();
        assert_eq!(flags(&default, "--disable-features="), before);
        let mut enabled: Vec<String> = "IntensiveWakeUpThrottling:grace_period_seconds/10,QuickIntensiveTimerThrottlingAfterLoading,UseEcoQoSForBackgroundProcess,BatterySaverModeAlignWakeUps,ThrottleUnimportantFrameTimers"
            .split(',')
            .map(str::to_owned)
            .collect();
        enabled.sort();
        assert_eq!(flags(&default, "--enable-features="), enabled);
        for switch in [
            "--disable-background-networking",
            "--disable-domain-reliability",
            "--disable-sync",
            "--disable-default-apps",
            "--disable-breakpad",
            "--disable-crash-reporter",
            "--disable-speech-api",
            "--disable-notifications",
            "--disable-print-preview",
            "--disable-pings",
            "--metrics-recording-only",
        ] {
            assert!(default.split_whitespace().any(|a| a == switch), "{switch}");
            assert!(
                FEATURES.iter().any(|f| f.switches.contains(&switch)),
                "{switch} has a line in Settings"
            );
        }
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
        }
        assert!(FEATURES
            .iter()
            .any(|f| f.key == "sign_in_prompt" && f.warning && f.disables == ["FedCm"]));

        // Every switch on: only what has no switch stays off.
        let mut all = Config::default();
        for value in all.chromium.values_mut() {
            *value = true;
        }
        let args = all.browser_args();
        assert_eq!(
            flags(&args, "--disable-features="),
            [
                "AutofillServerCommunication",
                "BackgroundTracing",
                "DialMediaRouteProvider",
                "GlobalMediaControls",
                "InterestFeedContentSuggestions",
                "LensOverlay",
                "LiveCaption",
                "MediaRouter",
                "OptimizationHints",
                "Translate",
            ]
        );
        assert!(args.contains("--disable-speech-api"));
        assert!(!args.contains("--disable-print-preview"));
        assert!(!args.contains("grace_period_seconds"));
        assert!(!args.contains("QuickIntensiveTimerThrottlingAfterLoading"));
        assert!(args.contains("UseEcoQoSForBackgroundProcess"));
        assert!(args.contains("--disable-background-networking"));
        assert!(args.contains("--metrics-recording-only"));
        assert!(args.contains("--disable-notifications"));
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
        assert_eq!(
            changed,
            [
                "In config.toml, [chromium] has no switch named print_previw, so Tachyon leaves it out.",
                "In config.toml, [chromium] has no switch named translate, so Tachyon leaves it out.",
            ]
        );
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
    }
}
