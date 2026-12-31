function mount(url, toolbar, colors, content, token) {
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
  let frame = document.querySelector('iframe'), health;
  const pause = el('pause'), save = el('save');
  let shown, pending, paused = false, revision = 0, cursor = 0;
  let port, busy = false, problem = '', readIssue = '', loads = 0;
  const events = [], listeners = new Set();

  function source(doc, live) {
    // The agent document is only ever parsed inside the sandbox. Never splice
    // untrusted text into the host page, even in the downloaded HTML.
    const replay = JSON.stringify(JSON.stringify(doc.patch)).replaceAll('<', '\\u003c');
    const saved = JSON.stringify(doc.controls || null).replaceAll('<', '\\u003c');
    const editors = JSON.stringify(doc.editors || null).replaceAll('<', '\\u003c');
    return '<!doctype html><meta charset="utf-8"><script>(' + content + ')(JSON.parse(' +
      replay + '),' + live + ',' + saved + ',' + editors + ')</script>' + doc.html;
  }

  function render() {
    const issue=saveIssue || problem || readIssue || firstIssue(health);
    const state=issue?'Check':pending?'Pending':paused?'Paused':busy || !health?.ready?'Loading':
      listeners.size?'Listening':'Live';
    el('state').textContent=state;
    el('status').toggleAttribute('data-issue',!!issue);
    el('status').title=listeners.size?'An agent connection is waiting for input':'The agent can read your changes';
    keep.disabled=busy || !shown;
    el('status').toggleAttribute('data-paused', paused);
    el('status').querySelector('svg').toggleAttribute('hidden', paused);
    el('action').textContent = paused ? 'Resume' : 'Pause';
    el('icon').setAttribute('d', paused ? 'M7 4l12 8-12 8z' : 'M8 5v14M16 5v14');
    pause.title = (paused ? 'Resume' : 'Pause') + ' updates';
    pause.setAttribute('aria-label', pause.title);
    pause.setAttribute('aria-pressed', String(paused));
    pause.disabled = busy;
    save.disabled = busy || !shown;
    el('error').hidden = !issue;
    el('error').textContent = issue;
    if (shown) {
      el('title').textContent = el('title').title = shown.title;
      document.title = shown.title + ' - Tachyon Canvas';
    }
  }

  function record(event) {
    events.push({id: ++cursor, revision, ...event});
    if (events.length > 64) events.shift();
    for (const wake of listeners) wake();
    changed();
  }

  const clipped = (key, text, max) => text.length <= max ? {[key]:text} :
    {[key]:text.slice(0, max), [key + '_truncated']:true};
  function feedback(data) {
    if (typeof data?.name !== 'string') return;
    if (!['boolean','string'].includes(typeof data.value)) return;
    if (data.name==='comparison' && (data.phase==='start'||data.phase==='end') && typeof data.value==='string') {
      record({name:'comparison',...clipped('value',data.value,100),phase:data.phase});
      return;
    }
    record({...clipped('name', data.name, 100),
      ...(typeof data.value === 'boolean' ? {value:data.value} : clipped('value', data.value, 512))});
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
  const pick = el('pick'), focus = el('focus'), hint = el('hint');
  let selecting=false, drag, selection;
  function mode(draw,select=false) {
    selecting=select;
    ink.classList.toggle('drawing',draw || select);
    pen.setAttribute('aria-pressed',String(draw));
    pick.setAttribute('aria-pressed',String(select));
    hint.textContent = 'Click to point or drag a box. Esc clears the selection.';
    hint.hidden = !select;
  }
  function clearSelection() {
    drag = selection = null;
    focus.replaceChildren();
    mode(false);
  }
  function showBox(p,q) {
    const [x,y] = p, [u,v] = q;
    focus.replaceChildren();
    if (Math.abs(x-u)<.5 && Math.abs(y-v)<.5) {
      svg(focus,'circle',{cx:x+'%',cy:y+'%',r:13});
    } else {
      svg(focus,'rect',{x:Math.min(x,u)+'%',y:Math.min(y,v)+'%',
        width:Math.max(.4,Math.abs(x-u))+'%',height:Math.max(.4,Math.abs(y-v))+'%',rx:5});
    }
  }
  function selectedArea() {
    if (!selection) return;
    const {p,q,revision:at,target} = selection, b=frame.getBoundingClientRect();
    const x = (p[0]+q[0])*b.width/200, y = (p[1]+q[1])*b.height/200;
    const w = Math.max(24,Math.abs(q[0]-p[0])*b.width/200);
    const h = Math.max(24,Math.abs(q[1]-p[1])*b.height/200);
    const left=Math.max(0,x-w), top=Math.max(0,y-h);
    return {revision:at,points:[p,q],target,
      region:{x:Math.floor(b.left+left),y:Math.floor(b.top+top),
        width:Math.ceil(Math.min(x+w,b.width)-left),height:Math.ceil(Math.min(y+h,b.height)-top)}};
  }
  function select(e) {
    const {p,box,revision:at} = drag, q=point(e,box);
    drag=null;
    showBox(p,q);
    mode(false);
    const current = selection = {p,q,revision:at};
    const xy=[(p[0]+q[0])*box.width/200,(p[1]+q[1])*box.height/200];
    // Selection belongs to the revision under the pointer, never to its replacement.
    function send(target) {
      if (current!==selection) return;
      current.target=target;
      record({name:'selection',...selectedArea()});
    }
    if (revision===at) query({at:xy}).then(send,()=>send(null));
    else send(null);
  }
  pick.onclick=()=>selecting?clearSelection():mode(false,true);
  pen.onclick=()=>mode(pen.getAttribute('aria-pressed')!=='true');
  addEventListener('keydown',e=>{
    if(e.key==='Escape' && (selecting || selection)) {
      clearSelection();
      record({name:'selection-cleared'});
    }
  });
  undo.onclick = () => {
    if (stroke || !mine.lastChild) return;
    const id = Number(mine.lastChild.dataset.id);
    strokes.delete(id);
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
    if (selecting) {
      drag={p:point(e,box),box,pointer:e.pointerId,revision};
      showBox(drag.p,drag.p);
      return;
    }
    stroke = {...mark(mine, {points:[point(e,box)]}, '#ffda73'), box, pointer:e.pointerId, revision};
    undo.disabled = true;
  };
  ink.onpointermove = e => {
    if (drag?.pointer===e.pointerId) return showBox(drag.p,point(e,drag.box));
    if (!e.isTrusted || stroke?.pointer !== e.pointerId) return;
    const {points,box} = stroke;
    const p = point(e,box), prev = points.at(-1);
    if (p[0] === prev[0] && p[1] === prev[1]) return;
    points.push(p);
    stroke.append(p);
  };
  ink.onpointerup = e => {
    if (drag?.pointer===e.pointerId) return select(e);
    if (!e.isTrusted || stroke?.pointer !== e.pointerId) return;
    ink.onpointermove(e);
    const done = stroke;
    stroke = null;
    done.group.dataset.id = cursor + 1;
    strokes.set(cursor+1,{id:cursor+1,points:done.points});
    undo.disabled = false;
    // Bound the wire payload only. The original drawing stays intact and
    // undoable even when older feedback has rolled out of the event queue.
    const all = done.points;
    const points = all.length <= 128 ? all :
      Array.from({length:128}, (_,i) => all[Math.round(i*(all.length-1)/127)]);
    record({name:'ink',revision:done.revision,points});
  };
  ink.onlostpointercapture = e => {
    if (drag?.pointer===e.pointerId) clearSelection();
    if (stroke?.pointer !== e.pointerId) return;
    stroke.group.remove();
    stroke = null;
    undo.disabled = !mine.lastChild;
  };

  // Paint replacements in a second sandbox. Keep the current frame and its
  // channel alive until the candidate reports decoded images and a first paint.
  function load(doc) {
    return new Promise((resolve,reject)=>{
      const candidate = frame.cloneNode(false);
      candidate.style.cssText = 'opacity:0;pointer-events:none';
      candidate.setAttribute('inert','');
      function finish(error) {
        clearTimeout(timer);
        removeEventListener('message',ready);
        if (error) {
          candidate.remove();
          reject(Error(error));
        } else resolve();
      }
      function ready(event) {
        if (event.source !== candidate.contentWindow) return;
        if (event.data?.error) return finish(String(event.data.error).slice(0,250));
        const report = event.data?.canvasReady, next = event.ports[0];
        if (!report || !next) return;
        const issue = firstIssue(report);
        if (issue && shown) {
          next.close();
          return finish('Previous version kept. ' + issue);
        }
        port?.close();
        port = next;
        port.onmessage = ({data})=>{
          if (port!==next) return;
          if (data?.dirty===true) return changed();
          if (data?.issue) {
            problem = String(data.issue).slice(0,240);
            render();
          } else feedback(data);
        };
        frame.remove();
        frame = candidate;
        readIssue = '';
        loads++;
        frame.removeAttribute('style');
        frame.removeAttribute('inert');
        health = report;
        finish();
      }
      const timer = setTimeout(()=>finish('Canvas content did not load'),5500);
      addEventListener('message',ready);
      candidate.srcdoc = source(doc,true);
      frame.after(candidate);
    });
  }

  let sequence = 0;
  function query(payload = {}) {
    const link = port, id = ++sequence;
    if (!link) return Promise.reject(Error('Canvas content unavailable'));
    return new Promise((resolve,reject)=>{
      function finish(error,result) {
        clearTimeout(timer);
        link.removeEventListener('message',receive);
        if (error) reject(Error(error));
        else resolve(result);
      }
      function receive({data}) {
        if (data?.id === id) finish(data.error,data.result);
      }
      const timer = setTimeout(()=>finish('Canvas content stopped responding'),payload.patch?4000:1500);
      link.addEventListener('message',receive);
      link.postMessage({id,...payload});
    });
  }

  function firstIssue(report) {
    if (report?.errors?.length) return String(report.errors[0]).slice(0,240);
    const failed = report?.images?.failed;
    if (failed) return failed+' image'+(failed===1?'':'s')+' failed to load';
    return '';
  }

  async function inspect() {
    const active = port;
    if (!active) return;
    const report = await query();
    if (port===active) {
      health = report;
      readIssue = '';
    }
  }

  // Convert content-relative rectangles to coordinates for click and capture.
  function review() {
    const b = frame.getBoundingClientRect();
    const place = list => list?.map(({rect,...item})=>{
      if (!rect) return {...item,visible:false};
      const [x,y,width,height] = rect;
      return {...item,bounds:{x:b.left+x,y:b.top+y,width,height},
        visible:x+width>0 && y+height>0 && x<b.width && y<b.height};
    });
    return {...health,controls:place(health?.controls),choices:place(health?.choices),
      ready:!!health?.ready && !problem && !readIssue && !busy};
  }

  // Replayed patches are capped. Report what is left so an agent can split
  // its work, or send fresh html, before a patch is refused.
  const PATCH_BYTES = 524288, PATCH_TARGETS = 128, patchSizes = new WeakMap();
  function patchBytes(doc) {
    if (!patchSizes.has(doc)) patchSizes.set(doc, new TextEncoder().encode(JSON.stringify(doc.patch)).length);
    return patchSizes.get(doc);
  }
  function budget() {
    const doc = pending?.doc || shown;
    return doc && {bytes:PATCH_BYTES - patchBytes(doc), targets:PATCH_TARGETS - Object.keys(doc.patch).length};
  }

  // Private by default. Persist the replayable document, opted-in controls
  // and explicit markup only. Never serialize the entire live DOM.
  const keep=el('keep'), strokes=new Map();
  let kept=false, version=0, saveTimer, saveIssue='', edits=0, stored=0;
  function savedLabel(text) {
    keep.querySelector('span').textContent=text;
    keep.setAttribute('aria-pressed',String(kept));
    keep.title=kept?'Remove this saved Canvas from this device':'Keep on this device and reopen with your session';
    keep.setAttribute('aria-label',keep.title);
  }
  window.__tachyonSaved=(n,message)=>{
    if (n && version!==n) return;
    saveIssue=message;
    if (message && !kept) kept=true;
    savedLabel(message?'Retry':kept?'Saved':'Keep');
    render();
  };
  async function saveCopy() {
    clearTimeout(saveTimer);
    const n=++version, at=edits;
    savedLabel('Saving');
    try {
      if (kept) await inspect();
      if (n!==version) return;
      const snapshot=kept?{doc:{...shown,controls:health?.controls,editors:health?.editors},ink:[...strokes.values()],
        cursor,revision,selection}:null;
      window.__tachyonCanvasStore(token+JSON.stringify({n,snapshot}));
      stored=at;
    } catch (e) { window.__tachyonSaved(n,'Could not save this Canvas. '+e.message); }
  }
  function changed() {
    if (!kept) return;
    edits++;
    clearTimeout(saveTimer);
    saveTimer=setTimeout(saveCopy,180);
  }
  // Tachyon waits for this before it closes the page.
  window.__tachyonFlush=async ()=>{
    // The content reports a change over the same port, so its answer comes after the report.
    if (kept) await inspect();
    if (stored!==edits) await saveCopy();
    return saveIssue;
  };
  keep.onclick=()=>{
    if (!saveIssue) kept=!kept;
    saveIssue='';
    edits++;
    saveCopy();
  };
  addEventListener('resize',changed);
  window.__tachyonMoved=changed;
  function recover(saved) {
    kept=true;
    savedLabel('Saved');
    cursor=saved.cursor;
    revision=saved.revision;
    for (const {id,points} of saved.ink) {
      const item=mark(mine,{points},'#ffda73');
      item.group.dataset.id=id;
      strokes.set(id,{id,points});
    }
    undo.disabled=!mine.lastChild;
    selection=saved.selection;
    if (selection) showBox(selection.p,selection.q);
  }

  async function display(doc, replace, changes) {
    busy = true;
    problem = '';
    render();
    try {
      if (replace) await load(doc);
      else if (changes) health=await query({patch:changes});
      if (!shown || (replace && shown.blank)) mode(doc.blank);
      if (shown?.marks !== doc.marks) {
        el('agent').replaceChildren();
        for (const item of doc.marks) mark(el('agent'), item, '#86f2ff');
      }
      shown = doc;
      revision++;
      changed();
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

  save.onclick = async () => {
    const current=shown;
    try {
      await inspect();
      if (shown!==current) throw Error('Canvas changed while saving. Try again.');
    } catch (e) {problem=e.message;render();return}
    const copy = frame.cloneNode(false);
    copy.srcdoc = source({...current,controls:health?.controls,editors:health?.editors}, false);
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
        render();
        resolve();
      }
      listeners.add(done);
      render();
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
  window.__tachyonCanvas = async ({title, html, patch: changes, after, wait, marks, saved, choose}) => {
    await restored;
    let chosen;
    if (saved && !shown) {
      await display(saved.doc,true);
      recover(saved);
    } else if (choose != null) {
      // Pause means the user is looking at this version. Never switch it under them.
      if (busy || !shown) throw Error('Another canvas update is in progress. Retry this choice.');
      if (paused) throw Error('The user paused this Canvas. Choose again after they resume.');
      chosen = await query({choose});
      changed();
    } else if (title || html || changes || marks) {
      if (busy) throw Error('Another canvas update is in progress. Retry this update.');
      const base = pending?.doc || shown;
      const blank = !base && !html;
      if (blank) html = '<style>body{background:#121621 radial-gradient(#303747 1px,transparent 1px) 0 0/24px 24px;color:#eee;font:18px system-ui}</style><div id="board"></div>';
      const doc = {title: title?.trim() || base.title, html: html || base.html, blank: html ? blank : base.blank,
        marks: marks || (html ? [] : base.marks),
        patch: html ? {} : {...base.patch, ...changes}};
      const targets = Object.keys(doc.patch).length, bytes = patchBytes(doc);
      if (targets > PATCH_TARGETS || bytes > PATCH_BYTES) {
        throw Error('Patches would total ' + bytes + ' bytes in ' + targets + ' targets. ' +
          'Send fresh html after ' + PATCH_TARGETS + ' distinct patch targets or ' + PATCH_BYTES / 1024 + ' KiB of patches');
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
    // A stroke in the shell does not change the document. Return it without
    // sending another message through the renderer's content frame.
    const last=events.at(-1);
    const inkOnly=wait && last?.id===after+1 && (last.points || last.name==='undo');
    if (!busy && !html && !changes && !saved && !inkOnly) {
      const active=port;
      try { await inspect(); } catch(e) {if (port===active) readIssue=e.message}
    }
    render();
    return {revision, paused, pending: Boolean(pending), cursor,
      kept,selection:selectedArea(),health:review(),chosen,patch_budget:budget(),
      viewport: [frame.clientWidth, frame.clientHeight],
      missed: Math.max(0, cursor - events.length - after),
      events: events.filter(e => e.id > after), error: problem || readIssue || firstIssue(health) || saveIssue || undefined};
  };

  // Measure a capture without scrolling, resizing or recording anything. The
  // same answer before and after the screenshot shows the same revision, frame
  // load and geometry. Pixels or text changing inside a fixed box go unnoticed.
  window.__tachyonCanvasShot = async spec => {
    await restored;
    if (busy || !shown) throw Error('Canvas is updating. Retry the capture.');
    const b = frame.getBoundingClientRect();
    const shot = {revision, loads, view:{x:0,y:0,width:innerWidth,height:innerHeight}};
    if (spec.selection) {
      const area = selectedArea();
      if (!area) throw Error('Select an area on Canvas first');
      if (area.revision !== revision) throw Error('Selection belongs to an earlier revision. Select the area again.');
      shot.clip = area.region;
      return shot;
    }
    const found = await query({measure:spec});
    const [x,y,width,height] = found.rect;
    const clip = shot.clip = {x:b.left+x, y:b.top+y, width, height};
    shot.found = found;
    // Marks, a selection or a message drawn over the target are in the image too.
    const over = n => {
      const r = n.getBoundingClientRect();
      return r.width && r.height && r.left < clip.x + width && r.right > clip.x &&
        r.top < clip.y + height && r.bottom > clip.y;
    };
    const layers = [['marks',[...el('agent').children,...mine.children]],['selection',[...focus.children]],
      ['message',[el('error')].filter(n => !n.hidden)],['hint',[hint].filter(n => !n.hidden)]]
      .filter(([,nodes]) => nodes.some(over)).map(([name]) => name);
    if (layers.length) shot.drawn_over = layers;
    return shot;
  };
}
