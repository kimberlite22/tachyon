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
  let shown, pending, paused = false, revision = 0, cursor = 0;
  let port, busy = false, problem = '';
  const events = [], listeners = new Set();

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
        if (!live) return;
        // A visible replacement can parse before Chromium has committed its
        // new hit targets. Give it a paint before an agent can click. Hidden
        // tabs have no frame clock, and incremental patches never wait here.
        let connected = false;
        function ready() {
          if (connected) return;
          connected = true;
          removeEventListener('visibilitychange', ready);
          parent.postMessage('canvas-ready', '*', [channel.port2]);
        }
        if (document.hidden) ready();
        else {
          addEventListener('visibilitychange', ready, {once:true});
          requestAnimationFrame(() => requestAnimationFrame(ready));
        }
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

  function record(event) {
    events.push({id: ++cursor, revision, ...event});
    if (events.length > 64) events.shift();
    for (const wake of listeners) wake();
  }

  function feedback(data) {
    if (typeof data?.name !== 'string') return;
    if (!['boolean','string'].includes(typeof data.value)) return;
    record({name: data.name.slice(0, 100),
      value: typeof data.value === 'boolean' ? data.value : data.value.slice(0, 512)});
  }

  // Only collect explicit strokes on the shell. Normal page input goes straight
  // to the sandbox. Never give the child access to the user's ink or the queue.
  const ink = el('ink'), mine = el('mine'), pen = el('pen'), undo = el('undo');
  let stroke;
  function svg(parent, name, attrs) {
    const node = document.createElementNS('http://www.w3.org/2000/svg', name);
    for (const [k,v] of Object.entries(attrs)) node.setAttribute(k, v);
    parent.append(node);
    return node;
  }
  function mark(parent, {points, label}, color) {
    const group = svg(parent, 'g', {fill:'none', 'stroke-linecap':'round', 'stroke-linejoin':'round'});
    const lines = svg(group, 'svg', {viewBox:'0 0 100 100', preserveAspectRatio:'none'});
    const edge = svg(lines, 'polyline', {stroke:'#132039', 'vector-effect':'non-scaling-stroke'});
    const line = svg(lines, 'polyline', {stroke:color, 'vector-effect':'non-scaling-stroke'});
    const [x,y] = points[0];
    if (label) {
      svg(group,'text',{x:x+'%',y:y+'%',dx:x>50?-11:11,dy:5,
        'text-anchor':x>50?'end':'start', 'paint-order':'stroke',stroke:'#132039',
        'stroke-width':4,fill:color,'font-size':16,'font-weight':600}).textContent = label;
    }
    // Append points directly. Keep the whole stroke on screen without
    // serializing it again on every pointer movement.
    const pin = svg(group, 'circle', {cx:x+'%', cy:y+'%', r:6, fill:color, stroke:'#132039', 'stroke-width':2});
    edge.setAttribute('stroke-width', 5);
    line.setAttribute('stroke-width', 3);
    function append([px,py]) {
      if (pin.parentNode && line.points.numberOfItems) pin.remove();
      for (const path of [edge, line]) {
        const p = ink.createSVGPoint();
        p.x = px;
        p.y = py;
        path.points.appendItem(p);
      }
    }
    points.forEach(append);
    return {group, points, append};
  }
  function drawing(on) {
    ink.classList.toggle('drawing', on);
    pen.setAttribute('aria-pressed', String(on));
  }
  pen.onclick = () => drawing(!ink.classList.contains('drawing'));
  undo.onclick = () => {
    if (stroke || !mine.lastChild) return;
    const id = Number(mine.lastChild.dataset.id);
    mine.lastChild.remove();
    undo.disabled = !mine.lastChild;
    record({name:'undo', value:id});
  };
  function point(e, box) {
    const pct = n => Math.round(Math.max(0,Math.min(1,n))*1000)/10;
    return [pct((e.clientX-box.left)/box.width), pct((e.clientY-box.top)/box.height)];
  }
  ink.onpointerdown = e => {
    if (!e.isTrusted || stroke || e.button !== 0 || !e.isPrimary || !shown) return;
    ink.setPointerCapture(e.pointerId);
    const box = ink.getBoundingClientRect();
    stroke = {...mark(mine, {points:[point(e,box)]}, '#ffda73'), box, pointer:e.pointerId, revision};
    undo.disabled = true;
  };
  ink.onpointermove = e => {
    if (!e.isTrusted || stroke?.pointer !== e.pointerId) return;
    const {points,box} = stroke;
    const p = point(e,box), prev = points.at(-1);
    if (p[0] === prev[0] && p[1] === prev[1]) return;
    points.push(p);
    stroke.append(p);
  };
  ink.onpointerup = e => {
    if (!e.isTrusted || stroke?.pointer !== e.pointerId) return;
    ink.onpointermove(e);
    const done = stroke;
    stroke = null;
    done.group.dataset.id = cursor + 1;
    undo.disabled = false;
    // Bound the wire payload only. The original drawing stays intact and
    // undoable even when older feedback has rolled out of the event queue.
    const all = done.points;
    const points = all.length <= 128 ? all :
      Array.from({length:128}, (_,i) => all[Math.round(i*(all.length-1)/127)]);
    record({name:'ink',revision:done.revision,points});
  };
  ink.onlostpointercapture = e => {
    if (stroke?.pointer !== e.pointerId) return;
    stroke.group.remove();
    stroke = null;
    undo.disabled = !mine.lastChild;
  };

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
      if (!shown || (replace && shown.blank)) drawing(doc.blank);
      if (shown?.marks !== doc.marks) {
        el('agent').replaceChildren();
        for (const item of doc.marks) mark(el('agent'), item, '#86f2ff');
      }
      shown = doc;
      revision++;
      pending = null;
    } catch (error) {
      problem = error.message;
      throw error;
    } finally {
      busy = false;
      render();
    }
  }

  pause.onclick = async () => {
    paused = !paused;
    if (!paused && pending) {
      const next = pending;
      pending = null;
      try { await display(next.doc, next.replace, next.changes); }
      catch { /* display leaves the failure visible and reports it to the agent. */ }
    } else render();
  };

  save.onclick = () => {
    const copy = frame.cloneNode(false);
    copy.srcdoc = source(shown, false);
    const link = document.createElement('a');
    const stamp = new Date().toISOString().replace(/[:.]/g, '-');
    link.download = (shown.title.replace(/[^\p{L}\d _-]/gu, '').trim() || 'Tachyon Canvas') + ' ' + stamp + '.html';
    const html = '<!doctype html><meta charset="utf-8">' + policy.outerHTML +
      '<meta name="viewport" content="width=device-width, initial-scale=1">' +
      '<style>body{margin:0}iframe,#ink{position:absolute;inset:0;width:100%;height:100%;border:0}#ink{pointer-events:none;font:14px system-ui}</style>' +
      copy.outerHTML + ink.outerHTML;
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

  let restored = Promise.resolve();
  window.__tachyonReload = () => {
    if (!shown || busy) return;
    busy = true;
    problem = '';
    render();
    restored = load(shown)
      .catch(e => { problem = e.message; })
      .finally(() => { busy = false; render(); });
  };
  render();
  window.__tachyonCanvas = async ({title, html, patch: changes, after, wait, marks}) => {
    await restored;
    if (title || html || changes || marks) {
      if (busy) throw Error('Another canvas update is in progress. Retry this update.');
      const base = pending?.doc || shown;
      const blank = !base && !html;
      if (blank) html = '<style>body{background:#121621 radial-gradient(#303747 1px,transparent 1px) 0 0/24px 24px;color:#eee;font:18px system-ui}</style><div id="board"></div>';
      const doc = {title: title?.trim() || base.title, html: html || base.html, blank: html ? blank : base.blank,
        marks: marks || (html ? [] : base.marks),
        patch: html ? {} : {...base.patch, ...changes}};
      if (Object.keys(doc.patch).length > 128 || JSON.stringify(doc.patch).length > 524288) {
        throw Error('Send fresh html after 128 distinct patch targets or 512 KiB of patches');
      }
      if (paused) {
        pending = {doc, replace: Boolean(html || pending?.replace),
          changes: html ? null : {...pending?.changes, ...changes}};
        render();
      } else await display(doc, Boolean(html), changes);
    }
    after ??= 0;
    if (wait && cursor <= after) {
      if (listeners.size >= 8) throw Error('Too many Canvas listeners');
      await nextEvent(wait);
    }
    return {revision, paused, pending: Boolean(pending), cursor,
      viewport: [frame.clientWidth, frame.clientHeight],
      missed: Math.max(0, cursor - events.length - after),
      events: events.filter(e => e.id > after), error: problem || undefined};
  };
}
