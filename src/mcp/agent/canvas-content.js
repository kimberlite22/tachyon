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
  const value = (n,max=512) => n.type === 'checkbox' ? n.checked :
    short(n.value || (n.matches(choices) ? '' : n.textContent),max);
  // Name the fields that lost their end, so two equal beginnings are not taken for one text.
  const cut = fields => {
    const out = {};
    for (const [key,[text,max]] of Object.entries(fields)) {
      out[key] = typeof text === 'string' ? short(text,max) : text;
      if (typeof text === 'string' && text.trim().length > max) out[key + '_truncated'] = true;
    }
    return out;
  };
  const label = n => short(n.getAttribute('aria-label') || n.labels?.[0]?.textContent ||
    n.alt || n.title || (n.matches('button,[role=button]') && n.textContent) || n.id || n.dataset.send);
  function selected(n) {
    if (n.matches('input[type=radio],input[type=checkbox]')) return n.checked;
    for (const attr of ['aria-pressed','aria-selected','aria-checked','data-selected']) {
      if (n.hasAttribute(attr)) return n.getAttribute(attr) !== 'false';
    }
    if (n.classList.contains('selected') || n.classList.contains('active')) return true;
  }
  // Choices are listed by their linked label, with or without data-send, so an
  // agent can read and pick one without a screenshot or coordinates.
  const words = (s,n=120) => short(String(s ?? '').replace(/\s+/g,' '),n);
  const pickable = 'input[type=radio],input[type=checkbox],[role=radio],[role=checkbox],[role=switch],[role=tab]';
  const choiceList = all => all(pickable).filter(n => !n.closest('[data-compare]'));
  const labelOf = n => n.labels?.[0] || n.closest('label');
  // Whole, because an ID cut short could name another choice. choose takes up to 200.
  const choiceId = n => String(n.dataset.canvasId || labelOf(n)?.dataset.canvasId || n.id || '').trim();
  const listedId = n => choiceId(n).length > 200 ? {id_too_long:true} : {id:choiceId(n) || undefined};
  function choiceLabel(n) {
    const named = n.getAttribute('aria-labelledby')?.split(/\s+/)
      .map(key => n.getRootNode().getElementById?.(key)?.textContent).join(' ');
    return words(n.getAttribute('aria-label') || named || labelOf(n)?.textContent ||
      (n.localName === 'input' ? '' : n.textContent) || n.title || (n.value !== 'on' && n.value));
  }
  const disabled = n => n.disabled || n.getAttribute('aria-disabled') === 'true';
  const shownRect = n => {
    const b = n.getBoundingClientRect();
    return n.checkVisibility({opacityProperty:true,visibilityProperty:true}) && b.width && b.height ?
      [b.x,b.y,b.width,b.height].map(Math.round) : null;
  };
  function choose(name) {
    if (held) throw Error('The user is holding a comparison. Choose again after they let go.');
    const options = choiceList(scopes().all);
    const byId = options.filter(n => choiceId(n) === name);
    const wanted = words(name).toLowerCase();
    const found = byId.length ? byId : options.filter(n => choiceLabel(n).toLowerCase() === wanted);
    if (found.length !== 1) {
      throw Error(found.length ? found.length + ' choices match ' + words(name,80) + '. Use its data-canvas-id.' :
        'No radio, checkbox or tab is labeled ' + words(name,80));
    }
    const n = found[0];
    if (disabled(n)) throw Error('Choice ' + words(name,80) + ' is disabled');
    // An untrusted click runs the page's own handlers and never counts as the user's feedback.
    if (!selected(n)) n.click();
    return {...listedId(n),label:choiceLabel(n),selected:!!selected(n)};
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
      return {...cut({name:[n.dataset.send,100],value:[value(n,Infinity),512]}),label:label(n),type:n.type || n.localName,
        selected:selected(n),disabled:n.disabled || undefined,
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
    const state = {}, states = all('[data-canvas-state]'), clipped = [];
    for (const n of states.slice(0,32)) {
      if (!n.matches('input,textarea') && !n.isContentEditable) {
        const key = short(n.dataset.canvasState,64);
        const held = String(n.getAttribute('data-value') ?? n.textContent ?? '').trim();
        if (key && (held.length > 200 || n.dataset.canvasState.trim().length > 64)) clipped.push(key);
        if (key) Object.defineProperty(state,key,{value:short(held,200),enumerable:true,configurable:true});
      }
    }
    const layouts = readEditors(all);
    const options = choiceList(all);
    const choices = options.slice(0,64).map(n => ({...listedId(n),label:choiceLabel(n),
      group:n.name || undefined,type:n.getAttribute('role') || n.type,selected:!!selected(n),
      disabled:disabled(n) || undefined,rect:shownRect(n) || (labelOf(n) && shownRect(labelOf(n)))}));
    return {ready:!pending && !broken.length && !errors.length,errors,
      layout:{width:root.scrollWidth,height:root.scrollHeight,elements,
        surfaces:surfaces.length,renderedSurfaces:surfaces.filter(visible).length},
      images:{total:images.length,rendered,pending,failed:broken.length,
        failures:broken.slice(0,6).map(i=>label(i)||'Image '+(images.indexOf(i)+1))},
      controls,controlCount:buttons.length,choices:choices.length ? choices : undefined,
      choiceCount:options.length > 64 ? options.length : undefined,
      state,state_truncated:clipped.length ? clipped : undefined,
      state_omitted:states.length > 32 ? states.length - 32 : undefined,editors:layouts.length ? layouts : undefined};
  }
  // Measure one element, or the visible board, for a preview at `width` CSS
  // pixels. Never scroll. Name the letters and layers under each overlay.
  function measure({target, width, badge, safe}) {
    const root = document.documentElement;
    let el = root, r = {x:0,y:0,width:root.clientWidth,height:root.clientHeight};
    if (target) {
      const {all} = scopes();
      let found = all('[data-canvas-id]').filter(n => n.dataset.canvasId === target);
      if (!found.length) found = all('[id]').filter(n => n.id === target);
      if (found.length !== 1) {
        throw Error((found.length ? 'Several elements use ' : 'Missing canvas element ') + words(target,80));
      }
      el = found[0];
      if (!el.checkVisibility({opacityProperty:true,visibilityProperty:true})) throw Error('Preview target is hidden');
      r = el.getBoundingClientRect();
    }
    if (!(r.width >= 1 && r.height >= 1)) throw Error('Preview target has no size');
    const outside = c => r.x < c.x - .5 || r.y < c.y - .5 || r.x + r.width > c.x + c.width + .5 ||
      r.y + r.height > c.y + c.height + .5;
    let clipped = outside({x:0,y:0,width:root.clientWidth,height:root.clientHeight});
    for (let p = el.parentElement || el.getRootNode().host; p && p !== root && !clipped;
         p = p.parentElement || p.getRootNode().host) {
      const s = getComputedStyle(p);
      if (s.overflowX !== 'visible' || s.overflowY !== 'visible') clipped = outside(p.getBoundingClientRect());
    }
    if (clipped) throw Error('Preview target is partly out of view. Preview it while it is fully on screen.');
    const report = {rect:[r.x,r.y,r.width,r.height],scroll:[scrollX,scrollY],page:[root.scrollWidth,root.scrollHeight]};
    const scale = r.width / width, areas = [];
    if (badge) {
      const {right = 4, bottom = 4} = badge;
      areas.push(['badge',[r.x + r.width - (right + badge.width) * scale, r.y + r.height - (bottom + badge.height) * scale,
        badge.width * scale, badge.height * scale],true]);
    }
    if (safe) {
      const [top, right, bottom, left] = safe;
      areas.push(['safe_area',[r.x + left * scale, r.y + top * scale, r.width - (left + right) * scale,
        r.height - (top + bottom) * scale],false]);
    }
    if (areas.length) report.covered = covered(el, areas);
    return report;
  }
  // Under a badge means touching it. Outside a safe area means not fully inside.
  function share(box, [x,y,w,h], under) {
    const ix = Math.max(0, Math.min(box.x + box.width, x + w) - Math.max(box.x, x));
    const iy = Math.max(0, Math.min(box.y + box.height, y + h) - Math.max(box.y, y));
    const inside = ix * iy / (box.width * box.height || 1);
    return under ? inside : 1 - inside;
  }
  function covered(el, areas) {
    const out = Object.fromEntries(areas.map(([name]) => [name, []]));
    const owner = n => short(n.closest('[data-canvas-id]')?.dataset.canvasId || n.closest('[id]')?.id,128) || undefined;
    const range = document.createRange();
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    let budget = 4000;
    for (let node; budget > 0 && (node = walker.nextNode());) {
      const parent = node.parentElement;
      if (!node.data.trim() || !parent || parent.closest('script,style,title,desc,defs,symbol') ||
          !parent.checkVisibility({opacityProperty:true,visibilityProperty:true})) continue;
      const boxes = letters(node, parent, range);
      budget -= boxes.length;
      for (const [name, rect, under] of areas) {
        const chars = boxes.filter(([,box]) => share(box, rect, under) > .001).map(([c]) => c).join('');
        if (chars && out[name].length < 24) out[name].push({id:owner(parent),text:words(node.data,80),chars:chars.slice(0,80)});
      }
    }
    for (const n of [...el.querySelectorAll('[data-canvas-id]')].slice(0,64)) {
      const box = n.getBoundingClientRect();
      if (!box.width || !box.height) continue;
      for (const [name, rect, under] of areas) {
        const part = share(box, rect, under);
        if (part > .001 && out[name].length < 48) out[name].push({id:short(n.dataset.canvasId,128),area:Math.round(part * 1000) / 1000});
      }
    }
    return out;
  }
  // SVG text can be rotated, stretched or fitted with textLength. Use each
  // glyph's own extent there, and a one-character range in HTML.
  function letters(node, parent, range) {
    const boxes = [];
    if (parent instanceof SVGTextContentElement && parent.childNodes.length === 1) {
      const text = node.data.replace(/\s+/g,' ').trim(), m = parent.getScreenCTM();
      if (m && parent.getNumberOfChars() === text.length) {
        try {
          for (let i = 0; i < text.length; i++) {
            const e = parent.getExtentOfChar(i);
            const p = [[e.x,e.y],[e.x + e.width,e.y],[e.x,e.y + e.height],[e.x + e.width,e.y + e.height]]
              .map(([x,y]) => new DOMPoint(x,y).matrixTransform(m));
            const xs = p.map(q => q.x), ys = p.map(q => q.y);
            const x = Math.min(...xs), y = Math.min(...ys);
            if (text[i] !== ' ') boxes.push([text[i],{x,y,width:Math.max(...xs) - x,height:Math.max(...ys) - y}]);
          }
          return boxes;
        } catch { boxes.length = 0; }
      }
    }
    let i = 0;
    for (const c of node.data) {
      if (c.trim()) {
        range.setStart(node, i);
        range.setEnd(node, i + c.length);
        const box = range.getBoundingClientRect();
        if (box.width || box.height) boxes.push([c, box]);
      }
      i += c.length;
    }
    return boxes;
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
    const name = short(n.dataset.compare,101);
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
    // One more than the shell keeps, so it can tell that something was cut.
    post({name:short(n.dataset.send,101),value:value(n,513)});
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
    channel.port1.onmessage = async ({data:{id,patch,at,choose:pick,measure:spec}}) => {
      try {
        if (patch) {
          release();
          apply(patch);
          await painted();
        }
        post({id,result:pick != null ? choose(pick) : spec ? measure(spec) : at ? hit(at) : inspect()});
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
