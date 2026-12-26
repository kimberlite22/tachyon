//! The settings page's Chromium section: every Chromium feature Tachyon turns off, why, and a
//! switch for those Tachyon can turn back on. The list itself is `config::FEATURES`.

use super::*;
use crate::config::{Off, FEATURES};
use std::collections::BTreeMap;

/// The section's rows: switches, features Tachyon has no place for, and those that stay off.
pub(super) struct Rows {
    pub switches: Vec<ChromiumFeature>,
    pub missing: Vec<ChromiumFeature>,
    pub always_off: Vec<ChromiumFeature>,
    /// A switch differs from what the running Chromium started with.
    pub restart: bool,
}

/// The rows for `cfg`, marking switches that differ from `started` (None before Chromium starts).
pub(super) fn rows(cfg: &Config, started: Option<&BTreeMap<String, bool>>) -> Rows {
    let list = |off: Off| -> Vec<ChromiumFeature> {
        FEATURES
            .iter()
            .filter(|f| f.off == off)
            .map(|f| {
                let on = off == Off::Switch && cfg.feature_on(f.key);
                let was = started.map(|m| m.get(f.key).copied().unwrap_or(false));
                ChromiumFeature {
                    key: f.key.into(),
                    name: f.name.into(),
                    why: f.why.into(),
                    on,
                    warning: f.warning,
                    pending: was.is_some_and(|was| was != on),
                }
            })
            .collect()
    };
    let switches = list(Off::Switch);
    Rows {
        restart: switches.iter().any(|f| f.pending),
        switches,
        missing: list(Off::NotInTachyon),
        always_off: list(Off::Always),
    }
}

impl AppWindow {
    pub(super) fn set_switches(&self, switches: ModelRc<ChromiumFeature>) {
        let widevine = switches.iter().position(|f| f.key == "widevine");
        self.set_chromium_switches(switches);
        self.set_widevine_index(widevine.map_or(-1, |i| i as i32));
    }
}

impl App {
    /// Fills the section in every window.
    pub(super) fn refresh_chromium(&self) {
        let rows = rows(&self.cfg, self.engine_chromium.as_ref());
        // One model per list, which every window shows.
        let model = |list: Vec<ChromiumFeature>| ModelRc::new(VecModel::from(list));
        let (switches, missing, always_off) = (
            model(rows.switches),
            model(rows.missing),
            model(rows.always_off),
        );
        self.each_ui(|ui| {
            ui.set_switches(switches.clone());
            ui.set_chromium_missing(missing.clone());
            ui.set_chromium_always_off(always_off.clone());
            ui.set_chromium_restart(rows.restart);
        });
    }

    /// A switch in the section: kept in config.toml, applied when Chromium next starts.
    pub(super) fn set_chromium_feature(&mut self, key: &str, on: bool) {
        let Some(feature) = FEATURES
            .iter()
            .find(|f| f.off == Off::Switch && f.key == key)
        else {
            return;
        };
        self.cfg.chromium.insert(key.to_string(), on);
        log!(
            "Chromium feature \"{}\" turned {} in config.toml",
            feature.name,
            if on { "on" } else { "off" }
        );
        match self.cfg.save(&self.paths.config()) {
            Ok(()) => self.set_status(if self.engine_chromium.is_some() {
                "Saved. Restart Tachyon to apply it"
            } else {
                "Saved"
            }),
            Err(e) => self.show_notice(
                notices::Topic::Config,
                format!("Could not write config.toml, so this change is not kept: {e}"),
                None,
            ),
        }
        self.refresh_chromium();
    }
}
