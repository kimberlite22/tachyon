async ({op, args: a, session}, search) => {
  // IDs belong to one document. Never put attributes in the site's DOM or
  // resolve a stale ID to the element which happened to take its place.
  const key = Symbol.for('tachyon.page.v1');
  const state = window[key] ??= {
    prefix: crypto.getRandomValues(new Uint32Array(1))[0].toString(36),
    ids: new WeakMap(), refs: new Map(), next: 1, snapshots: new Map()
  };
  function id(el) {
    if (!state.ids.has(el)) state.ids.set(el, state.prefix + '-' + state.next++);
    const value = state.ids.get(el);
    if (state.refs.size > 8000) state.refs.delete(state.refs.keys().next().value);
    state.refs.set(value, new WeakRef(el));
    return value;
  }
  const visible = el => el?.checkVisibility({visibilityProperty: true}) && el.getClientRects().length > 0;
  const byId = a.element != null;
  const target = byId ? state.refs.get(a.element)?.deref() :
    a.selector != null ? document.querySelector(a.selector) : null;
  if (op === 'wait') {
    const matched = (a.text == null || document.body?.innerText.includes(a.text)) &&
      (a.url == null || location.href.includes(a.url)) &&
      (a.selector == null || visible(target)) &&
      (a.text != null || a.url != null || a.selector != null || document.readyState === 'complete');
    return {matched: !!matched, url: location.href};
  }
  if ((byId || a.selector != null) && !target?.isConnected)
    throw Error('Element missing or stale. Request a fresh snapshot.');
  const root = target ?? document.body ?? document.documentElement;
  const offset = a.offset ?? 0;
  const limit = Math.min(50000, Math.max(1, a.limit ?? 12000));
  if (op === 'read') {
    const value = root.innerText ?? root.textContent;
    if (search) return search(value, a.find, a.context ?? 100, offset, limit);
    const start = Math.min(offset, value.length);
    const end = Math.min(start + limit, value.length);
    return {text: value.slice(start, end), start, end, total: value.length,
      next: end < value.length ? end : null};
  }
  if (op === 'snapshot') {
    const rows = [];
    const elements = 'a[href],button,input:not([type=hidden]),textarea,select,summary,[role],[tabindex],[contenteditable=true],video,audio,iframe,h1,h2,h3,h4,h5,h6,p,li,pre,td,th,label';
    let size = 0, index = 0, next = null;
    const compact = s => (s ?? '').replace(/\s+/g,' ').trim().slice(0,240);
    const add = el => {
      if (!visible(el)) return;
      const tag = el.localName;
      const kind = el.getAttribute('role') || (tag === 'input' ? el.type : tag);
      const label = compact(el.getAttribute('aria-label') || el.labels?.[0]?.innerText ||
        el.placeholder || el.innerText || el.alt || el.title || el.querySelector('img')?.alt);
      const interactive = el.matches('a,button,input,textarea,select,summary,[role],[tabindex],[contenteditable=true],video,audio,iframe');
      if (!interactive && !label) return;
      if (index++ < offset) return;
      const line = [interactive ? '['+id(el)+']' : '', kind, label,
        el.disabled && 'disabled', el.checked && 'checked', el.getAttribute('aria-expanded') === 'true' && 'expanded',
        tag === 'a' && el.href?.slice(0,200)].filter(Boolean).join(' ');
      if (size && size + line.length > limit) { next = index - 1; return; }
      rows.push(line);
      size += line.length + 1;
    };
    if (root.matches(elements)) add(root);
    for (const el of root.querySelectorAll(elements)) {
      add(el);
      if (next != null) break;
    }
    if (!rows.length && !offset) rows.push((root.innerText || '').slice(0,limit));
    const scope = JSON.stringify([session, a.selector, a.element, offset, limit]);
    const old = state.snapshots.get(scope);
    if (state.snapshots.size >= 12) state.snapshots.delete(state.snapshots.keys().next().value);
    state.snapshots.set(scope,rows);
    if (a.changes && old) {
      let start = 0, end = 0;
      while (start < rows.length && rows[start] === old[start]) start++;
      while (end < Math.min(rows.length,old.length)-start && rows.at(-1-end) === old.at(-1-end)) end++;
      return {fromRow:start, remove:old.length-start-end, insert:rows.slice(start, rows.length-end).join('\n'), next};
    }
    return {view:rows.join('\n'),next};
  }
  if (op === 'point') {
    if (!target && a.x != null && a.y != null) return {x:a.x,y:a.y};
    if (!target) throw Error('Specify an element, selector or x and y');
    if (op === 'point' && target.matches(':disabled')) throw Error('Element disabled');
    target.scrollIntoView({block:'center',inline:'center',behavior:'instant'});
    const r = target.getBoundingClientRect();
    const x = (Math.max(0,r.left)+Math.min(innerWidth,r.right))/2;
    const y = (Math.max(0,r.top)+Math.min(innerHeight,r.bottom))/2;
    if (!target.contains(document.elementFromPoint(x,y))) throw Error('Element hidden or covered');
    return {x,y};
  }
  if (op === 'clip') {
    const r = target?.getBoundingClientRect();
    const {x,y,width,height} = r ? {x:r.x+scrollX,y:r.y+scrollY,width:r.width,height:r.height} : a.region;
    if (![x,y,width,height].every(Number.isFinite) || width<=0 || height<=0 || width*height>16000000)
      throw Error('Invalid capture region or over 16 megapixels');
    return {x,y,width,height,scale:1};
  }
  if (op === 'scroll') {
    (target ?? window).scrollBy({left:a.x??0,top:a.y??innerHeight*0.8,behavior:'instant'});
    return {x:target?.scrollLeft??scrollX,y:target?.scrollTop??scrollY};
  }
  if (op === 'media') {
    const el = target ?? document.querySelector('video,audio');
    if (!(el instanceof HTMLMediaElement)) throw Error('No matching video or audio element');
    if (a.seek != null) el.currentTime = a.seek;
    if (a.rate != null) el.playbackRate = a.rate;
    if (a.track != null) {
      if (!el.textTracks[a.track]) throw Error('Missing caption track');
      for (const track of el.textTracks) track.mode = track === el.textTracks[a.track] ? 'showing' : 'disabled';
    }
    if (a.playing === true) await el.play();
    if (a.playing === false) el.pause();
    return {time:el.currentTime, duration:el.duration, playing:!el.paused, playerMuted:el.muted, rate:el.playbackRate,
      error:el.error?.message,tracks:Array.from(el.textTracks,t=>({label:t.label,language:t.language,mode:t.mode,
        cues:Array.from(t.activeCues??[],c=>c.text)}))};
  }
  if (!target) throw Error('Specify element or selector');
  if (op === 'select') {
    if (!(target instanceof HTMLSelectElement) || !Array.from(target.options).some(o=>o.value===a.value))
      throw Error('Select or option missing');
    target.value=a.value;
    for (const event of ['input','change']) target.dispatchEvent(new Event(event,{bubbles:true}));
    return target.value;
  }
  target.focus();
  if (document.activeElement !== target) throw Error('Cannot focus element');
  if (op === 'fill') {
    if (target.isContentEditable) getSelection().selectAllChildren(target);
    else if (target.select && !target.readOnly) target.select();
    else throw Error('Not an editable field');
  }
  return true;
}
