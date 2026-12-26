use super::*;

impl App {
    pub(super) fn microphone_requested(&self, idx: usize) {
        let Some(view) = &self.tabs[idx].view else {
            return;
        };
        let Some(origin) = view.microphone_origin() else {
            return;
        };
        if let Some(allow) = self.cfg.microphone(&origin) {
            view.answer_microphone(&origin, allow);
        }
        if idx == self.active {
            self.refresh_microphone_prompt();
        }
    }

    pub(super) fn refresh_microphone_prompt(&self) {
        let origin = self
            .tabs
            .get(self.active)
            .filter(|_| self.page() == Page::Web)
            .and_then(|tab| tab.view.as_ref())
            .and_then(|view| view.microphone_origin())
            .unwrap_or_default();
        self.ui.set_microphone_prompt(origin.into());
    }

    pub(super) fn answer_microphone_prompt(&mut self, origin: &str, answer: i32) {
        let Some(view) = self.tabs.get(self.active).and_then(|tab| tab.view.as_ref()) else {
            return;
        };
        if view.microphone_origin().as_deref() != Some(origin) {
            return;
        }
        if answer == 0 {
            view.answer_microphone(origin, false);
            self.refresh_microphone_prompt();
        } else {
            self.set_microphone(origin, answer);
        }
    }

    pub(super) fn set_microphone(&mut self, origin: &str, answer: i32) {
        let allow = match answer {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        };
        self.cfg.set_microphone(origin, allow);
        if let Err(e) = self.cfg.save(&self.paths.config()) {
            self.show_notice(notices::Topic::Config,
                format!("Could not save microphone access for {origin}. This change only applies until restart. {e}"), None);
        }
        if let Some(allow) = allow {
            self.for_each_window(|app| {
                for view in app.tabs.iter().filter_map(|tab| tab.view.as_ref()) {
                    view.answer_microphone(origin, allow);
                }
                app.refresh_microphone_prompt();
            });
        }
        self.refresh_microphone_sites();
    }

    pub(super) fn refresh_microphone_sites(&self) {
        let mut sites = Vec::new();
        for (origins, allowed) in [
            (&self.cfg.microphone_origins, true),
            (&self.cfg.blocked_microphone_origins, false),
        ] {
            sites.extend(origins.iter().map(|origin| SiteData {
                origin: origin.as_str().into(),
                allowed,
                ..Default::default()
            }));
        }
        sites.sort_by(|a, b| a.origin.as_str().cmp(b.origin.as_str()));
        let rows = ModelRc::new(VecModel::from(sites));
        self.each_ui(|ui| ui.set_microphone_sites(rows.clone()));
    }
}
