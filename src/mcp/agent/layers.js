// Evaluated only for screenshots. Reports a failed page and a layer above the
// target, and on request makes popups transparent for this one capture.
// Opacity leaves focus, field values, layout and hit testing unchanged.
({op, a, target, id, fullLabel}) => {
  const key = Symbol.for('tachyon.capture.v1');
  const up = n => n.parentElement ?? n.parentNode?.host ?? null;
  const inside = (outer, node) => {
    for (let n = node; n; n = n.parentNode ?? n.host) if (n === outer) return true;
    return false;
  };
  const restore = token => {
    const held = window[key];
    if (!held || (token != null && held.token !== token)) return 0;
    delete window[key];
    clearTimeout(held.timer);
    const live = held.saved.map(h => [h, h.el.deref()]).filter(([, el]) => el);
    // Put back only values the site has not replaced since. Opacity returns
    // while transitions are still off, so nothing fades back in.
    const ours = (el, name, value) => el.style.getPropertyValue(name) === value &&
      el.style.getPropertyPriority(name) === 'important';
    const put = (el, name, [value, priority]) => value ?
      el.style.setProperty(name, value, priority) : el.style.removeProperty(name);
    for (const [h, el] of live) if (ours(el, 'opacity', h.mine[0])) put(el, 'opacity', h.opacity);
    for (const [, el] of live) getComputedStyle(el).opacity;
    for (const [h, el] of live) {
      if (ours(el, 'transition-property', h.mine[1])) put(el, 'transition-property', h.transition);
      if (h.attr === null && !el.style.length) {
        // Chromium writes style changes to the attribute only when it is read. Removing an
        // unwritten attribute would leave style="" behind, so read it first.
        el.getAttribute('style');
        el.removeAttribute('style');
      }
    }
    return live.length;
  };
  if (op === 'capture_restore') return {restored: restore(a.token)};
  restore();

  const result = {};
  const nav = performance.getEntriesByType('navigation')[0];
  const status = nav?.responseStatus || 0;
  const title = (document.title || '').replace(/\s+/g, ' ').trim();
  const failed = location.protocol === 'chrome-error:' ? 'network' : status >= 400 ? 'http_status' :
    /^(?:error|error page|error response|access denied|forbidden|not found|page not found|bad request|internal server error|bad gateway|service unavailable|gateway timeout|too many requests|something went wrong)$|^(?:http )?[45]\d\d(?:$|\s*[-:|]?\s*(?:error|not found|forbidden|unauthorized|bad request|internal server error|bad gateway|service unavailable|gateway timeout|too many requests)\b)/i
      .test(title) ? 'error_title' : null;
  const cut = (key, text, max) => text.length <= max ? {[key]: text} :
    {[key]: text.slice(0, max), [key + '_truncated']: true};
  if (failed) result.page = {failed, http_status: status || null, ...cut('title', title, 200)};
  if ((a.element != null || a.selector != null) && !target?.isConnected) {
    result.missing = true;
    return result;
  }

  let focus = document.activeElement;
  while (focus?.shadowRoot?.activeElement) focus = focus.shadowRoot.activeElement;
  if (focus === document.body || focus === document.documentElement) focus = null;
  const holds = el => target && inside(el, target);
  // A suggestion box floats near its field. Hide the positioned box around
  // it unless that box is a large part of the layout or holds the field.
  const popup = el => {
    const size = r => r.width * r.height;
    const own = size(el.getBoundingClientRect());
    for (let n = el, depth = 0; n && depth < 8 && n !== document.body && n !== document.documentElement;
      n = up(n), depth++) {
      if (holds(n) || (focus && inside(n, focus))) return null;
      if (n.matches(':popover-open') || /^(absolute|fixed)$/.test(getComputedStyle(n).position))
        return size(n.getBoundingClientRect()) <= own * 4 + 20000 ? n : null;
    }
    return null;
  };
  const hide = new Set();
  if (a.hide) {
    let chosen;
    try { chosen = document.querySelectorAll(a.hide); } catch { throw Error('Invalid hide selector'); }
    for (const el of chosen) if (!holds(el)) hide.add(el);
  }
  if (a.hide_popups) {
    const found = new Set(document.querySelectorAll(':popover-open,[role=listbox],[role=menu],[role=tooltip]'));
    for (const control of document.querySelectorAll('[aria-expanded=true]')) {
      const refs = `${control.getAttribute('aria-controls') ?? ''} ${control.getAttribute('aria-owns') ?? ''}`;
      for (const ref of refs.split(/\s+/)) {
        const el = ref && control.getRootNode().getElementById?.(ref);
        if (el) found.add(el);
      }
    }
    for (const el of found) {
      if (!el.checkVisibility({visibilityProperty: true}) || !el.getClientRects().length) continue;
      const box = popup(el);
      if (box) hide.add(box);
    }
  }
  const made = new Set();
  const saved = [];
  for (const el of hide) {
    if (saved.length === 50) break;
    const was = name => [el.style.getPropertyValue(name), el.style.getPropertyPriority(name)];
    const h = {el: new WeakRef(el), attr: el.getAttribute('style'), opacity: was('opacity'),
      transition: was('transition-property')};
    el.style.setProperty('transition-property', 'none', 'important');
    el.style.setProperty('opacity', '0', 'important');
    h.mine = [el.style.getPropertyValue('opacity'), el.style.getPropertyValue('transition-property')];
    saved.push(h);
    made.add(el);
  }
  if (saved.length) {
    // The request restores these right after the capture. This only covers a lost request.
    window[key] = {token: a.token, saved, timer: setTimeout(restore, 70000, a.token)};
    result.hidden = [...made].map(el => ({element: id(el), role: el.getAttribute('role') || el.localName,
      ...cut('label', fullLabel(el), 80)}));
    // Layers over the cap stay visible in this capture.
    if (hide.size > saved.length) result.hidden_omitted = hide.size - saved.length;
  }

  const dialogs = 'dialog[open],[role=dialog],[role=alertdialog],[aria-modal=true]';
  const layerAt = (x, y) => {
    let hit = document.elementsFromPoint(x, y).find(el => ![...made].some(h => inside(h, el)));
    while (hit?.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    if (!hit || (target && inside(target, hit))) return null;
    let layer = null;
    for (let n = hit; n && n !== document.body && n !== document.documentElement; n = up(n)) {
      if (target && inside(n, target)) break;
      if (n.matches(':popover-open,' + dialogs) || /^(fixed|sticky)$/.test(getComputedStyle(n).position))
        layer = n;
    }
    return layer;
  };
  const vw = innerWidth, vh = innerHeight;
  const grid = r => {
    const left = Math.max(0, r.left), right = Math.min(vw, r.right);
    const top = Math.max(0, r.top), bottom = Math.min(vh, r.bottom);
    if (right - left < 1 || bottom - top < 1) return [];
    return [.5, .2, .8].flatMap(fy => [.5, .2, .8].map(fx =>
      [left + (right - left) * fx, top + (bottom - top) * fy]));
  };
  const region = a.region && {left: a.region.x - scrollX, top: a.region.y - scrollY,
    right: a.region.x - scrollX + a.region.width, bottom: a.region.y - scrollY + a.region.height};
  const box = target ? target.getBoundingClientRect() : region;
  let points = box ? grid(box) : [];
  // Off screen or a whole-page capture: only a layer over the entire view counts.
  const whole = !points.length;
  if (whole) points = [[.5, .5], [.1, .1], [.9, .1], [.1, .9], [.9, .9]].map(([fx, fy]) => [vw * fx, vh * fy]);
  const counts = new Map();
  let centre = null;
  points.forEach(([x, y], i) => {
    const layer = layerAt(x, y);
    if (!layer) return;
    counts.set(layer, (counts.get(layer) ?? 0) + 1);
    if (i === 0) centre = layer;
  });
  let layer = null, hits = 0;
  for (const [el, n] of counts) if (n > hits) [layer, hits] = [el, n];
  if (layer) {
    const share = hits / points.length;
    const named = layer.matches(dialogs) ? layer : layer.querySelector(dialogs) ?? layer;
    const info = {element: id(layer), role: named.getAttribute('role') || named.localName,
      ...cut('label', fullLabel(named), 160), position: getComputedStyle(layer).position,
      share: Math.round(share * 100) / 100};
    if (layer.id && document.querySelectorAll('#' + CSS.escape(layer.id)).length === 1)
      info.selector = '#' + CSS.escape(layer.id);
    if (whole) {
      if (share === 1) result.covered = {...info, scope: box ? 'whole view, target outside it' : 'whole view'};
    } else if (centre === layer || share >= 1 / 3) result.covered = info;
    else result.partly_covered = info;
  }
  return result;
}
