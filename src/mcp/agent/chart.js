// One projection per request. Never install page hooks, or create a snapshot
// registry during a read. Resolve IDs from the existing document only.
(a, project, report) => {
  const unsupported = reason => ({status:'unsupported', reason});
  const visible = el => el?.checkVisibility({visibilityProperty:true, opacityProperty:true}) &&
    el.getClientRects().length > 0;
  const targets = a.element ? [window[Symbol.for('tachyon.page.v1')]?.refs.get(a.element)?.deref()] :
    Array.from(document.querySelectorAll(a.selector)).filter(visible);
  if (targets.length > 1) return unsupported('Select a single chart panel');
  const [root] = targets;
  if (!root?.isConnected) throw Error('Element missing or stale. Request a fresh snapshot.');
  const plots = !a.plot && root.matches('svg,svg *,canvas') ? [root] :
    Array.from(root.querySelectorAll(a.plot || 'svg,canvas')).filter(visible);
  if (plots.length !== 1 || !visible(plots[0])) return unsupported('Select one visible SVG or canvas plot');
  const plot = plots[0];
  const svg = plot.closest('svg');
  if (!svg && plot.localName !== 'canvas') return unsupported('Expected an SVG plot or canvas');
  const rect = plot.getBoundingClientRect();
  const exact = (value, source) => ({value, source, exact:true});
  const clean = text => {
    const value = text?.replace(/\s+/g,' ').trim();
    if (value?.length > 160) { result.truncated = true; return null; }
    return value;
  };
  const scope = 'section,article,[role=tabpanel],[role=region]';
  const panel = plot.closest(scope) ?? root;
  const result = {kind:svg ? 'svg' : 'canvas', heading:null,
    plot:{x:rect.x, y:rect.y, width:rect.width, height:rect.height}};
  for (const h of panel.querySelectorAll('h1,h2,h3,h4,h5,h6,[role=heading]')) {
    if (!(h.compareDocumentPosition(plot) & Node.DOCUMENT_POSITION_FOLLOWING)) continue;
    if ((h.closest(scope) ?? root) === panel && visible(h)) result.heading = clean(h.innerText);
  }
  if (report) result.report = report(root, a.report, visible, s => s);

  // Only decode unambiguous decimals, percentages and elapsed times. Labels
  // themselves remain verbatim even if a scale cannot be established.
  function parse(label) {
    if (/^\d+:[0-5]\d(?::[0-5]\d)?$/.test(label))
      return {n:label.split(':').reduce((n,s) => n*60 + Number(s), 0), unit:'s'};
    const match = /^([-+]?\d+(?:\.\d+)?)(%?)$/.exec(label.replace('−','-'));
    return match && {n:Number(match[1]), unit:match[2]};
  }
  function axis(key) {
    const groups = '[data-axis=' + key + '],.' + key + '.axis,.' + key + '-axis,.axis-' + key +
      ',.' + key + 'Axis,.highcharts-' + key + 'axis-labels';
    const selector = a[key + '_ticks'] || ':is(' + groups + ') text,text[data-axis=' + key + ']';
    const ticks = [];
    let overflow = false, total = 0;
    for (const el of svg.querySelectorAll(selector)) {
      if (!visible(el)) continue;
      const label = clean(el.textContent);
      if (!label) { overflow = true; continue; }
      total++;
      if (ticks.length === 64) { overflow = result.truncated = true; continue; }
      const r = el.getBoundingClientRect();
      // D3 anchors a tick group at the grid coordinate. Its glyphs can
      // have an offset, in particular on rotated or end-aligned labels.
      const tick = el.closest('g.tick[transform]')?.getScreenCTM();
      const pixel = key === 'x' ? tick?.e ?? r.x + r.width/2 : tick?.f ?? r.y + r.height/2;
      ticks.push({...exact(label,'tick'), pixel});
    }
    ticks.sort((a,b) => a.pixel - b.pixel);
    const values = ticks.map(t => parse(t.value));
    const first = ticks[0], last = ticks.at(-1), base = values[0], end = values.at(-1);
    const slope = (end?.n - base?.n) / (last?.pixel - first?.pixel);
    const project = n => first.pixel + (n - base.n)/slope;
    // Refuse conflicting axes, nonlinear scales, or clipped tick lists.
    const linear = ticks.length >= 3 && !overflow && Number.isFinite(slope) && slope !== 0 &&
      values.every((v,i) => v && v.unit === base.unit &&
        (!i || (ticks[i].pixel > ticks[i-1].pixel && (v.n - values[i-1].n) * slope > 0)) &&
        Math.abs(project(v.n) - ticks[i].pixel) <= 1);
    const decimals = Math.max(0, Math.min(10, Math.ceil(-Math.log10(Math.abs(slope)))));
    function estimate(pixel) {
      if (!linear || pixel < first.pixel - 0.5 || pixel > last.pixel + 0.5) return null;
      const n = base.n + slope * (Math.min(last.pixel, Math.max(first.pixel,pixel)) - first.pixel);
      return {value:Number(n.toFixed(decimals)), unit:base.unit, source:'position', exact:false};
    }
    function locate(value) {
      if (typeof value === 'string') {
        const matches = ticks.filter(t => t.value === value);
        return !overflow && matches.length === 1 ? matches[0].pixel : null;
      }
      if (!linear) return null;
      const pixel = project(value);
      return pixel >= first.pixel && pixel <= last.pixel ? pixel : null;
    }
    function matchesTime(label) {
      const time = parse(label);
      return time?.unit === 's' && (locate(label) != null ||
        (base?.unit === 's' && locate(time.n) != null &&
          ticks.every(t => t.value.split(':').length === label.split(':').length)));
    }
    return {ticks, total, omitted: Math.max(0, total - ticks.length), estimate, locate, matchesTime};
  }

  const projected = project({a, plot, svg, rect, axis, visible, clean, exact, unsupported});
  return projected && typeof projected.then === 'function'
    ? projected.then(extra => Object.assign(result, extra))
    : Object.assign(result, projected);
}
