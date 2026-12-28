//! Site decisions belong to the app, shared by its windows. A WebView owns only
//! outstanding CEF requests. A queued click must still identify the same request.
use super::*;
use crate::notifications::{origin_of, Decision};
use webview::permissions::{Permission, Question};

fn decision(answer: i32) -> Option<Decision> {
    match answer {
        1 => Some(Decision::Allow),
        2 => Some(Decision::Block),
        _ => None,
    }
}

enum Action {
    Answer(Option<Decision>),
    Ask,
}

fn policy(
    question: &Question,
    agent: bool,
    untouched_agent: bool,
    saved: impl Fn(Permission) -> Option<Decision>,
) -> Action {
    let mut missing = false;
    for &kind in &question.kinds {
        match saved(kind) {
            Some(Decision::Block) => return Action::Answer(Some(Decision::Block)),
            Some(Decision::Allow) if !kind.once() => {}
            _ => missing = true,
        }
    }
    if !missing || (untouched_agent && question.kinds == [Permission::Downloads]) {
        Action::Answer(Some(Decision::Allow))
    } else if agent {
        // A Chromium Deny would write a persistent exception on behalf of the agent.
        Action::Answer(None)
    } else {
        Action::Ask
    }
}

impl App {
    fn saved_permission(&self, origin: &str, private: bool, kind: Permission) -> Option<Decision> {
        let sites = if private {
            &self.private_permissions
        } else {
            &self.cfg.site_permissions
        };
        sites.get(origin).and_then(|site| site.get(&kind)).copied()
    }

    fn permission_action(&self, tab: &Tab, question: &Question) -> Action {
        if tab.blocked.is_some()
            || tab.cert_error.is_some()
            || origin_of(&tab.url).as_ref() != Some(&question.page)
        {
            return Action::Answer(None);
        }
        let untouched_agent = tab.agent && (!tab.work.important || tab.work.canvas);
        policy(question, tab.agent, untouched_agent, |kind| {
            self.saved_permission(&question.origin, tab.private, kind)
        })
    }

    pub(super) fn resolve_permissions(&mut self, idx: usize) {
        let mut blocked_downloads = false;
        {
            let tab = &self.tabs[idx];
            if let Some(view) = &tab.view {
                while let Some(question) = view.permission() {
                    let Action::Answer(answer) = self.permission_action(tab, &question) else {
                        break;
                    };
                    let ephemeral_download = answer == Some(Decision::Allow)
                        && question.kinds == [Permission::Downloads]
                        && self
                            .saved_permission(&question.origin, tab.private, Permission::Downloads)
                            .is_none();
                    if answer == Some(Decision::Block)
                        && tab.agent
                        && question.kinds == [Permission::Downloads]
                    {
                        blocked_downloads = true;
                    }
                    view.answer_permission(question.id, answer);
                    // Clear Chromium's persisted AUTOMATIC_DOWNLOADS grant when it was auto-allowed
                    // only for an untouched agent tab, so the user's saved permissions stay clean.
                    if ephemeral_download && self.env.is_some() {
                        use cef::ImplBrowserHost;
                        let ctx = if tab.private {
                            view.host().and_then(|h| h.request_context())
                        } else {
                            cef::request_context_get_global_context()
                        };
                        if let Some(context) = ctx {
                            Permission::Downloads.clear(&context, &question.origin);
                        }
                    }
                }
            }
        }
        if blocked_downloads {
            self.tabs[idx].note_for_agent(serde_json::json!({
                "kind": "permission_blocked",
                "permission": "downloads",
                "message": "Multiple automatic downloads blocked by site settings",
            }));
        }
        if idx == self.active {
            self.refresh_site_prompt();
        }
    }

    pub(super) fn show_permission(&self) -> bool {
        let Some(tab) = self
            .tabs
            .get(self.active)
            .filter(|t| !t.agent && self.page() == Page::Web)
        else {
            return false;
        };
        let Some(question) = tab.view.as_ref().and_then(WebView::permission) else {
            return false;
        };
        if !matches!(self.permission_action(tab, &question), Action::Ask) {
            return false;
        }
        self.ui.set_site_prompt_id(question.id);
        self.ui.set_site_once(question.once());
        self.ui.set_site_prompt(question.prompt().into());
        true
    }

