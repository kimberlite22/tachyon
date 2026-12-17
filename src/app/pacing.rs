//! Only MCP calls can acquire a slot. The UI thread owns both the host table
//! and the tabs, so reservation and dispatch cannot race. Never wait here.
use super::*;
use mcp::agent::Op;
use mcp::Call;
use serde_json::{json, Value};
use std::rc::Weak;
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone)]
pub(super) struct McpAnswer(pub Sender<Reply>);

impl McpAnswer {
    pub fn send(&self, result: Result<Value, String>) -> Result<(), ()> {
        self.0.send(Reply::Done(result)).map_err(|_| ())
    }
}

pub(super) enum Reply {
    Done(Result<Value, String>),
    Stop(Value),
    Wait(Box<Call>, Wait),
}

pub(super) struct Wait {
    host: String,
    budget: Duration,
    delay: Duration,
    loading: Option<Receiver<()>>,
}

impl Wait {
    // Runs only on the existing HTTP request thread. A dropped tab, failed
    // navigation or completed block check disconnects the waiting receivers.
    pub fn run(self) -> Result<(), String> {
        let remaining = self.budget.saturating_sub(mcp::pacing::waited());
        let start = Instant::now();
        let expired = if remaining.is_zero() || self.delay > remaining {
            true
        } else if let Some(rx) = self.loading {
            matches!(
                rx.recv_timeout(remaining),
                Err(mpsc::RecvTimeoutError::Timeout)
            )
        } else {
            std::thread::sleep(self.delay);
            false
        };
        let status = expired.then(|| json!({"status":"paced","host":self.host,
            "retry_after_ms":self.delay.as_millis().max(1),
            "message":"Another agent page is loading or the site interval exceeds the wait budget. Retry later."}));
        mcp::pacing::record(start.elapsed(), status);
        if expired {
            Err("Agent page request paced".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
struct Site {
    host: String,
    origin: String,
    sensitive: bool,
}

impl Site {
    fn parse(url: &str) -> Option<Self> {
        let url = url::Url::parse(url).ok()?;
        if !matches!(url.scheme(), "https" | "http") {
            return None;
        }
        let host = url.host_str()?.trim_end_matches('.');
        if host.is_empty() {
            return None;
        }
        // Keep mobile, consent and short links in the same budget. Google's
        // unrelated properties (Docs, Drive, etc.) have independent budgets.
        let family =
            if host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com") {
                Some("youtube.com")
            } else if host == "tiktok.com" || host.ends_with(".tiktok.com") {
                Some("tiktok.com")
            } else if matches!(
                host,
                "google.com" | "www.google.com" | "consent.google.com" | "sorry.google.com"
            ) {
                Some("google.com")
            } else {
                None
            };
        Some(Self {
            host: family.unwrap_or(host).into(),
            origin: url.origin().ascii_serialization(),
            sensitive: family.is_some(),
        })
    }
}

pub(super) struct Flight {
    site: Site,
    started: Instant,
    listeners: RefCell<Vec<Sender<()>>>,
}

#[derive(Default)]
struct Slot {
    next: Option<Instant>,
    flight: Weak<Flight>,
    block: Option<(Instant, Value)>,
}

#[derive(Default)]
pub(super) struct Sites(HashMap<String, Slot>);

enum Decision {
    Allow,
    Load(TabId, Rc<Flight>),
    Wait(Wait),
    Stop(Value),
}

impl Sites {
    fn blocked(&self, site: &Site, now: Instant) -> Option<Value> {
        let (until, status) = self.0.get(&site.host)?.block.as_ref()?;
        (*until > now).then(|| status.clone())
    }

    fn block(&mut self, site: &Site, reason: &str, secs: u64) {
        let status = json!({"status":"blocked","host":site.host,"url":site.origin,"reason":reason,
            "until_unix_seconds":storage::now_secs()+secs,
            "message":"Stop using this site until the pause expires or it has been reviewed. Use clear_site_block with a reason after review."});
        self.0.entry(site.host.clone()).or_default().block =
            Some((Instant::now() + Duration::from_secs(secs), status));
    }

    pub fn clear(&mut self, host: &str) -> Result<Value, String> {
        self.0
            .get_mut(host)
            .and_then(|slot| slot.block.take())
            .ok_or("Use the exact host from a blocked result")?;
        Ok(json!({"status":"cleared","host":host}))
    }

    fn admit(&mut self, site: Site, tab: Option<TabId>, cfg: &Config, now: Instant) -> Decision {
        if let Some(status) = self.blocked(&site, now) {
            return Decision::Stop(status);
        }
        if self.0.len() >= 64 {
            self.0.retain(|_, s| {
                s.flight.strong_count() > 0
                    || s.next.is_some_and(|t| t > now)
                    || s.block.as_ref().is_some_and(|(t, _)| *t > now)
            });
        }
        let slot = self.0.entry(site.host.clone()).or_default();
        let delay = slot.next.unwrap_or(now).saturating_duration_since(now);
        let flight = slot.flight.upgrade();
        if !delay.is_zero() || flight.is_some() {
            return Decision::Wait(Wait {
                host: site.host,
                budget: Duration::from_millis(cfg.agent_max_wait_ms),
                delay,
                loading: flight.map(|f| {
                    let (tx, rx) = mpsc::channel();
                    f.listeners.borrow_mut().push(tx);
                    rx
                }),
            });
        }
        let interval = if site.sensitive {
            cfg.agent_sensitive_interval_ms
        } else {
            cfg.agent_interval_ms
        };
        slot.next = Some(now + Duration::from_millis(interval));
        let Some(tab) = tab else {
            return Decision::Allow;
        };
        let flight = Rc::new(Flight {
            site,
            started: now,
            listeners: Default::default(),
        });
        slot.flight = Rc::downgrade(&flight);
        Decision::Load(tab, flight)
    }
}

impl App {
    pub(super) fn paced_call(&mut self, mut call: Call, answer: McpAnswer) {
        match self.agent_request(&mut call) {
            Decision::Allow => self.run_mcp_call(call, answer),
            Decision::Wait(wait) => {
                let _ = answer.0.send(Reply::Wait(Box::new(call), wait));
            }
            Decision::Stop(status) => {
                let _ = answer.0.send(Reply::Stop(status));
            }
            Decision::Load(id, flight) => {
                self.run_mcp_call(call, answer);
                if let Some(tab) = self
                    .all_tabs_mut()
                    .find(|t| t.id == id && t.agent && (t.view.is_some() || t.loading))
                {
                    tab.work.flight = Some(flight);
                }
            }
        }
    }

    fn agent_request(&mut self, call: &mut Call) -> Decision {
        let now = Instant::now();
        let expand = |input: &str| {
            url_input::to_url_with_bangs(input, &self.cfg.search_url, &self.cfg.bangs)
        };
        let mut load = false;
        let mut scroll = false;
        let mut target = None;
        let mut check_only = false;
        let mut history = None;
        let tab = match call {
            Call::NewTab(new) => {
                target = new.url.as_deref().and_then(expand);
                None
            }
            Call::Navigate { tab, url } => {
                load = true;
                target = expand(url);
                Some(tab)
            }
            Call::Back { tab } => {
                history = Some(false);
                Some(tab)
            }
            Call::Forward { tab } => {
                history = Some(true);
                Some(tab)
            }
            Call::Reload { tab } => {
                load = true;
                Some(tab)
            }
            Call::PageText { tab }
            | Call::PageHtml { tab }
            | Call::Screenshot { tab }
            | Call::ExecuteJs { tab, .. } => Some(tab),
            Call::Agent(cmd) => match &cmd.op {
                Op::Open {
                    url, canvas: None, ..
                } => {
                    target = expand(url);
                    None
                }
                Op::Begin(action) => {
                    check_only = !matches!(
                        action.as_str(),
                        "read"
                            | "snapshot"
                            | "page_status"
                            | "evaluate"
                            | "capture"
                            | "video_frames"
                            | "media"
                            | "watch"
                            | "listen"
                    );
                    Some(&mut cmd.tab)
                }
                Op::BatchRead => Some(&mut cmd.tab),
                Op::CheckScroll => {
                    scroll = true;
                    check_only = true;
                    Some(&mut cmd.tab)
                }
                Op::Status => {
                    check_only = true;
                    Some(&mut cmd.tab)
                }
                Op::Cdp(method, params) => {
                    match method.as_str() {
                        "Page.navigate" => {
                            load = true;
                            target = params["url"].as_str().map(String::from);
                        }
                        "Page.reload" | "Page.reloadIgnoringCache" => load = true,
                        "Input.synthesizeScrollGesture" => scroll = true,
                        "Input.dispatchMouseEvent" if params["type"] == "mouseWheel" => {
                            scroll = true
                        }
                        _ => return Decision::Allow,
                    }
                    check_only = scroll;
                    Some(&mut cmd.tab)
                }
                _ => return Decision::Allow,
            },
            _ => return Decision::Allow,
        };
        let Some(tab) = tab else {
            return match target.as_deref().and_then(Site::parse) {
                Some(site) => self.sites.admit(site, Some(self.next_id), &self.cfg, now),
                None => Decision::Allow,
            };
        };
        let Ok(idx) = self.mcp_tab_index(*tab) else {
            return Decision::Allow;
        };
        let t = &self.tabs[idx];
        if !t.agent {
            return Decision::Allow;
        }
        // An omitted legacy ID must not follow focus to a personal tab while waiting.
        *tab = Some(t.id);
        if let Some(forward) = history {
            target = t.view.as_ref().and_then(|v| v.history_destination(forward));
            load = target.is_some();
            if !load && t.view.is_some() {
                return Decision::Allow;
            }
        }
        if t.view.is_none()
            && !t.creating
            && !t.loading
            && !matches!(
                call,
                Call::Agent(mcp::agent::Command { op: Op::Status, .. })
            )
        {
            load = true;
            check_only = false;
        }
        let Some(site) = Site::parse(target.as_deref().unwrap_or(&t.url)) else {
            return Decision::Allow;
        };
        if let Some(mut status) = self.sites.blocked(&site, now) {
            status["tab"] = json!(t.id);
            return Decision::Stop(status);
        }
        if scroll && site.sensitive {
            return Decision::Stop(json!({"status":"scroll_refused","host":site.host,
                "message":"Automated scrolling is disabled on this site."}));
        }
        if check_only {
            return Decision::Allow;
        }
        self.sites.admit(site, load.then_some(t.id), &self.cfg, now)
    }

    pub(super) fn check_agent_load(&mut self, idx: usize, success: bool) {
        let tab = &mut self.tabs[idx];
        let Some(view) = tab.view.as_ref().filter(|_| success) else {
            tab.work.flight = None;
            return;
        };
        if view.loading() {
            return;
        }
        let started = tab.work.flight.as_ref().unwrap().started;
        if view.http_status() == Some(429) {
            self.finish_agent_load(idx, started, Some("http_429"));
            return;
        }
        let id = tab.id;
        view.execute_script(include_str!("agent-block.js"), move |result| {
            let reason = match result.as_deref() {
                Ok("\"verification\"") => Some("verification"),
                Ok("\"consent\"") => Some("consent"),
                Ok("\"unusual_traffic\"") => Some("unusual_traffic"),
                _ => None,
            };
            post(Event::Engine(
                id,
                EngineEvent::AgentChecked(started, reason),
            ));
        });
    }

    pub(super) fn finish_agent_load(&mut self, idx: usize, started: Instant, reason: Option<&str>) {
        let tab = &mut self.tabs[idx];
        let Some(flight) = tab.work.flight.take_if(|f| f.started == started) else {
            return;
        };
        if let Some(reason) = reason {
            self.sites
                .block(&flight.site, reason, self.cfg.agent_cooldown_secs);
            // A YouTube request may end at Google's unusual-traffic check.
            if let Some(final_site) = Site::parse(&tab.url) {
                self.sites
                    .block(&final_site, reason, self.cfg.agent_cooldown_secs);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(url: &str) -> Site {
        Site::parse(url).unwrap()
    }

    #[test]
    fn buckets_use_canonical_hosts_without_credentials_or_path_tokens() {
        let s = site("https://user:token@M.YouTube.Com.:443/secret?token=private#hidden");
        assert_eq!(s.host, "youtube.com");
        assert_eq!(s.origin, "https://m.youtube.com.");
        assert_eq!(site("https://%79outu.be/path").host, s.host);
        assert!(site("https://www.google.com/search?q=term").sensitive);
        assert!(site("https://www.tiktok.com/").sensitive);
        for safe in [
            "https://nottiktok.com/",
            "https://docs.google.com/",
            "https://youtube.com.example/",
        ] {
            assert!(!site(safe).sensitive);
        }
        assert!(Site::parse("file:///C:/test").is_none());
        assert!(Site::parse("data:text/html,test").is_none());
    }

    #[test]
    fn one_live_load_even_after_interval_and_no_shared_budget_across_hosts() {
        let mut sites = Sites::default();
        let cfg = Config::default();
        let now = Instant::now();
        let url = "https://www.youtube.com/";
        let Decision::Load(_, flight) = sites.admit(site(url), Some(1), &cfg, now) else {
            panic!()
        };
        let Decision::Wait(wait) = sites.admit(site("https://youtu.be/"), Some(2), &cfg, now)
        else {
            panic!()
        };
        assert_eq!(wait.delay, Duration::from_secs(3));
        assert!(matches!(
            sites.admit(site("https://other.example"), None, &cfg, now),
            Decision::Allow
        ));
        let later = now + Duration::from_secs(5);
        assert!(matches!(
            sites.admit(site(url), Some(2), &cfg, later),
            Decision::Wait(_)
        ));
        drop(flight);
        assert!(matches!(
            wait.loading.unwrap().try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(matches!(
            sites.admit(site(url), None, &cfg, later),
            Decision::Allow
        ));
    }

    #[test]
    fn block_wins_over_waiters_and_clearing_does_not_reset_interval() {
        let mut sites = Sites::default();
        let cfg = Config::default();
        let url = "https://example.org/secret?key=private";
        let now = Instant::now();
        sites.admit(site(url), None, &cfg, now);
        sites.block(&site(url), "verification", 900);
        let Decision::Stop(result) = sites.admit(site(url), Some(2), &cfg, now) else {
            panic!()
        };
        assert_eq!(result["url"], "https://example.org");
        assert!(!result.to_string().contains("private"));
        assert!(sites
            .blocked(&site(url), now + Duration::from_secs(901))
            .is_none());
        assert!(sites.clear("example.com").is_err());
        sites.clear("example.org").unwrap();
        assert!(matches!(
            sites.admit(site(url), Some(2), &cfg, now),
            Decision::Wait(_)
        ));
    }
}
