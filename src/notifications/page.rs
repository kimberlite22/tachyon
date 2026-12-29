//! The part of site notifications that runs in page processes. On macOS those are a separate small
//! program (`mac_helper.rs`), which compiles this file as well: it uses nothing else of Tachyon.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The user's answer for one site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Block,
}

impl Decision {
    /// As `Notification.permission` says it.
    pub(super) fn page_state(self) -> &'static str {
        match self {
            Decision::Allow => "granted",
            Decision::Block => "denied",
        }
    }
}

/// The page script for pages that already know `answers` (`Decisions::answers`): a page reads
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
