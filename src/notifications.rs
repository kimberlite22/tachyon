//! Site notifications: Gmail, Discord or a calendar telling the user something while its tab is open.
//!
//! Chromium's own notifications stay off (`--disable-notifications` in `config.rs`). They would
//! show through Chrome's Windows setup, which Tachyon cannot point at its tabs, and Chromium's
//! push messages go through Google's servers. Instead [`page_script`] gives every page the
//! Notification API and hands what the page asks for and shows to Tachyon: Tachyon asks the user once
//! per site, remembers the answer here, and shows a Windows notification ([`toast`]). A site that
//! tries to subscribe to push messages is refused with the reason, and the user sees it.
//!
//! Nothing here runs until a page uses the API, and toasts start with the first one shown.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub mod toast;

/// The user's answer for one site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Block,
}

impl Decision {
    /// As `Notification.permission` says it.
    fn page_state(self) -> &'static str {
        match self {
            Decision::Allow => "granted",
            Decision::Block => "denied",
        }
    }
}

/// The answers by origin (`https://mail.google.com`), kept in `notifications.json`, or only in
/// memory for private tabs.
#[derive(Debug, Default)]
pub struct Decisions {
    sites: BTreeMap<String, Decision>,
    path: Option<PathBuf>,
    dirty: bool,
}

impl Decisions {
    pub fn load(path: &Path) -> Self {
        let sites = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, Decision>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(origin, _)| origin_of(origin).as_deref() == Some(origin.as_str()))
            .collect();
        Self {
            sites,
            path: Some(path.to_path_buf()),
            dirty: false,
        }
    }

    /// For private tabs: forgotten when Tachyon closes.
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn get(&self, origin: &str) -> Option<Decision> {
        self.sites.get(origin).copied()
    }

    pub fn allows(&self, origin: &str) -> bool {
        self.get(origin) == Some(Decision::Allow)
    }

    pub fn any_allowed(&self) -> bool {
        self.sites.values().any(|d| *d == Decision::Allow)
    }

    /// Records `decision` for `origin`; `None` forgets it, so the site asks again. True when this
    /// changed anything.
    pub fn set(&mut self, origin: &str, decision: Option<Decision>) -> bool {
        let changed = match decision {
            Some(d) => self.sites.insert(origin.to_string(), d) != Some(d),
            None => self.sites.remove(origin).is_some(),
        };
        self.dirty |= changed;
        changed
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Decision)> {
        self.sites.iter().map(|(origin, d)| (origin.as_str(), *d))
    }

    pub fn save_if_dirty(&mut self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(&self.sites).map_err(std::io::Error::other)?;
        crate::paths::write_atomic(path, &bytes)?;
        self.dirty = false;
        Ok(())
    }

    /// Every answer so far, as page processes take them ([`page_script`] reads it): one
    /// `origin=a` (allow) or `origin=b` (block) per site, separated by commas, which no origin
    /// contains.
    pub fn answers(&self) -> String {
        let mut out = String::new();
        for (origin, decision) in &self.sites {
            if !out.is_empty() {
                out.push(',');
            }
            out.push_str(origin);
            out.push_str(match decision {
                Decision::Allow => "=a",
                Decision::Block => "=b",
            });
        }
        out
    }
}

/// How long [`Decisions::answers`] may be to go on a page process's command line, which
/// Windows caps at 32,767 characters with Chromium's own switches: past this a new page sees
/// its site as not yet answered, until it asks and Tachyon answers from what the user chose.
pub const LAUNCH_ANSWERS_LIMIT: usize = 16 * 1024;

/// The page script for pages that already know `answers` ([`Decisions::answers`]): a page reads
/// its own permission before any of its scripts run. The answers stay inside the script's
/// closure, out of the pages' reach.
pub fn page_script(answers: &str) -> String {
    let states: BTreeMap<&str, &str> = answers
        .split(',')
        .filter_map(|entry| {
            let (origin, answer) = entry.rsplit_once('=')?;
            let decision = match answer {
                "a" => Decision::Allow,
                "b" => Decision::Block,
                _ => return None,
            };
            (origin_of(origin).as_deref() == Some(origin))
                .then_some((origin, decision.page_state()))
        })
        .collect();
    PAGE_SCRIPT.replace(
        "__DECISIONS__",
        &serde_json::to_string(&states).unwrap_or_else(|_| "{}".into()),
    )
}

