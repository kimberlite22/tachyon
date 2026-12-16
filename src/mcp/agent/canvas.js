function mount(url, toolbar, colors) {
  if (location.href !== url || window.__tachyonCanvas) return;

  // This policy is inherited by srcdoc. Keep it on exported copies too.
  const policy = document.createElement('meta');
  policy.httpEquiv = 'Content-Security-Policy';
  policy.content = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; " +
    "img-src data: blob:; font-src data:; media-src data: blob:; frame-src about:; base-uri 'none'; form-action 'none'";
  document.head.append(policy);
  document.body.innerHTML = toolbar;
  for (const [key, value] of Object.entries(colors)) document.documentElement.style.setProperty('--' + key, value);
  const el = id => document.getElementById(id);
  const frame = document.querySelector('iframe');
  const pause = el('pause'), save = el('save');
  let {shown, pending, paused = false, revision = 0, cursor = 0, events = []} = history.state || {};
  let port, busy = false, problem = '';
  const listeners = new Set();

  // Runs inside an opaque-origin, scripts-only sandbox. Only explicitly marked
  // controls send feedback. Never report arbitrary typing or form contents.
  function content(replay, live) {
    function apply(patch) {
      const changes = Object.entries(patch).map(([id, html]) => {
        const node = document.getElementById(id);
        if (!node) throw Error('Missing canvas element #' + id);
        return [node, html];
      });
      for (const [node] of changes) {
        if (changes.some(([other]) => other !== node && other.contains(node))) {
          throw Error('Use separate, non-nested patch targets');
        }
      }
      for (const [node, html] of changes) node.innerHTML = html;
    }
    const channel = live && new MessageChannel();
    if (live) {
      channel.port1.onmessage = ({data}) => {
        try {
          apply(data);
          channel.port1.postMessage({applied: true});
        } catch (e) {
          channel.port1.postMessage({error: e.message});
        }
      };
      function send(e) {
        if (!e.isTrusted) return;
        const node = e.target.closest('[data-send]');
        if (!node || !node.dataset.send) return;
        const choice = node.matches('select,input[type=range],input[type=checkbox],input[type=radio]');
        if (choice !== (e.type === 'change')) return;
        if (!choice && !node.matches('button,[role=button]')) return;
        const value = node.type === 'checkbox' ? node.checked :
          (node.value || (choice ? '' : node.textContent.trim())).slice(0, 512);
        channel.port1.postMessage({name: node.dataset.send.slice(0, 100), value});
      }
      addEventListener('click', send, true);
      addEventListener('change', send, true);
    }
    addEventListener('DOMContentLoaded', () => {
      try {
        apply(replay);
        if (live) parent.postMessage('canvas-ready', '*', [channel.port2]);
      } catch (e) {
        if (live) parent.postMessage({error: e.message}, '*');
        else throw e;
      }
    }, {once: true});
  }

  function source(doc, live) {
    // The agent document is only ever parsed inside the sandbox. Never splice
    // untrusted text into the host page, even in the downloaded HTML.
    const replay = JSON.stringify(JSON.stringify(doc.patch)).replaceAll('<', '\\u003c');
    return '<!doctype html><meta charset="utf-8"><script>(' + content + ')(JSON.parse(' +
      replay + '),' + live + ')</script>' + doc.html;
  }

  function render() {
    el('state').textContent = pending ? 'Pending' : paused ? 'Paused' : 'Live';
    el('status').toggleAttribute('data-paused', paused);
    el('status').querySelector('svg').toggleAttribute('hidden', paused);
    el('action').textContent = paused ? 'Resume' : 'Pause';
    el('icon').setAttribute('d', paused ? 'M7 4l12 8-12 8z' : 'M8 5v14M16 5v14');
    pause.title = (paused ? 'Resume' : 'Pause') + ' updates';
    pause.setAttribute('aria-label', pause.title);
    pause.setAttribute('aria-pressed', String(paused));
    pause.disabled = busy;
    save.disabled = busy || !shown;
    el('error').hidden = !problem;
    el('error').textContent = problem;
    if (shown) {
      el('title').textContent = el('title').title = shown.title;
      document.title = shown.title + ' - Tachyon Canvas';
    }
  }

  function remember() {
    // The native tab has an in-memory profile and is excluded from session restore.
    history.replaceState({shown, pending, paused, revision, cursor, events}, '');
    render();
  }

  function feedback(data) {
    if (typeof data?.name !== 'string') return;
    if (!['boolean','string'].includes(typeof data.value)) return;
    events.push({id: ++cursor, revision, name: data.name.slice(0, 100),
      value: typeof data.value === 'boolean' ? data.value : data.value.slice(0, 512)});
    if (events.length > 64) events.shift();
    remember();
    for (const wake of listeners) wake();
  }

  function load(doc) {
    port?.close();
    port = null;
    return new Promise((resolve, reject) => {
      function finish(error) {
        clearTimeout(timer);
        removeEventListener('message', ready);
        if (error) reject(Error(error));
        else resolve();
      }
      function ready(event) {
        if (event.source !== frame.contentWindow) return;
        if (event.data?.error) return finish(String(event.data.error).slice(0, 250));
        if (event.data !== 'canvas-ready' || !event.ports[0]) return;
        port = event.ports[0];
        port.onmessage = e => feedback(e.data);
        finish();
      }
      const timer = setTimeout(() => finish('Canvas content did not load'), 5000);
      addEventListener('message', ready);
      frame.srcdoc = source(doc, true);
    });
  }

  function patch(changes) {
    if (!port) throw Error('Send a fresh HTML document to reconnect this canvas');
    return new Promise((resolve, reject) => {
      function finish(error) {
        clearTimeout(timer);
        port.removeEventListener('message', applied);
        if (error) reject(Error(error));
        else resolve();
      }
      function applied({data}) {
        if (data?.applied || data?.error) finish(data.error);
      }
      const timer = setTimeout(() => finish('Canvas patch timed out'), 3000);
      port.addEventListener('message', applied);
      port.postMessage(changes);
    });
  }

  async function display(doc, replace, changes) {
    busy = true;
    problem = '';
    render();
    try {
      if (replace) await load(doc);
      else if (changes) await patch(changes);
      shown = doc;
      revision++;
      pending = null;
    } catch (error) {
      problem = error.message;
      throw error;
    } finally {
      busy = false;
      remember();
    }
  }

  pause.onclick = async () => {
    paused = !paused;
    if (!paused && pending) {
      const next = pending;
      pending = null;
      try { await display(next.doc, next.replace, next.changes); }
      catch { /* display leaves the failure visible and reports it to the agent. */ }
    } else remember();
  };

  save.onclick = () => {
    const copy = frame.cloneNode(false);
    copy.srcdoc = source(shown, false);
    const link = document.createElement('a');
    const stamp = new Date().toISOString().replace(/[:.]/g, '-');
    link.download = (shown.title.replace(/[^\p{L}\d _-]/gu, '').trim() || 'Tachyon Canvas') + ' ' + stamp + '.html';
    const html = '<!doctype html><meta charset="utf-8">' + policy.outerHTML +
      '<meta name="viewport" content="width=device-width, initial-scale=1">' +
      '<style>body{margin:0}iframe{display:block;width:100%;height:100vh;border:0}</style>' + copy.outerHTML;
    link.href = URL.createObjectURL(new Blob([html], {type:'text/html;charset=utf-8'}));
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 30000);
  };

  function nextEvent(ms) {
    return new Promise(resolve => {
      const timer = setTimeout(done, ms);
      function done() {
        clearTimeout(timer);
        listeners.delete(done);
        resolve();
      }
      listeners.add(done);
    });
  }

  const restored = shown ? load(shown).catch(e => { problem = e.message; render(); }) : Promise.resolve();
  render();
  window.__tachyonCanvas = async ({title, html, patch: changes, after, wait}) => {
    await restored;
    if (title || html || changes) {
      if (busy) throw Error('Another canvas update is in progress. Retry this update.');
      const base = pending?.doc || shown;
      if (!base && !html) throw Error('Provide the initial canvas html');
      const doc = {title: title?.trim() || base.title, html: html || base.html,
        patch: html ? {} : {...base.patch, ...changes}};
      if (Object.keys(doc.patch).length > 128 || JSON.stringify(doc.patch).length > 524288) {
        throw Error('Send fresh html after 128 distinct patch targets or 512 KiB of patches');
      }
      if (paused) {
        pending = {doc, replace: Boolean(html || pending?.replace),
          changes: html ? null : {...pending?.changes, ...changes}};
        remember();
      } else await display(doc, Boolean(html), changes);
    }
    after ??= 0;
    if (wait && cursor <= after) await nextEvent(wait);
    return {revision, paused, pending: Boolean(pending), cursor,
      missed: Math.max(0, cursor - events.length - after),
      events: events.filter(e => e.id > after), error: problem || undefined};
  };
}