    pub(super) fn answer_site_prompt(&mut self, id: i32, answer: i32) {
        if id != self.ui.get_site_prompt_id() || self.ui.get_site_prompt().is_empty() {
            return;
        }
        if id == 0 {
            self.answer_notification(answer);
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let Some(view) = &tab.view else { return };
        let Some(q) = view.permission().filter(|q| q.id == id) else {
            return;
        };
        if !matches!(self.permission_action(tab, &q), Action::Ask) {
            self.resolve_permissions(self.active);
            return;
        }
        let private = tab.private;
        let answer = decision(answer);
        if view.answer_permission(id, answer) && answer.is_some() && !q.once() {
            // A combined camera and microphone denial doesn't revoke an earlier grant.
            for kind in q.kinds {
                if self.saved_permission(&q.origin, private, kind).is_none() {
                    self.record_permission(&q.origin, private, kind, answer);
                }
            }
            self.permissions_changed(private);
        } else {
            self.resolve_permissions(self.active);
        }
    }

    fn record_permission(
        &mut self,
        origin: &str,
        private: bool,
        kind: Permission,
        answer: Option<Decision>,
    ) {
        let sites = if private {
            &mut self.private_permissions
        } else {
            &mut self.cfg.site_permissions
        };
        if let Some(answer) = answer {
            sites
                .entry(origin.to_owned())
                .or_default()
                .insert(kind, answer);
        } else if let Some(site) = sites.get_mut(origin) {
            site.remove(&kind);
            if site.is_empty() {
                sites.remove(origin);
            }
        }
    }

    fn permissions_changed(&mut self, private: bool) {
        if !private {
            self.save_config();
            self.refresh_permissions();
        }
        self.for_each_window(|app| {
            let pending: Vec<_> = app
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| {
                    tab.private == private
                        && tab.view.as_ref().and_then(WebView::permission).is_some()
                })
                .map(|(idx, _)| idx)
                .collect();
            for idx in pending {
                app.resolve_permissions(idx);
            }
            app.refresh_site_prompt();
        });
    }

    pub(super) fn edit_permission(&mut self, row: PermissionData, private: bool, answer: i32) {
        self.change_permission(row, private, answer);
        self.permissions_changed(private);
    }

    pub(super) fn reset_permissions(&mut self, rows: Vec<PermissionData>, private: bool) {
        if rows.is_empty() {
            return;
        }
        for row in rows {
            self.change_permission(row, private, 0);
        }
        self.permissions_changed(private);
    }

    fn change_permission(&mut self, row: PermissionData, private: bool, answer: i32) {
        let Some(&kind) = Permission::ALL.get(row.kind as usize) else {
            return;
        };
        let origin = row.origin.as_str();
        if self.saved_permission(origin, private, kind).is_none()
            || origin_of(origin).as_deref() != Some(origin)
        {
            return;
        }
        self.record_permission(origin, private, kind, decision(answer));
        if self.env.is_some() {
            if !private {
                if let Some(context) = cef::request_context_get_global_context() {
                    kind.clear(&context, origin);
                }
                return;
            }
            use cef::ImplBrowserHost;
            for tab in self.all_tabs().filter(|t| t.private) {
                if let Some(context) = tab
                    .view
                    .as_ref()
                    .and_then(WebView::host)
                    .and_then(|h| h.request_context())
                {
                    kind.clear(&context, origin);
                }
            }
        }
    }

    pub(super) fn permission_rows(&self, origin: &str, private: bool) -> Vec<PermissionData> {
        Permission::ALL
            .iter()
            .enumerate()
            .filter_map(|(id, &kind)| {
                let answer = self.saved_permission(origin, private, kind)?;
                (!kind.once()).then(|| PermissionData {
                    origin: origin.into(),
                    kind: id as i32,
                    label: kind.label().into(),
                    allowed: answer == Decision::Allow,
                })
            })
            .collect()
    }

    pub(super) fn refresh_permissions(&self) {
        let rows: Vec<_> = self
            .cfg
            .site_permissions
            .keys()
            .flat_map(|o| self.permission_rows(o, false))
            .collect();
        self.models.permissions.set_vec(rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Decision::*;
    use Permission::*;

    #[test]
    fn combined_requests_require_every_grant_and_agents_cannot_prompt() {
        let mut q = Question {
            id: 1,
            origin: "https://a.test".into(),
            page: "https://a.test".into(),
            kinds: vec![Camera, Microphone],
        };
        let mic = |kind| (kind == Microphone).then_some(Allow);
        assert!(matches!(policy(&q, false, false, mic), Action::Ask));
        assert!(matches!(policy(&q, true, true, mic), Action::Answer(None)));
        for agent in [false, true] {
            assert!(matches!(
                policy(&q, agent, agent, |_| Some(Allow)),
                Action::Answer(Some(Allow))
            ));
            assert!(matches!(
                policy(&q, agent, agent, |k| (k == Microphone).then_some(Block)),
                Action::Answer(Some(Block))
            ));
        }
        q.kinds.push(Screen);
        assert!(matches!(
            policy(&q, false, false, |_| Some(Allow)),
            Action::Ask
        ));
        assert!(matches!(
            policy(&q, true, true, |_| Some(Allow)),
            Action::Answer(None)
        ));
        let dl = Question {
            id: 2,
            origin: "https://a.test".into(),
            page: "https://a.test".into(),
            kinds: vec![Downloads],
        };
        assert!(matches!(
            policy(&dl, true, true, |_| None),
            Action::Answer(Some(Allow))
        ));
        assert!(matches!(
            policy(&dl, true, false, |_| None),
            Action::Answer(None)
        ));
        assert!(matches!(
            policy(&dl, true, true, |_| Some(Block)),
            Action::Answer(Some(Block))
        ));
    }
}