/// What `location.origin` says for `url`, for the pages that can notify: http and https only.
pub fn origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

/// How the user sees a site: its host, with the port when it has one.
pub fn site_label(origin: &str) -> &str {
    origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(origin)
}

/// A notification a page asked to show.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Shown {
    /// The page's own number for it.
    pub id: u64,
    pub title: String,
    pub body: String,
    /// A newer notification with the same tag replaces the older one.
    pub tag: String,
    pub silent: bool,
    /// Stays on screen until the user acts on it (`requireInteraction`).
    pub sticky: bool,
}

/// What the page script sent.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// `Notification.requestPermission()`: the page waits for the user's answer.
    Ask,
    Show(Shown),
    /// The page closed its notification.
    Close(u64),
    /// The page tried to subscribe to push messages.
    Push,
}

/// Reads a message from the page script: the origin the page says it is on, and what it wants.
/// The caller checks that origin against the tab's.
pub fn parse_call(payload: &str) -> Option<(String, Call)> {
    #[derive(Deserialize)]
    struct Message {
        t: String,
        origin: String,
        #[serde(flatten)]
        rest: Value,
    }
    let message: Message = serde_json::from_str(payload).ok()?;
    let call = match message.t.as_str() {
        "ask" => Call::Ask,
        "show" => {
            let mut shown: Shown = serde_json::from_value(message.rest).ok()?;
            shown.title = clip(&shown.title, 200);
            shown.body = clip(&shown.body, 1000);
            shown.tag = clip(&shown.tag, 200);
            Call::Show(shown)
        }
        "close" => Call::Close(message.rest["id"].as_u64()?),
        "push" => Call::Push,
        _ => return None,
    };
    Some((message.origin, call))
}

