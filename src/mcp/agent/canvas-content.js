// Stringified into the opaque-origin frame. Keep the parent and its credentials out.
function content(replay, live, saved, editors) {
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
  const post = data => channel.port1.postMessage(data);
  const errors = [];
  const short = (s,n=120) => String(s ?? '').trim().slice(0,n);
  const choices = 'select,input[type=range],input[type=checkbox],input[type=radio]';
  const allowed = 'button,[role=button]:not(input,textarea),' + choices;
  // Discover open roots only when inspecting, restoring or painting. Keep the
  // original document's controls first for already-kept Canvases.
  function scopes() {
    const roots = [document];
    let elements = 0;
    for (const root of roots) {
      for (const node of root.querySelectorAll('*')) {
        elements++;
        if (node.shadowRoot) {
          roots.push(node.shadowRoot);
          if (live) node.shadowRoot.addEventListener('change',shadowChange,true);
        }
      }
    }
    return {elements,all:selector=>roots.flatMap(root=>[...root.querySelectorAll(selector)])};
  }
  const nodes = all => all('[data-send]')
    .filter(n => n.matches(allowed) && !n.isContentEditable && !n.closest('[data-compare]'));
  const value = n => n.type === 'checkbox' ? n.checked :
    short(n.value || (n.matches(choices) ? '' : n.textContent),512);
  const label = n => short(n.getAttribute('aria-label') || n.labels?.[0]?.textContent ||
    n.alt || n.title || (n.matches('button,[role=button]') && n.textContent) || n.id || n.dataset.send);
  function selected(n) {
    if (n.matches('input[type=radio],input[type=checkbox]')) return n.checked;
    for (const attr of ['aria-pressed','aria-selected','aria-checked','data-selected']) {
      if (n.hasAttribute(attr)) return n.getAttribute(attr) !== 'false';
    }
    if (n.classList.contains('selected') || n.classList.contains('active')) return true;
  }
  function report(e) {
    const msg = short(e.message || e.reason?.message || e.reason || 'Script error',240);
    const error = e.lineno ? msg + ' (line ' + e.lineno + ')' : msg;
    if (!errors.includes(error) && errors.length < 6) errors.push(error);
    post({issue:error});
  }
  function inspect() {
    const {elements,all} = scopes();
    const buttons = nodes(all);
    const controls = buttons.slice(0,64).map(n => {
      const b = n.getBoundingClientRect();
      return {name:short(n.dataset.send,100),label:label(n),type:n.type || n.localName,
        value:value(n),selected:selected(n),disabled:n.disabled || undefined,
        rect:n.checkVisibility({opacityProperty:true,visibilityProperty:true}) && b.width && b.height ?
          [b.x,b.y,b.width,b.height].map(Math.round) : null};
    });
    const images = all('img');
    const broken = images.filter(i=>i.complete && !i.naturalWidth);
    const pending = images.filter(i=>!i.complete).length;
    const visible=n=>n.getClientRects().length &&
      n.checkVisibility({opacityProperty:true,visibilityProperty:true});
    const rendered = images.filter(i=>i.naturalWidth && visible(i)).length;
    const surfaces=all('canvas,svg');
    const root = document.documentElement;
    const state = {};
    for (const n of all('[data-canvas-state]').slice(0,32)) {
      if (!n.matches('input,textarea') && !n.isContentEditable) {
        const key = short(n.dataset.canvasState,64);
        if (key) Object.defineProperty(state,key,{value:short(n.getAttribute('data-value') ?? n.textContent,200),enumerable:true,configurable:true});
      }
    }
    const layouts = readEditors(all);
    return {ready:!pending && !broken.length && !errors.length,errors,
      layout:{width:root.scrollWidth,height:root.scrollHeight,elements,
        surfaces:surfaces.length,renderedSurfaces:surfaces.filter(visible).length},
      images:{total:images.length,rendered,pending,failed:broken.length,
        failures:broken.slice(0,6).map(i=>label(i)||'Image '+(images.indexOf(i)+1))},
      controls,controlCount:buttons.length,state,editors:layouts.length ? layouts : undefined};
  }
  // Persist only explicitly exported layouts. Keep JSON as text to avoid
  // rounding numeric IDs, changing property names or truncating a document.
  function readEditors(all) {
    const layouts = [], seen = new Set();
    let bytes = 0;
    for (const n of all('[data-canvas-json]')) {
      if (n.matches('input,textarea,select') || n.isContentEditable) continue;
      const {canvasId:id,canvasJson:json} = n.dataset;
      if (!id?.trim() || id.length>128 || seen.has(id)) throw Error('Use unique editor IDs of 1 to 128 characters');
      seen.add(id);
      if (layouts.length>=16 || json.length>32768 || (bytes+=new TextEncoder().encode(json).length)>32768)
        throw Error('Use at most 16 Canvas editors and 32 KiB of exported JSON in total');
      try { JSON.parse(json); } catch { throw Error('Invalid data-canvas-json'); }
      layouts.push({id,json});
    }
    return layouts;
  }
  function hit([x,y]) {
    let n = document.elementFromPoint(x,y);
    if (!n) return null;
    while (n.shadowRoot) {
      const nested = n.shadowRoot.elementFromPoint(x,y);
      if (!nested || nested===n) break;
      n=nested;
    }
    const item = n.closest('[data-canvas-id],[data-send],[aria-label],[id],img,canvas,svg') || n;
    return {tag:item.localName,id:short(item.dataset.canvasId || item.id),label:label(item),
      control:short(item.dataset.send) || undefined};
  }
  function restore() {
    if (!Array.isArray(saved)) return;
    const {all} = scopes();
    if (editors?.length) {
      const hosts=all('[data-canvas-json]').filter(n=>!n.matches('input,textarea,select') && !n.isContentEditable);
      for (const {id,json} of editors) {
        const targets=hosts.filter(n=>n.dataset.canvasId===id);
        if (targets.length!==1) throw Error('Saved editor missing or ambiguous');
        targets[0].dataset.canvasJson=json;
      }
    }
    nodes(all).slice(0,64).forEach((n,i)=>{
      const s=saved[i];
      if (!s || s.name!==n.dataset.send || s.type!==n.type) return;
      if (n.matches('select,input[type=range]')) n.value=s.value;
      if (n.matches('input[type=checkbox],input[type=radio]')) n.checked=s.selected;
      for (const attr of ['aria-pressed','aria-selected','aria-checked','data-selected']) {
        if (n.hasAttribute(attr) && typeof s.selected==='boolean') n.setAttribute(attr,String(s.selected));
      }
    });
    dispatchEvent(new CustomEvent('canvasrestore',{detail:saved}));
  }
  // Hidden tabs need no frame clock. A visible document should be ready for
  // both a screenshot and a hit test. Never keep a message pending forever.
  async function painted() {
    const loading = scopes().all('img').filter(img=>img.loading!=='lazy' || img.complete);
    const decoded=loading.map(i=>i.decode().catch(()=>{
      if (i.currentSrc && i.naturalWidth && errors.length<6) errors.push('Could not decode '+(label(i)||'image'));
    }));
    let deadline;
    try {
      await Promise.race([Promise.allSettled([document.fonts.ready,...decoded]),
        new Promise((_,reject)=>{deadline=setTimeout(()=>reject(Error('Timed out waiting for fonts or images')),2500)})]);
    } finally {clearTimeout(deadline)}
    if (document.hidden) return;
    await new Promise(resolve=>{
      const done = () => {clearTimeout(timer);removeEventListener('visibilitychange',done);resolve()};
      const timer=setTimeout(done,350);
      addEventListener('visibilitychange',done,{once:true});
      requestAnimationFrame(()=>requestAnimationFrame(done));
    });
  }
  // A held comparison is temporary. Keep the underlying selection and control
  // snapshot untouched, even when the pointer leaves the image or focus moves.
  let held;
  const comparison = e => e.composedPath().find(n=>n.dataset?.compare);
  function start(e) {
    if (!e.isTrusted || held || e.repeat) return;
    const pointer = e.type==='pointerdown';
    if (pointer ? e.button!==0 || !e.isPrimary : !['Enter',' '].includes(e.key)) return;
    const n = comparison(e);
    if (!n || n.isContentEditable || n.disabled || n.matches('input,textarea,select')) return;
    const name = short(n.dataset.compare,100);
    if (!name) return;
    let restore;
    if (n.localName==='img') {
      const old = n.getRootNode().getElementById(n.dataset.compare);
      if (old?.localName!=='img' || !old.complete || !old.naturalWidth || !old.currentSrc ||
          n.hasAttribute('srcset') || n.closest('picture')) return;
      const src = n.getAttribute('src');
      restore = () => src==null ? n.removeAttribute('src') : n.setAttribute('src',src);
      n.setAttribute('src',old.currentSrc);
    }
    if (pointer) {
      try { n.setPointerCapture(e.pointerId); } catch { /* Window events still end the hold. */ }
    }
    held = {n,name,restore,pointerId:e.pointerId,key:e.key};
    n.setAttribute('data-comparing','');
    e.preventDefault();
    if (live) post({name:'comparison',value:name,phase:'start'});
  }
  function release() {
    if (!held) return;
    const {n,restore,name} = held;
    held = null;
    n.removeAttribute('data-comparing');
    restore?.();
    if (live) post({name:'comparison',value:name,phase:'end'});
  }
  function end(e) {
    if (!e.isTrusted || !held) return;
    if (e.type==='keyup' ? e.key===held.key : e.pointerId===held.pointerId) release();
  }
  for (const type of ['pointerdown','keydown']) addEventListener(type,start,true);
  for (const type of ['pointerup','pointercancel','lostpointercapture','keyup']) addEventListener(type,end,true);
  addEventListener('blur',release);
  addEventListener('visibilitychange',()=>{ if (document.hidden) release(); });
  addEventListener('click',e=>{
    if (comparison(e)) {
      e.preventDefault();
      e.stopImmediatePropagation();
    }
  },true);
  function send(e) {
    if (!e.isTrusted || comparison(e)) return;
    const n = e.composedPath().find(item=>item.dataset?.send);
    if (!n?.dataset.send || !n.matches(allowed) || n.isContentEditable ||
        n.matches(choices) !== (e.type==='change')) return;
    post({name:short(n.dataset.send,100),value:value(n)});
  }
  function shadowChange(e) {
    if (!e.composed) send(e);
  }
  if (live) {
    addEventListener('error',report);
    addEventListener('unhandledrejection',report);
    addEventListener('error',e=>{
      if (e.target instanceof HTMLImageElement) post({issue:'Image failed to load'});
    },true);
    addEventListener('canvaschange',()=>post({dirty:true}));
    addEventListener('click',send,true);
    addEventListener('change',send,true);
    channel.port1.onmessage = async ({data:{id,patch,at}}) => {
      try {
        if (patch) {
          release();
          apply(patch);
          await painted();
        }
        post({id,result:at ? hit(at) : inspect()});
      } catch (e) { post({id,error:short(e.message,240)}); }
    };
  }
  addEventListener('DOMContentLoaded',async ()=>{
    try {
      apply(replay);
      restore();
      if (!live) return;
      await painted();
      parent.postMessage({canvasReady:inspect()},'*',[channel.port2]);
    } catch (e) {
      if (live) parent.postMessage({error:short(e.message,240)},'*');
      else throw e;
    }
  },{once:true});
}
