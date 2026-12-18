//! MCP dispatch and CEF's before-browse callback share one UI-thread host table.
//! Neither waits or re-enters App. Only HTTP request threads may wait.
use super::*;
use mcp::agent::Op;
use mcp::guardrails::{self, CHALLENGE_PAGES, SENSITIVE_SCROLL, SITE_SPACING};
use mcp::Call;
use serde_json::{json, Value};
use std::rc::Weak;
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone)]
pub(super) struct McpAnswer {
    pub sender: Sender<Reply>,
    pub navigation: Option<(TabId, Instant)>,
}

impl McpAnswer {
    pub fn send(&self, result: Result<Value, String>) -> Result<(), ()> {
        // A rejected dispatch never delivers a load completion. The start
        // token keeps a late error from releasing a newer load on this tab.
        if let Some((id, started)) = self.navigation {
            if result.as_ref().ok().is_none_or(|v| {
                v["errorText"].is_string()
                    || v["isDownload"] == true
                    || (v["frameId"].is_string() && !v["loaderId"].is_string())
            }) {
                post(Event::Engine(id, EngineEvent::AgentChecked(started, None)));
            }
        }
        self.sender.send(Reply::Done(result)).map_err(|_| ())
    }
}

pub(super) enum Reply {
    Done(Result<Value, String>),
    Stop(Value),
    Wait(Box<Call>, Wait),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct WaitToken {
    tab: TabId,
    generation: u64,
    manual_starts: Option<u64>,
}

pub(super) struct Wait {
    pub resume: Option<WaitToken>,
    host: String,
    budget: Duration,
    delay: Duration,
    loading: Option<(Instant, Receiver<()>)>,
}

impl Wait {
    // Runs only on the existing HTTP request thread. A dropped tab, failed
    // navigation or completed block check disconnects the waiting receivers.
    pub fn run(self) -> Result<(), String> {
        let remaining = self.budget.saturating_sub(mcp::pacing::waited());
        let start = Instant::now();
        let expired = if remaining.is_zero() || self.delay > remaining {
            true
        } else if let Some((deadline, rx)) = self.loading {
            // Timing out at the load deadline retries admission. Only a
            // shorter caller budget should report the host as still busy.
            let lifetime = deadline.saturating_duration_since(start);
            matches!(
                rx.recv_timeout(remaining.min(lifetime)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) && remaining < lifetime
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

/// `now + gap`, or a century from now when config.toml asks for a gap too long to add.
fn later(now: Instant, gap: Duration) -> Instant {
    now.checked_add(gap)
        .unwrap_or_else(|| now + Duration::from_secs(100 * 365 * 24 * 3600))
}

// Even a renderer that never responds cannot keep a host indefinitely.
const MAX_LOAD: Duration = Duration::from_secs(30);
const MAX_SITES: usize = 1024;

#[derive(Clone, Copy)]
struct Rates {
    ordinary: u64,
    sensitive: u64,
    wait: u64,
}

impl From<&Config> for Rates {
    fn from(cfg: &Config) -> Self {
        Self {
            ordinary: cfg.agent_interval_ms,
            sensitive: cfg.agent_sensitive_interval_ms,
            wait: cfg.agent_max_wait_ms,
        }
    }
}

fn google_search(host: &str, path: &str) -> bool {
    if path != "/search" && !path.starts_with("/search/") {
        return false;
    }
    let Some(suffix) = host
        .strip_prefix("www.")
        .unwrap_or(host)
        .strip_prefix("google.")
    else {
        return false;
    };
    let cc = suffix
        .strip_prefix("co.")
        .or_else(|| suffix.strip_prefix("com."))
        .unwrap_or(suffix);
    cc.len() == 2 && cc.bytes().all(|b| b.is_ascii_lowercase())
}

struct Site {
    host: String,
    origin: String,
    sensitive: bool,
    document: u64,
}

pub(super) fn prevent_scroll(t: &Tab) -> bool {
    t.agent_page()
        && Site::parse(&t.url).is_some_and(|s| s.sensitive)
        && !owner_switched_off(t, SENSITIVE_SCROLL)
}

/// Whether the agent that owns this tab switched the guardrail off for its session.
fn owner_switched_off(t: &Tab, id: &str) -> bool {
    t.work
        .owner
        .as_ref()
        .is_some_and(|o| guardrails::is_off(&o.session, id))
}

impl Site {
    fn forbidden(&self, tab: TabId) -> Value {
        json!({"status":"forbidden","reason":"http_403","host":self.host,"url":self.origin,"tab":tab,
            "message":"Access to this page was denied. Other pages on this site are still available."})
    }

    /// A captcha, bot check, rate limit or consent wall on this page while site pauses are off.
    fn challenged(&self, tab: TabId, reason: &str) -> Value {
        let message = match reason {
            "http_429" => "The site says it got too many requests (HTTP 429), so Tachyon returns this instead of the page. Other agents are not paused. Wait before loading this site again, or use another site.",
            "consent" => "This page asks for cookie consent before it shows its content, which is the user's choice, so Tachyon returns this instead of the page. Ask the user to answer it in this tab, or use another page.",
            _ => "This page asks to prove a person is using it, so Tachyon returns this instead of the page. Other pages on this site and other agents are not affected. Ask the user to solve it in this tab, or use another page.",
        };
        json!({"status":"challenge","reason":reason,"host":self.host,"url":self.origin,"tab":tab,"message":message})
    }

    fn parse(url: &str) -> Option<Self> {
        if !url
            .trim_start()
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("http"))
        {
            return None;
        }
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
            ) || google_search(host, url.path())
            {
                Some("google.com")
            } else {
                None
            };
        // Match the exact requested document without retaining query tokens.
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        url[..url::Position::AfterQuery].hash(&mut hash);
        Some(Self {
            document: hash.finish(),
            host: family.unwrap_or(host).into(),
            origin: url.origin().ascii_serialization(),
            sensitive: family.is_some(),
        })
    }
}

pub(super) struct Flight {
    site: Site,
    started: Instant,
    phase: Cell<Phase>,
    document: Cell<u64>,
    legacy: Cell<Option<Sender<Reply>>>,
    listeners: RefCell<Vec<(Instant, Sender<()>)>>,
}

#[derive(Default)]
struct Slot {
    next: Option<Instant>,
    flight: Weak<Flight>,
    block: Option<Box<Pause>>,
}

struct Pause {
    until: Instant,
    status: Value,
    exceptions: Vec<String>,
}

impl Slot {
    fn busy(&self, now: Instant) -> Option<(Duration, Option<Rc<Flight>>)> {
        let delay = self.next.unwrap_or(now).saturating_duration_since(now);
        let flight = self.flight.upgrade().filter(|f| now < f.started + MAX_LOAD);
        (!delay.is_zero() || flight.is_some()).then_some((delay, flight))
    }

    fn blocked(&self, now: Instant, session: Option<&str>) -> Option<Value> {
        let pause = self.block.as_ref()?;
        (pause.until > now
            && !pause
                .exceptions
                .iter()
                .any(|id| Some(id.as_str()) == session))
        .then(|| pause.status.clone())
    }
}

fn paced_redirect(host: &str, delay: Duration) -> Value {
    json!({"status":"paced","host":host,"retry_after_ms":delay.as_millis().max(1),
        "message":"The destination is busy. Retry later."})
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
    pub fn redact(&self, t: &Tab, status: &mut Value) {
        if t.agent && !self.0.is_empty() {
            if let Some(end) = t.url.find(['?', '#']) {
                status["url"] = json!(&t.url[..end]);
            }
            if let Some(block) = Site::parse(&t.url).and_then(|s| {
                self.blocked_for(
                    &s,
                    Instant::now(),
                    t.work.owner.as_ref().map(|o| o.session.as_str()),
                )
            }) {
                status["url"] = block["url"].clone();
                status["title"] = json!("Blocked");
                status["blocked"] = block;
                if let Some(fields) = status.as_object_mut() {
                    fields.remove("dialog");
                    fields.remove("error");
                }
            }
        }
    }

    fn blocked(&self, site: &Site, now: Instant) -> Option<Value> {
        self.blocked_for(site, now, None)
    }

    fn blocked_for(&self, site: &Site, now: Instant, session: Option<&str>) -> Option<Value> {
        self.0.get(&site.host)?.blocked(now, session)
    }

    // Never evict a live interval, navigation or pause to admit a new host.
    // A stalled tab may still hold its expired flight until its next event.
    fn full_for(&mut self, host: &str, now: Instant) -> bool {
        if self.0.len() < 64 || self.0.contains_key(host) {
            return false;
        }
        self.0.retain(|_, slot| {
            slot.busy(now).is_some() || slot.block.as_ref().is_some_and(|p| p.until > now)
        });
        self.0.len() >= MAX_SITES
    }

    fn block(&mut self, site: &Site, reason: &str, secs: u64) -> bool {
        if secs == 0 {
            return true;
        }
        let now = Instant::now();
        if self.full_for(&site.host, now) {
            return false;
        }
        let status = json!({"status":"blocked","host":site.host,"url":site.origin,"reason":reason,
            "until_unix_seconds":storage::now_secs().saturating_add(secs),
            "message":"This site is paused after a challenge (agent_cooldown_secs). guardrails accepts clear_site, scope and reason."});
        self.0.entry(site.host.clone()).or_default().block = Some(Box::new(Pause {
            until: later(now, Duration::from_secs(secs)),
            status,
            exceptions: Vec::new(),
        }));
        true
    }

    pub(super) fn exempt(&mut self, host: &str, sessions: Vec<String>) -> Result<Value, String> {
        let pause = self
            .0
            .get_mut(host)
            .and_then(|s| s.block.as_mut())
            .filter(|p| p.until > Instant::now())
            .ok_or("No active pause for this host")?;
        for session in sessions {
            if !pause.exceptions.contains(&session) {
                pause.exceptions.push(session);
            }
        }
        Ok(
            json!({"status":"cleared","host":host,"until_unix_seconds":pause.status["until_unix_seconds"]}),
        )
    }

    pub fn clear(&mut self, host: &str) -> Result<Value, String> {
        self.0
            .get_mut(host)
            .and_then(|slot| slot.block.take())
            .ok_or("Use the exact host from a blocked result")?;
        Ok(json!({"status":"cleared","host":host}))
    }

    #[cfg(test)]
    fn admit(&mut self, site: Site, tab: Option<TabId>, rates: Rates, now: Instant) -> Decision {
        self.admit_for(site, tab, rates, now, None)
    }

    fn admit_for(
        &mut self,
        site: Site,
        tab: Option<TabId>,
        rates: Rates,
        now: Instant,
        session: Option<&str>,
    ) -> Decision {
        if let Some(status) = self.blocked_for(&site, now, session) {
            return Decision::Stop(status);
        }
        if self.full_for(&site.host, now) {
            return Decision::Stop(paced_redirect(&site.host, Duration::from_secs(1)));
        }
        let slot = self.0.entry(site.host.clone()).or_default();
        if let Some((delay, flight)) = slot.busy(now) {
            return Decision::Wait(Wait {
                resume: None,
                host: site.host,
                budget: Duration::from_millis(rates.wait),
                delay,
                loading: flight.map(|f| {
                    let (tx, rx) = mpsc::channel();
                    let mut listeners = f.listeners.borrow_mut();
                    listeners.retain(|(until, _)| *until > now);
                    let deadline = f.started + MAX_LOAD;
                    listeners.push((
                        deadline.min(later(now, Duration::from_millis(rates.wait))),
                        tx,
                    ));
                    (deadline, rx)
                }),
            });
        }
        let interval = if site.sensitive {
            rates.sensitive
        } else {
            rates.ordinary
        };
        slot.next = Some(later(now, Duration::from_millis(interval)));
        let Some(tab) = tab else {
            return Decision::Allow;
        };
        let flight = Rc::new(Flight {
            document: Cell::new(site.document),
            site,
            started: now,
            phase: Cell::new(Phase::Pending),
            legacy: Default::default(),
            listeners: Default::default(),
        });
        slot.flight = Rc::downgrade(&flight);
        Decision::Load(tab, flight)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Pending,
    Loading,
    Committed,
    Checking,
}

enum Refusal {
    Redirect(String),
    /// This page only: a denied page, or a challenge while site pauses are off.
    Page(Value),
}

// Only an agent tab owns this object. CEF holds weak references, so closing
// or discarding a tab releases all reservations even if Chromium hangs.
pub(crate) struct Navigation {
    sites: Rc<RefCell<Sites>>,
    rates: Rates,
    session: Option<Box<str>>,
    flight: RefCell<Option<Rc<Flight>>>,
    refused: RefCell<Option<Refusal>>,
    manual: Cell<bool>,
    manual_starts: Cell<u64>,
}

impl Navigation {
    #[cfg(test)]
    pub(super) fn new(sites: &Rc<RefCell<Sites>>, cfg: &Config) -> Rc<Self> {
        Self::for_owner(sites, cfg, None)
    }
    pub(super) fn for_owner(
        sites: &Rc<RefCell<Sites>>,
        cfg: &Config,
        owner: Option<&mcp::agent::Identity>,
    ) -> Rc<Self> {
        Rc::new(Self {
            sites: sites.clone(),
            rates: cfg.into(),
            session: owner.map(|o| o.session.as_str().into()),
            flight: Default::default(),
            refused: Default::default(),
            manual: Cell::new(false),
            manual_starts: Cell::new(0),
        })
    }

    pub(super) fn reserve(&self, flight: Rc<Flight>) {
        self.manual.set(false);
        self.refused.take();
        self.flight.replace(Some(flight));
    }

    pub(super) fn takeover(&self) {
        self.manual.set(true);
        self.flight.take();
        self.refused.take();
    }

    fn current(&self) -> Option<Rc<Flight>> {
        let mut active = self.flight.borrow_mut();
        active.take_if(|f| f.started.elapsed() >= MAX_LOAD);
        active.clone()
    }

    pub(super) fn loading(&self) -> bool {
        self.current().is_some()
    }

    fn refusal(&self, now: Instant) -> Option<Value> {
        let mut refused = self.refused.borrow_mut();
        let host = match refused.as_ref()? {
            Refusal::Page(status) => return Some(status.clone()),
            Refusal::Redirect(host) => host,
        };
        // A cancelled redirect never commits. Consult the current destination
        // budget without reserving it or enrolling another waiter.
        let mut sites = self.sites.borrow_mut();
        if sites.full_for(host, now) {
            return Some(paced_redirect(host, Duration::from_secs(1)));
        }
        let status = sites.0.get(host).and_then(|slot| {
            slot.blocked(now, self.session.as_deref())
                .or_else(|| slot.busy(now).map(|(delay, _)| paced_redirect(host, delay)))
        });
        if status.is_none() {
            *refused = None;
        }
        status
    }

    // Synchronous main-frame admission, before the next request goes out.
    // Redirects share the same lifetime across every host in the chain.
    pub(crate) fn cancel_browse(&self, tab: TabId, url: &str, redirect: bool) -> bool {
        if self.manual.get() {
            // A Canvas touch keeps the editor alive. Invalidate waiters here,
            // before a slow link can commit and deliver SourceChanged.
            if url != mcp::agent::canvas::URL {
                self.manual_starts.set(self.manual_starts.get() + 1);
            }
            return false;
        }
        let Some(site) = Site::parse(url) else {
            if url != "about:blank" {
                self.flight.take();
            }
            // A provisional blank page can precede a reserved HTTP load, but
            // a new document must never inherit an old page's refusal.
            self.refused.take();
            return false;
        };
        let now = Instant::now();
        let mut sites = self.sites.borrow_mut();
        let previous = self.current();
        if let Some(f) = &previous {
            if !redirect && f.phase.get() == Phase::Pending && site.document == f.site.document {
                f.phase.set(Phase::Loading);
                return false;
            }
            if redirect && f.phase.get() == Phase::Loading && sites.owns(&site, f) {
                f.document.set(site.document);
                return false;
            }
        }
        let chain = previous.filter(|f| redirect && f.phase.get() == Phase::Loading);
        if chain.is_none() {
            self.flight.take();
        }
        let host = site.host.clone();
        let document = site.document;
        let status = match sites.admit_for(
            site,
            chain.is_none().then_some(tab),
            self.rates,
            now,
            self.session.as_deref(),
        ) {
            Decision::Allow => {
                let flight = chain.unwrap();
                flight.document.set(document);
                sites.0.get_mut(&host).unwrap().flight = Rc::downgrade(&flight);
                return false;
            }
            Decision::Load(_, flight) => {
                flight.phase.set(Phase::Loading);
                self.reserve(flight);
                return false;
            }
            Decision::Wait(wait) => paced_redirect(&host, wait.delay),
            Decision::Stop(status) => status,
        };
        if let Some(tx) = self.flight.take().and_then(|f| f.legacy.take()) {
            let _ = tx.send(Reply::Stop(status.clone()));
        }
        self.refused.replace(Some(Refusal::Redirect(host)));
        true
    }

    pub(crate) fn committed(&self) {
        if let Some(f) = self.current().filter(|f| f.phase.get() == Phase::Loading) {
            f.phase.set(Phase::Committed);
        }
    }

    pub(crate) fn completed(&self) -> Option<Instant> {
        let f = self.current()?;
        if f.phase.get() != Phase::Committed {
            return None;
        }
        f.phase.set(Phase::Checking);
        Some(f.started)
    }

    pub(crate) fn failed(&self, url: &str) {
        if let Some(site) = Site::parse(url) {
            self.flight
                .borrow_mut()
                .take_if(|f| f.document.get() == site.document);
        }
    }
}

impl Sites {
    fn owns(&self, site: &Site, f: &Rc<Flight>) -> bool {
        self.0
            .get(&site.host)
            .and_then(|s| s.flight.upgrade())
            .is_some_and(|active| Rc::ptr_eq(&active, f))
    }
}

impl Tab {
    pub(super) fn wait_token(&self) -> WaitToken {
        WaitToken {
            tab: self.id,
            generation: self.work.generation,
            manual_starts: self.work.navigation.as_ref().map(|n| n.manual_starts.get()),
        }
    }

    pub(super) fn agent_page(&self) -> bool {
        self.agent
            && self
                .work
                .navigation
                .as_ref()
                .map_or(!self.work.important, |n| !n.manual.get())
    }
}

impl App {
    pub(super) fn paced_call(&mut self, mut call: Call, mut answer: McpAnswer) {
        // Borrow the operation in place. A wait keeps both the authenticated
        // wrapper and the exact tab ID pinned by agent_request.
        let (owner, operation) = match &mut call {
            Call::As(who, inner) => (Some(&*who), inner.as_mut()),
            other => (None, other),
        };
        if let Err(error) = self.authorize_mcp_target(operation, owner) {
            let _ = answer.send(Err(error));
            return;
        }
        let session = owner.map(|who| who.session.clone()).or(match &*operation {
            Call::Agent(cmd) => Some(cmd.who.session.clone()),
            _ => None,
        });
        match self.agent_request(operation, session.as_deref()) {
            Decision::Allow => self.run_mcp_call(call, answer),
            Decision::Wait(wait) => {
                let _ = answer.sender.send(Reply::Wait(Box::new(call), wait));
            }
            Decision::Stop(status) => {
                let _ = answer.sender.send(Reply::Stop(status));
            }
            Decision::Load(id, flight) => {
                if legacy_navigation(&call) {
                    flight.legacy.set(Some(answer.sender.clone()));
                }
                // A caller can time out while Chromium keeps loading. Only the
                // navigation owns the reservation through its document check.
                // Existing views can call back synchronously during dispatch.
                // New tabs receive their initial reservation before CEF creation.
                let existing = self
                    .all_tabs()
                    .find(|t| t.id == id)
                    .and_then(|t| t.work.navigation.clone());
                if let Some(nav) = existing {
                    answer.navigation = Some((id, flight.started));
                    nav.reserve(flight);
                } else {
                    // Dropped below unless ensure_view starts a real load.
                    // A legacy read can report "try again" while its restore
                    // is underway. Creation failures drop the view's owner.
                    self.pending_load = Some((id, flight));
                }
                self.run_mcp_call(call, answer);
                self.pending_load = None;
            }
        }
    }

    fn agent_request(&mut self, call: &mut Call, session: Option<&str>) -> Decision {
        enum Request {
            Read,
            Load(String),
            Child(String),
            Reload,
            History(bool),
            Check,
            Scroll,
            Resume,
        }
        let now = Instant::now();
        let off = |id| session.is_some_and(|s| guardrails::is_off(s, id));
        let spacing = !off(SITE_SPACING);
        let expand = |input: &str| {
            url_input::to_url_with_bangs(input, &self.cfg.search_url, &self.cfg.bangs)
        };
        let mut rates = Rates::from(&self.cfg);
        if let Call::Agent(mcp::agent::Command {
            op:
                Op::Open {
                    queue_timeout_ms: Some(ms),
                    ..
                },
            ..
        }) = &*call
        {
            rates.wait = *ms;
        }
        let open = |sites: &mut Sites, url: &str| match expand(url).as_deref().and_then(Site::parse)
        {
            Some(site) if spacing => sites.admit_for(site, Some(self.next_id), rates, now, session),
            _ => Decision::Allow,
        };
        let generation = match &*call {
            Call::Agent(cmd) => cmd.generation,
            _ => None,
        };
        let (tab, request) = match call {
            Call::NewTab(new) => {
                return open(
                    &mut self.sites.borrow_mut(),
                    new.url.as_deref().unwrap_or_default(),
                )
            }
            Call::Navigate { tab, url } => {
                // Let dispatch report invalid input without reserving the
                // current document or replacing its in-flight navigation.
                let Some(url) = expand(url) else {
                    return Decision::Allow;
                };
                (tab, Request::Load(url))
            }
            Call::Back { tab } => (tab, Request::History(false)),
            Call::Forward { tab } => (tab, Request::History(true)),
            Call::Reload { tab, .. } => (tab, Request::Reload),
            Call::PageText { tab }
            | Call::PageHtml { tab }
            | Call::Screenshot { tab }
            | Call::ExecuteJs { tab, .. } => (tab, Request::Read),
            Call::Agent(cmd) => {
                let request = match &cmd.op {
                    Op::Open {
                        url, canvas: None, ..
                    } => return open(&mut self.sites.borrow_mut(), url),
                    Op::Begin(action) if mcp::agent::page_read(action) => Request::Read,
                    Op::Begin(action) if action == "go" => return Decision::Allow,
                    Op::Begin(_) => Request::Resume,
                    Op::BatchRead => Request::Read,
                    Op::PageIssue(reason, origin) => {
                        let Ok(idx) = self.mcp_tab_index(cmd.tab) else {
                            return Decision::Allow;
                        };
                        let t = &self.tabs[idx];
                        if t.agent_page() && cmd.generation == Some(t.work.generation) {
                            if let Some(site) =
                                Site::parse(&t.url).filter(|site| site.origin == *origin)
                            {
                                if *reason == "http_403" {
                                    return Decision::Stop(site.forbidden(t.id));
                                }
                                if off(CHALLENGE_PAGES) {
                                    return Decision::Allow;
                                }
                                if self.cfg.agent_cooldown_secs == 0 {
                                    return Decision::Stop(site.challenged(t.id, reason));
                                }
                                if !self.sites.borrow_mut().block(
                                    &site,
                                    reason,
                                    self.cfg.agent_cooldown_secs,
                                ) {
                                    return Decision::Stop(paced_redirect(
                                        &site.host,
                                        Duration::from_secs(1),
                                    ));
                                }
                            }
                        }
                        Request::Check
                    }
                    Op::CheckScroll => Request::Scroll,
                    Op::Status => Request::Check,
                    Op::HistoryEntry { url, .. } => Request::Load(url.clone()),
                    Op::OwnedNavigate(url) => {
                        // Visitor checks open about:blank first. Don't reserve
                        // their real destination if dispatch will reject them.
                        let Ok(idx) = self.mcp_tab_index(cmd.tab) else {
                            return Decision::Allow;
                        };
                        if !self.tabs[idx].work.untouched_and_owned_by(&cmd.who) {
                            return Decision::Allow;
                        }
                        Request::Load(url.clone())
                    }
                    Op::ChildNavigate(params) => {
                        Request::Child(params["url"].as_str().unwrap_or_default().into())
                    }
                    Op::Cdp(method, params) => match method.as_str() {
                        "Page.navigate" => {
                            Request::Load(params["url"].as_str().unwrap_or_default().into())
                        }
                        "Page.reload" => Request::Reload,
                        "Input.synthesizeScrollGesture" => Request::Scroll,
                        "Input.dispatchMouseEvent" if params["type"] == "mouseWheel" => {
                            Request::Scroll
                        }
                        _ => return Decision::Allow,
                    },
                    _ => return Decision::Allow,
                };
                (&mut cmd.tab, request)
            }
            _ => return Decision::Allow,
        };
        let Ok(idx) = self.mcp_tab_index(*tab) else {
            return Decision::Allow;
        };
        let t = &self.tabs[idx];
        // The operation handler will reject stale commands. Do not let one
        // reserve a slot or turn pacing back on for a manual page first.
        if generation.is_some_and(|g| g != t.work.generation) {
            return Decision::Allow;
        }
        let navigating = matches!(
            request,
            Request::Load(_) | Request::Child(_) | Request::Reload | Request::History(_)
        );
        if !t.agent || (!t.agent_page() && !navigating) {
            return Decision::Allow;
        }
        if !navigating {
            if let Some(stop) = t.work.navigation.as_ref().and_then(|n| n.refusal(now)) {
                return Decision::Stop(stop);
            }
        }
        // An omitted legacy ID must not follow focus to a personal tab while waiting.
        *tab = Some(t.id);
        let restore = t.view.is_none() && !t.creating && !t.loading;
        let destination = match request {
            Request::Load(ref url) | Request::Child(ref url) => Some(url.clone()),
            Request::History(forward) if !restore => {
                let Some(url) = t.view.as_ref().and_then(|v| v.history_destination(forward)) else {
                    return Decision::Allow;
                };
                Some(url)
            }
            _ => None,
        };
        let Some(site) = Site::parse(destination.as_deref().unwrap_or(&t.url)) else {
            return Decision::Allow;
        };
        if let Some(mut status) = self.sites.borrow().blocked_for(&site, now, session) {
            status["tab"] = json!(t.id);
            return Decision::Stop(status);
        }
        if matches!(request, Request::Scroll) && site.sensitive && !off(SENSITIVE_SCROLL) {
            return Decision::Stop(json!({"status":"scroll_refused","host":site.host,
                "message":"Automated scrolling is refused on this site by the sensitive_scroll guardrail. Switch it off with the guardrails tool if you need to scroll."}));
        }
        if matches!(request, Request::Check | Request::Scroll)
            || (matches!(request, Request::Resume) && !restore)
        {
            return Decision::Allow;
        }
        if !spacing {
            return Decision::Allow;
        }
        // Explicit child navigations spend the destination interval but have
        // no main-frame completion callback to release a reservation.
        let load = !matches!(request, Request::Child(_)) && (restore || navigating);
        let mut decision = self.sites.borrow_mut().admit_for(
            site,
            load.then_some(t.id),
            (&self.cfg).into(),
            now,
            session,
        );
        if let Decision::Wait(wait) = &mut decision {
            wait.resume = Some(t.wait_token());
        }
        decision
    }

    pub(super) fn popup_allowed(&mut self, opener: usize, url: &str) -> bool {
        if !self.tabs[opener].agent_page() || owner_switched_off(&self.tabs[opener], SITE_SPACING) {
            return true;
        }
        let Some(site) = Site::parse(url) else {
            return true;
        };
        let decision = self.sites.borrow_mut().admit_for(
            site,
            Some(self.next_id),
            (&self.cfg).into(),
            Instant::now(),
            self.tabs[opener]
                .work
                .owner
                .as_ref()
                .map(|o| o.session.as_str()),
        );
        let Decision::Load(id, flight) = decision else {
            return false;
        };
        self.pending_load = Some((id, flight));
        true
    }

    pub(super) fn check_agent_load(&mut self, idx: usize, started: Instant) {
        let tab = &self.tabs[idx];
        let Some(nav) = &tab.work.navigation else {
            return;
        };
        let Some(flight) = nav.current().filter(|f| f.started == started) else {
            return;
        };
        let Some(view) = tab.view.as_ref() else {
            return;
        };
        if view.loading()
            || !Site::parse(&tab.url).is_some_and(|site| self.sites.borrow().owns(&site, &flight))
        {
            nav.flight.take();
            return;
        }
        let status = view.http_status();
        if status == Some(429) {
            self.finish_agent_load(idx, started, Some("http_429"));
            return;
        }
        let id = tab.id;
        view.execute_script(mcp::agent::BLOCK_CHECK, move |result| {
            let reason = result
                .ok()
                .and_then(|v| serde_json::from_str::<String>(&v).ok())
                .as_deref()
                .and_then(mcp::agent::page_reason)
                .or((status == Some(403)).then_some("http_403"));
            post(Event::Engine(
                id,
                EngineEvent::AgentChecked(started, reason),
            ));
        });
    }

    pub(super) fn finish_agent_load(&mut self, idx: usize, started: Instant, reason: Option<&str>) {
        let tab = &self.tabs[idx];
        let Some(nav) = &tab.work.navigation else {
            return;
        };
        let Some(flight) = nav.flight.borrow_mut().take_if(|f| f.started == started) else {
            return;
        };
        let Some(reason) = reason.filter(|_| started.elapsed() < MAX_LOAD) else {
            return;
        };
        if reason != "http_403" && owner_switched_off(tab, CHALLENGE_PAGES) {
            return;
        }
        let mut sites = self.sites.borrow_mut();
        let Some(final_site) = Site::parse(&tab.url).filter(|site| sites.owns(site, &flight))
        else {
            return;
        };
        if reason == "http_403" || self.cfg.agent_cooldown_secs == 0 {
            let status = if reason == "http_403" {
                final_site.forbidden(tab.id)
            } else {
                final_site.challenged(tab.id, reason)
            };
            if let Some(tx) = flight.legacy.take() {
                let _ = tx.send(Reply::Stop(status.clone()));
            }
            nav.refused.replace(Some(Refusal::Page(status)));
        } else {
            sites.block(&final_site, reason, self.cfg.agent_cooldown_secs);
            sites.block(&flight.site, reason, self.cfg.agent_cooldown_secs);
            if let Some(tx) = flight.legacy.take() {
                if let Some(mut status) = sites.blocked(&flight.site, Instant::now()) {
                    status["tab"] = json!(tab.id);
                    let _ = tx.send(Reply::Stop(status));
                }
            }
        }
    }
}

pub(super) fn legacy_navigation(call: &Call) -> bool {
    let call = match call {
        Call::As(_, inner) => inner.as_ref(),
        other => other,
    };
    matches!(
        call,
        Call::NewTab(_)
            | Call::Navigate { .. }
            | Call::Back { .. }
            | Call::Forward { .. }
            | Call::Reload { .. }
    )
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
        for country in [
            "www.google.de",
            "google.co.uk",
            "www.google.com.br",
            "google.fr",
        ] {
            let search = site(&format!("https://{country}/search?q=private"));
            assert!(search.sensitive);
            assert_eq!(search.host, "google.com");
        }
        for safe in [
            "https://nottiktok.com/",
            "https://docs.google.com/",
            "https://docs.google.de/search",
            "https://google.co.uk.example/search",
            "https://www.google.de/maps",
            "https://youtube.com.example/",
        ] {
            assert!(!site(safe).sensitive);
        }
        assert!(Site::parse("file:///C:/test").is_none());
        assert!(Site::parse("data:text/html,test").is_none());
    }

    #[test]
    fn no_gap_by_default_but_live_loads_still_queue() {
        let rates = Rates::from(&Config::default());
        assert_eq!((rates.ordinary, rates.sensitive, rates.wait), (0, 0, 10000));
        let now = Instant::now();
        let mut sites = Sites::default();
        for url in ["https://example.org/", "https://youtube.com/"] {
            let Decision::Load(_, flight) = sites.admit(site(url), Some(1), rates, now) else {
                panic!()
            };
            let Decision::Wait(wait) =
                sites.admit(site(url), Some(2), Rates { wait: 0, ..rates }, now)
            else {
                panic!()
            };
            assert!(wait.budget.is_zero());
            drop(flight);
            assert!(matches!(
                sites.admit(site(url), Some(2), rates, now),
                Decision::Load(..)
            ));
        }
    }

    #[test]
    fn one_live_load_even_after_interval_and_no_shared_budget_across_hosts() {
        let mut sites = Sites::default();
        let cfg = Config {
            agent_sensitive_interval_ms: 3000,
            ..Config::default()
        };
        let now = Instant::now();
        let url = "https://www.youtube.com/";
        let Decision::Load(_, flight) = sites.admit(site(url), Some(1), (&cfg).into(), now) else {
            panic!()
        };
        let Decision::Wait(wait) =
            sites.admit(site("https://youtu.be/"), Some(2), (&cfg).into(), now)
        else {
            panic!()
        };
        assert_eq!(wait.delay, Duration::from_secs(3));
        assert!(matches!(
            sites.admit(site("https://other.example"), None, (&cfg).into(), now),
            Decision::Allow
        ));
        let later = now + Duration::from_secs(5);
        assert!(matches!(
            sites.admit(site(url), Some(2), (&cfg).into(), later),
            Decision::Wait(_)
        ));
        drop(flight);
        assert!(matches!(
            wait.loading.unwrap().1.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(matches!(
            sites.admit(site(url), None, (&cfg).into(), later),
            Decision::Allow
        ));
    }

    #[test]
    fn late_waiter_retries_at_the_reservation_deadline() {
        let mut sites = Sites::default();
        let rates = Rates::from(&Config::default());
        let url = "https://late.example/";
        let deadline = Instant::now();
        let Decision::Load(_, _flight) =
            sites.admit(site(url), Some(1), rates, deadline - MAX_LOAD)
        else {
            panic!()
        };
        let Decision::Wait(wait) = sites.admit(
            site(url),
            Some(2),
            rates,
            deadline - Duration::from_millis(1),
        ) else {
            panic!()
        };
        assert_eq!(wait.loading.as_ref().unwrap().0, deadline);
        wait.run().unwrap();
        assert!(mcp::pacing::take().stop.is_none());
        assert!(matches!(
            sites.admit(site(url), Some(2), rates, deadline),
            Decision::Load(..)
        ));
    }

    #[test]
    fn host_limit_preserves_protections_and_prunes_stalled_tabs_on_expiry() {
        let mut sites = Sites::default();
        let rates = Rates::from(&Config::default());
        let now = Instant::now();
        let paused = site("https://paused.example/");
        assert!(sites.block(&paused, "verification", 900));
        let mut tabs = Vec::new();
        for i in 1..MAX_SITES {
            let url = format!("https://{i}.example/");
            let Decision::Load(_, flight) = sites.admit(site(&url), Some(i as TabId), rates, now)
            else {
                panic!()
            };
            tabs.push(flight);
        }
        let new = "https://new.example/";
        assert!(!sites.block(&site(new), "verification", 900));
        assert!(
            matches!(sites.admit(site(new), Some(7), rates, now), Decision::Stop(v) if v["status"] == "paced")
        );
        assert_eq!(sites.0.len(), MAX_SITES);
        assert!(matches!(
            sites.admit(site("https://1.example/"), None, rates, now),
            Decision::Wait(_)
        ));
        assert!(matches!(
            sites.admit(site(new), None, rates, now + MAX_LOAD),
            Decision::Allow
        ));
        assert_eq!(sites.0.len(), 2);
        assert!(sites.blocked(&paused, now + MAX_LOAD).is_some());
        drop(tabs);
    }

    #[test]
    fn stalled_renderer_expires_without_a_timer_or_a_late_block() {
        let cfg = Config::default();
        let sites = Rc::new(RefCell::new(Sites::default()));
        let nav = Navigation::new(&sites, &cfg);
        let url = "https://stalled.example/";
        let now = Instant::now();
        let Decision::Load(_, flight) =
            sites
                .borrow_mut()
                .admit(site(url), Some(1), (&cfg).into(), now - MAX_LOAD)
        else {
            panic!()
        };
        nav.reserve(flight);
        assert!(matches!(
            sites
                .borrow_mut()
                .admit(site(url), Some(2), (&cfg).into(), now),
            Decision::Load(..)
        ));
        assert!(!nav.loading());
        assert_eq!(nav.completed(), None);
    }

    #[test]
    fn navigation_tokens_do_not_survive_user_input_or_a_replacement_document() {
        let cfg = Config::default();
        let sites = Rc::new(RefCell::new(Sites::default()));
        let nav = Navigation::new(&sites, &cfg);
        assert!(!nav.cancel_browse(1, "https://first.example/", false));
        nav.committed();
        let token = nav.completed().unwrap();
        assert!(!nav.cancel_browse(1, "https://second.example/", false));
        assert_ne!(nav.current().unwrap().started, token);
        nav.takeover();
        sites
            .borrow_mut()
            .block(&site("https://tim.example"), "verification", 900);
        assert!(!nav.cancel_browse(1, "https://tim.example/", false));
        nav.committed();
        assert_eq!(nav.completed(), None);
        assert!(!nav.loading());
        assert!(sites
            .borrow()
            .0
            .values()
            .all(|slot| slot.flight.strong_count() == 0));
    }

    #[test]
    fn cancellation_and_renderer_loss_release_every_redirect_host() {
        let cfg = Config::default();
        for crash in [false, true] {
            let sites = Rc::new(RefCell::new(Sites::default()));
            let nav = Navigation::new(&sites, &cfg);
            assert!(!nav.cancel_browse(1, "https://first.example/", false));
            assert!(!nav.cancel_browse(1, "https://second.example/new", true));
            nav.failed("https://second.example/old");
            assert!(nav.loading());
            assert_eq!(sites.borrow().0.len(), 2);
            if crash {
                let mut tab = Tab::new(1, String::new(), String::new());
                tab.work.navigation = Some(nav);
                tab.drop_view();
            } else {
                nav.failed("https://second.example/new");
                assert!(!nav.loading());
            }
            assert!(sites
                .borrow()
                .0
                .values()
                .all(|slot| slot.flight.strong_count() == 0));
        }
    }

    #[test]
    fn without_a_cooldown_a_challenge_refuses_only_its_page() {
        let mut sites = Sites::default();
        let cfg = Config::default();
        assert_eq!(cfg.agent_cooldown_secs, 0);
        let page = site("https://example.org/sorry?continue=private");
        assert!(sites.block(&page, "verification", cfg.agent_cooldown_secs));
        assert!(sites.0.is_empty());
        let status = page.challenged(4, "verification");
        assert_eq!(status["status"], "challenge");
        let says = |reason, words| {
            page.challenged(4, reason)["message"]
                .as_str()
                .is_some_and(|m| m.contains(words))
        };
        assert!(says("verification", "prove a person"));
        assert!(says("unusual_traffic", "prove a person"));
        assert!(says("consent", "cookie consent"));
        assert!(says("http_429", "HTTP 429"));
        assert_eq!(
            (status["url"].as_str(), status["tab"].as_u64()),
            (Some("https://example.org"), Some(4))
        );
        assert!(!status.to_string().contains("private"));
        assert!(matches!(
            sites.admit(
                site("https://example.org/other"),
                Some(5),
                (&cfg).into(),
                Instant::now()
            ),
            Decision::Load(..)
        ));
    }

    #[test]
    fn blank_document_does_not_inherit_the_previous_pages_forbidden_result() {
        let sites = Rc::new(RefCell::new(Sites::default()));
        let nav = Navigation::new(&sites, &Config::default());
        let denied = site("https://example.org/private?key=secret");
        nav.refused
            .replace(Some(Refusal::Page(denied.forbidden(1))));
        let status = nav.refusal(Instant::now()).unwrap();
        assert_eq!(status["status"], "forbidden");
        assert_eq!(status["url"], "https://example.org");
        assert!(!nav.cancel_browse(1, "about:blank", false));
        assert!(nav.refusal(Instant::now()).is_none());
    }

    #[test]
    fn refused_redirects_follow_live_destination_limits_without_extending_them() {
        let cfg = Config {
            agent_interval_ms: 1000,
            ..Config::default()
        };
        let sites = Rc::new(RefCell::new(Sites::default()));
        let nav = Navigation::new(&sites, &cfg);
        let url = "https://destination.example/private?token=secret";
        let now = Instant::now();
        let Decision::Load(_, flight) =
            sites
                .borrow_mut()
                .admit(site(url), Some(2), (&cfg).into(), now)
        else {
            panic!()
        };
        assert!(!nav.cancel_browse(1, "https://source.example", false));
        assert!(nav.cancel_browse(1, url, true));
        let later = now + Duration::from_secs(5);
        assert_eq!(nav.refusal(later).unwrap()["status"], "paced");
        drop(flight);
        assert_eq!(nav.refusal(now).unwrap()["status"], "paced");
        assert!(nav.refusal(later).is_none());
        assert!(nav.refused.borrow().is_none());

        for clear in [true, false] {
            sites.borrow_mut().block(&site(url), "verification", 900);
            assert!(nav.cancel_browse(1, url, true));
            let status = nav.refusal(Instant::now()).unwrap();
            assert_eq!(status["status"], "blocked");
            assert!(!status.to_string().contains("secret"));
            if clear {
                sites.borrow_mut().clear("destination.example").unwrap();
            }
            let elapsed = Duration::from_secs(if clear { 5 } else { 901 });
            assert!(nav.refusal(Instant::now() + elapsed).is_none());
            assert!(nav.refused.borrow().is_none());
        }
    }

    #[test]
    fn exemptions_apply_to_one_pause_and_follow_session_through_redirects() {
        let sites = Rc::new(RefCell::new(Sites::default()));
        let cfg = Config::default();
        let owner = mcp::agent::Identity::new("one", "agent", "");
        let nav = Navigation::for_owner(&sites, &cfg, Some(&owner));
        let url = "https://blocked.test/page";
        assert!(sites.borrow_mut().block(&site(url), "verification", 120));
        assert!(nav.cancel_browse(1, url, false));
        sites
            .borrow_mut()
            .exempt("blocked.test", vec!["one".into(), "another".into()])
            .unwrap();
        assert!(nav.refusal(Instant::now()).is_none());
        assert!(!nav.cancel_browse(1, "https://other.test/", false));
        assert!(!nav.cancel_browse(1, url, true));
        assert!(sites
            .borrow()
            .blocked_for(&site(url), Instant::now(), Some("two"))
            .is_some());
        assert!(sites
            .borrow()
            .blocked_for(&site(url), Instant::now(), Some("another"))
            .is_none());
        assert!(sites.borrow_mut().block(&site(url), "verification", 120));
        assert!(sites
            .borrow()
            .blocked_for(&site(url), Instant::now(), Some("one"))
            .is_some());
        sites.borrow_mut().clear("blocked.test").unwrap();
        assert!(sites.borrow().blocked(&site(url), Instant::now()).is_none());
    }

    #[test]
    fn block_wins_over_waiters_and_clearing_does_not_reset_interval() {
        let mut sites = Sites::default();
        let cfg = Config {
            agent_interval_ms: 1000,
            ..Config::default()
        };
        let url = "https://example.org/secret?key=private";
        let now = Instant::now();
        sites.admit(site(url), None, (&cfg).into(), now);
        sites.block(&site(url), "verification", 900);
        let Decision::Stop(result) = sites.admit(site(url), Some(2), (&cfg).into(), now) else {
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
            sites.admit(site(url), Some(2), (&cfg).into(), now),
            Decision::Wait(_)
        ));
    }
}