fn clip(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The page script call that tells a page about its notification `id`: "show", "error",
/// "click" or "close".
pub fn event_script(kind: &str, id: u64) -> String {
    format!("window.__tachyonNotifyEvent?.({},{id})", json!(kind))
}

/// The page script call that gives a page its permission: "granted", "denied" or "default".
pub fn state_script(decision: Option<Decision>) -> String {
    let state = decision.map_or("default", Decision::page_state);
    format!("window.__tachyonNotifyEvent?.('state',{})", json!(state))
}

/// How a notification an agent's tab showed appears in the agent's tool results.
pub fn agent_record(origin: &str, shown: &Shown, unix_ms: u64) -> Value {
    json!({
        "site": site_label(origin), "title": shown.title, "body": shown.body,
        "unix_ms": unix_ms,
    })
}

/// Gives pages `Notification`, `ServiceWorkerRegistration.showNotification`, push messages that
/// refuse with the reason, and the permission in `navigator.permissions`. Pages send through the
/// `__tachyonNotify` binding and hear back through `__tachyonNotifyEvent`, on the page's top
/// frame. Frames of the page's own origin share its notifications; other frames are refused,
/// as Chrome refuses them.
const PAGE_SCRIPT: &str = r#"(() => {
  if (Object.getOwnPropertyDescriptor(window, '__tachyonNotifyEvent')) return;
  const decided = __DECISIONS__;
  const origin = location.origin;
  const hide = (target, name, value) =>
    Object.defineProperty(target, name, {value, configurable: true, writable: true});
  // Blink adds what only secure pages have, service workers among it, after this script runs and
  // before the page's own scripts: what needs it waits for it.
  const withWorkers = install => {
    let done = false;
    const run = () => {
      if (done || !window.ServiceWorkerRegistration) return;
      done = true;
      install(window.ServiceWorkerRegistration);
    };
    run();
    if (!done && isSecureContext) {
      queueMicrotask(run);
      setTimeout(run, 0);
    }
  };
  let top = null;
  try {
    if (window.top !== window && window.top.location.origin === origin) top = window.top;
  } catch {}
  if (top && Object.getOwnPropertyDescriptor(top, '__tachyonNotifyEvent')) {
    hide(window, 'Notification', top.Notification);
    if (isSecureContext && !window.PushManager && top.PushManager) hide(window, 'PushManager', top.PushManager);
    withWorkers(Registration => {
      const from = top.ServiceWorkerRegistration && top.ServiceWorkerRegistration.prototype;
      if (!from) return;
      for (const name of ['showNotification', 'getNotifications']) hide(Registration.prototype, name, from[name]);
      const push = Object.getOwnPropertyDescriptor(from, 'pushManager');
      if (push && !('pushManager' in Registration.prototype)) Object.defineProperty(Registration.prototype, 'pushManager', push);
    });
    return;
  }
  const main = window === window.top && isSecureContext && /^https?:$/.test(location.protocol);
  let state = main ? decided[origin] || 'default' : 'denied';
  const queue = [];
  let tries = 0;
  const flush = () => {
    const binding = window.__tachyonNotify;
    if (typeof binding !== 'function') {
      if (tries++ < 50) setTimeout(flush, 100);
      return;
    }
    tries = 0;
    while (queue.length) binding(queue.shift());
  };
  const send = message => {
    if (!main) return;
    queue.push(JSON.stringify({...message, origin}));
    if (queue.length === 1) flush();
  };
  const waiting = [];
  const statuses = new Set();
  const settle = next => {
    const changed = next !== state;
    state = next;
    for (const resolve of waiting.splice(0)) resolve(state);
    if (!changed) return;
    for (const ref of statuses) {
      const status = ref.deref();
      if (status) status.dispatchEvent(new Event('change'));
      else statuses.delete(ref);
    }
  };
  const ask = () => new Promise(resolve => {
    if (state !== 'default' || !main) return resolve(state);
    waiting.push(resolve);
    if (waiting.length === 1) send({t: 'ask'});
  });
  const info = new WeakMap();
  const shown = new Map();
  const types = ['click', 'show', 'error', 'close'];
  let next = 0;
  const fire = (target, type) => {
    if (type === 'close' || type === 'error') shown.delete(info.get(target).id);
    target.dispatchEvent(new Event(type, {cancelable: type === 'click'}));
  };
  const text = value => value === undefined || value === null ? '' : String(value);
  const link = value => {
    try { return value ? new URL(value, location.href).href : ''; } catch { return ''; }
  };
  class Notification extends EventTarget {
    constructor(title, options) {
      if (!new.target) throw new TypeError("Failed to construct 'Notification': Please use the 'new' operator.");
      if (!arguments.length) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
      super();
      options = options || {};
      const data = {
        id: 0, title: text(title), dir: options.dir || 'auto', lang: text(options.lang),
        body: text(options.body), tag: text(options.tag), icon: link(options.icon),
        image: link(options.image), badge: link(options.badge),
        timestamp: options.timestamp ?? Date.now(), renotify: !!options.renotify,
        silent: options.silent ?? null, requireInteraction: !!options.requireInteraction,
        data: options.data ?? null, actions: [], vibrate: [], handlers: {},
      };
      info.set(this, data);
      for (const type of types) {
        this.addEventListener(type, event => {
          const handler = data.handlers[type];
          if (typeof handler === 'function' && handler.call(this, event) === false) event.preventDefault();
        });
      }
      if (state !== 'granted') {
        setTimeout(() => fire(this, 'error'));
        return;
      }
      data.id = ++next;
      if (data.tag) {
        for (const [id, other] of shown) if (info.get(other).tag === data.tag) shown.delete(id);
      }
      shown.set(data.id, this);
      send({t: 'show', id: data.id, title: data.title, body: data.body, tag: data.tag,
            silent: !!data.silent, sticky: data.requireInteraction});
    }
    close() {
      const id = info.get(this).id;
      if (!shown.delete(id)) return;
      send({t: 'close', id});
      setTimeout(() => this.dispatchEvent(new Event('close')));
    }
    static get permission() { return state; }
    static get maxActions() { return 0; }
    static requestPermission(callback) {
      const answer = ask();
      if (typeof callback === 'function') answer.then(callback);
      return answer;
    }
  }
  for (const key of ['title', 'dir', 'lang', 'body', 'tag', 'icon', 'image', 'badge', 'timestamp',
                     'renotify', 'silent', 'requireInteraction', 'data', 'actions', 'vibrate']) {
    Object.defineProperty(Notification.prototype, key, {
      configurable: true, enumerable: true, get() { return info.get(this)?.[key]; },
    });
  }
  for (const type of types) {
    Object.defineProperty(Notification.prototype, 'on' + type, {
      configurable: true, enumerable: true,
      get() { return info.get(this)?.handlers[type] ?? null; },
      set(handler) { const data = info.get(this); if (data) data.handlers[type] = typeof handler === 'function' ? handler : null; },
    });
  }
  Object.defineProperty(Notification.prototype, Symbol.toStringTag, {value: 'Notification', configurable: true});
  hide(window, 'Notification', Notification);
  // Chromium's own push messages are off, so pages find this one instead.
  class PushManager {
    static get supportedContentEncodings() { return ['aes128gcm']; }
    subscribe() {
      send({t: 'push'});
      return Promise.reject(new DOMException(
        "Registration failed - Tachyon turns off push messages because they go through Google's servers. Notifications from open tabs still work.",
        'AbortError'));
    }
    getSubscription() { return Promise.resolve(null); }
    permissionState() { return Promise.resolve(state === 'default' ? 'prompt' : state); }
  }
  if (isSecureContext && !window.PushManager) hide(window, 'PushManager', PushManager);
  withWorkers(Registration => {
    const persistent = [];
    hide(Registration.prototype, 'showNotification', function showNotification(title, options) {
      if (state !== 'granted') return Promise.reject(new TypeError('No notification permission has been granted for this origin.'));
      persistent.push(new Notification(title, options));
      if (persistent.length > 50) persistent.shift();
      return Promise.resolve();
    });
    hide(Registration.prototype, 'getNotifications', function getNotifications(filter) {
      const tag = filter && filter.tag;
      return Promise.resolve(persistent.filter(n => shown.has(info.get(n).id) && (!tag || n.tag === tag)));
    });
    if (!('pushManager' in Registration.prototype) && window.PushManager === PushManager) {
      const managers = new WeakMap();
      Object.defineProperty(Registration.prototype, 'pushManager', {
        configurable: true, enumerable: true,
        get() {
          let manager = managers.get(this);
          if (!manager) managers.set(this, manager = new PushManager());
          return manager;
        },
      });
    }
  });
  const permissions = window.Permissions && Permissions.prototype.query;
  if (permissions) {
    hide(Permissions.prototype, 'query', function query(descriptor) {
      const name = descriptor && descriptor.name;
      if (name !== 'notifications' && !(name === 'push' && descriptor.userVisibleOnly)) {
        return permissions.apply(this, arguments);
      }
      return permissions.call(this, {name: 'notifications'}).then(status => {
        Object.defineProperty(status, 'state', {configurable: true, get: () => state === 'default' ? 'prompt' : state});
        statuses.add(new WeakRef(status));
        return status;
      });
    });
  }
  Object.defineProperty(window, '__tachyonNotifyEvent', {
    configurable: false, enumerable: false, writable: false,
    value: (kind, value) => {
      if (kind === 'state') return settle(value);
      const target = shown.get(value);
      if (target) fire(target, kind);
    },
  });
})();"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_what_pages_see_and_only_for_the_web() {
        assert_eq!(
            origin_of("https://mail.google.com/mail/u/0/#inbox").as_deref(),
            Some("https://mail.google.com")
        );
        assert_eq!(
            origin_of("http://127.0.0.1:8080/chat?x=1").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            origin_of("https://Bücher.example:443/").as_deref(),
            Some("https://xn--bcher-kva.example")
        );
        for url in [
            "file:///C:/a.html",
            "about:blank",
            "tachyon://settings",
            "data:,x",
            "",
        ] {
            assert_eq!(origin_of(url), None, "{url}");
        }
        assert_eq!(site_label("https://mail.google.com"), "mail.google.com");
        assert_eq!(site_label("http://127.0.0.1:8080"), "127.0.0.1:8080");
    }

    #[test]
    fn answers_are_remembered_per_site_and_forgotten_on_remove() {
        let dir = std::env::temp_dir().join(format!("tachyon-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notifications.json");
        let mut decisions = Decisions::load(&path);
        assert!(!decisions.any_allowed());
        assert!(decisions.set("https://mail.google.com", Some(Decision::Allow)));
        assert!(!decisions.set("https://mail.google.com", Some(Decision::Allow)));
        decisions.set("https://ads.example", Some(Decision::Block));
        decisions.save_if_dirty().unwrap();

        let mut loaded = Decisions::load(&path);
        assert!(loaded.allows("https://mail.google.com"));
        assert_eq!(loaded.get("https://ads.example"), Some(Decision::Block));
        assert!(!loaded.allows("https://ads.example") && loaded.any_allowed());
        assert!(loaded.set("https://mail.google.com", None));
        assert!(!loaded.any_allowed());
        loaded.save_if_dirty().unwrap();
        assert_eq!(
            Decisions::load(&path).iter().collect::<Vec<_>>(),
            [("https://ads.example", Decision::Block)]
        );

        // A hand-edited file keeps only origins a page could have.
        std::fs::write(
            &path,
            r#"{"https://ok.example":"allow","mail.google.com":"allow","https://x.example/path":"block"}"#,
        )
        .unwrap();
        assert_eq!(
            Decisions::load(&path).iter().collect::<Vec<_>>(),
            [("https://ok.example", Decision::Allow)]
        );

        // Private answers never reach a file.
        let mut private = Decisions::in_memory();
        private.set("https://mail.google.com", Some(Decision::Allow));
        private.save_if_dirty().unwrap();
        assert!(private.allows("https://mail.google.com"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_page_script_carries_each_sites_answer() {
        let mut decisions = Decisions::in_memory();
        let empty = page_script(&decisions.answers());
        assert!(empty.contains("const decided = {};"), "{}", &empty[..200]);
        decisions.set("https://mail.google.com", Some(Decision::Allow));
        decisions.set("https://x.example", Some(Decision::Block));
        decisions.set("http://[::1]:8080", Some(Decision::Allow));
        let answers = decisions.answers();
        assert_eq!(
            answers,
            "http://[::1]:8080=a,https://mail.google.com=a,https://x.example=b"
        );
        let script = page_script(&answers);
        assert!(script.contains(
            r#"const decided = {"http://[::1]:8080":"granted","https://mail.google.com":"granted","https://x.example":"denied"};"#
        ));
        assert!(!script.contains("__DECISIONS__"));
        // What is not an answer never reaches a page, and what is goes in as JSON.
        let odd = page_script(
            r#"https://a.example=a,javascript:alert(1)=a,https://b.example/x=a,=b,https://c.example=x,https://d.example"=b"#,
        );
        assert!(
            odd.contains(
                r#"const decided = {"https://a.example":"granted","https://d.example\"":"denied"};"#
            ),
            "{}",
            &odd[..200]
        );
        // Small: it runs in every page.
        assert!(script.len() < 9 * 1024, "{} bytes", script.len());
    }

    #[test]
    fn page_calls_are_read_and_clipped() {
        let (origin, call) =
            parse_call(r#"{"t":"ask","origin":"https://mail.google.com"}"#).unwrap();
        assert_eq!(
            (origin.as_str(), call),
            ("https://mail.google.com", Call::Ask)
        );
        let long = "x".repeat(5000);
        let payload = json!({"t":"show","origin":"https://a.example","id":3,"title":"New mail",
            "body":long,"tag":"inbox","silent":true,"sticky":false})
        .to_string();
        let Some((_, Call::Show(shown))) = parse_call(&payload) else {
            panic!("a show call");
        };
        assert_eq!((shown.id, shown.title.as_str()), (3, "New mail"));
        assert_eq!(shown.body.chars().count(), 1001);
        assert!(shown.body.ends_with('…') && shown.silent && !shown.sticky);
        assert_eq!(
            parse_call(r#"{"t":"close","origin":"https://a.example","id":3}"#).map(|c| c.1),
            Some(Call::Close(3))
        );
        assert_eq!(
            parse_call(r#"{"t":"push","origin":"https://a.example"}"#).map(|c| c.1),
            Some(Call::Push)
        );
        for bad in [
            "",
            "{}",
            r#"{"t":"close","origin":"x"}"#,
            r#"{"t":"other","origin":"x"}"#,
        ] {
            assert_eq!(parse_call(bad), None, "{bad}");
        }
    }

    #[test]
    fn pages_hear_back_through_one_function() {
        assert_eq!(
            event_script("click", 7),
            r#"window.__tachyonNotifyEvent?.("click",7)"#
        );
        assert_eq!(
            state_script(Some(Decision::Allow)),
            r#"window.__tachyonNotifyEvent?.('state',"granted")"#
        );
        assert_eq!(
            state_script(None),
            r#"window.__tachyonNotifyEvent?.('state',"default")"#
        );
    }
}
