({a, plot, svg, axis, visible, clean, exact, unsupported}) => {
  if (!svg) return unsupported('Canvas pixels have no readable points. Use chart_hover.');
  const x = axis('x'), y = axis('y');
  const result = {ticks:{x:x.ticks, y:y.ticks}, series:[]};
  if (x.omitted || y.omitted) {
    result.ticks_total = {x:x.total, y:y.total};
    result.ticks_omitted = {x:x.omitted, y:y.omitted};
  }
  const groups = new Map();
  const limit = 256;
  let count = 0, mapped = 0, totalPoints = 0;

  // Never treat curve controls or the closing edge of an area as samples.
  // Read only straight M/L paths, including implicit and relative line pairs.
  function vertices(el) {
    if (el.localName === 'circle') return {points:[{x:el.cx.animVal.value, y:el.cy.animVal.value}], total:1};
    if (el.localName === 'polyline') {
      const list = el.animatedPoints;
      return {points:Array.from({length:Math.min(list.numberOfItems,limit+1)}, (_,i) => list.getItem(i)),
        total:list.numberOfItems};
    }
    const d = el.getAttribute('d')?.trim();
    if (!d || d.length > 100000 || !/^[Mm]/.test(d) || /[^MmLl0-9eE+.,\s-]/.test(d)) return {points:[], total:0};
    const tokens = d.match(/[MmLl]|[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?/gi) || [];
    const points = [];
    let px = 0, py = 0, relative, total = 0;
    for (let i = 0; i < tokens.length;) {
      if (/^[MmLl]$/.test(tokens[i])) relative = /[ml]/.test(tokens[i++]);
      px = (relative ? px : 0) + Number(tokens[i++]);
      py = (relative ? py : 0) + Number(tokens[i++]);
      if (!Number.isFinite(px) || !Number.isFinite(py)) return {points:[], total:0};
      total++;
      if (points.length <= limit) points.push({x:px,y:py});
    }
    return {points, total};
  }

  function attribute(el, ...keys) {
    for (const key of keys) {
      const value = clean(el.getAttribute(key));
      if (value) return exact(value,key);
    }
    const title = clean(el.querySelector(':scope > title')?.textContent);
    return title ? exact(title,'title') : null;
  }

  function metadata(el) {
    const read = key => {
      const value = clean(el.getAttribute(key));
      return value ? exact(value,key) : null;
    };
    const label = attribute(el,'aria-label');
    let vx = read('data-x'), vy = read('data-y') ?? read('data-value') ?? read('aria-valuenow');
    // Keep free-form labels intact. Split only an explicit numeric/time pair.
    const pair = /^(\d+(?::[0-5]\d){1,2}|-?\d+(?:\.\d+)?)\s*[,;]\s+(-?\d+(?:\.\d+)?%?)$/.exec(label?.value);
    if (pair) {
      vx ??= exact(pair[1],label.source);
      vy ??= exact(pair[2],label.source);
    }
    return {vx, vy, label};
  }

  const candidates = plot.matches('circle,polyline,path') ? [plot] :
    plot.querySelectorAll(a.points || 'circle,polyline,path');
  for (const el of candidates) {
    if (!el.matches('circle,polyline,path') || !visible(el) ||
        el.closest('defs,clipPath,mask,marker,symbol,pattern')) continue;
    if (!a.points && el.closest('[data-axis],.axis,.x-axis,.y-axis,.tick,.grid,.legend,.highcharts-grid,.highcharts-axis')) continue;
    const dot = el.localName === 'circle';
    const group = el.closest('[data-series],g[aria-label],g.series,.highcharts-series,.recharts-line');
    const name = (!dot && attribute(el,'data-series','aria-label')) ||
      (group && attribute(group,'data-series','aria-label')) || null;
    const {vx, vy, label} = dot ? metadata(el) : {};
    const explicit = a.points || group || name || label || vx || vy || el === plot;
    if (!explicit && (!x.ticks.length || !y.ticks.length)) continue;
    const style = getComputedStyle(el);
    if (style.stroke === 'none' && (!dot || style.fill === 'none')) continue;
    const matrix = el.getScreenCTM();
    if (!matrix) continue;
    const {points:path, total:pathTotal} = vertices(el);
    if (!path.length) {
      if (explicit) result.unsupported_geometry = true;
      continue;
    }
    if (!explicit && !dot && (path.length < 3 || path.every(p => p.x === path[0].x) ||
        path.every(p => p.y === path[0].y))) continue;
    totalPoints += pathTotal;
    if (count === limit) { result.truncated = true; continue; }
    const key = name?.value ?? (dot ? group ?? plot : el);
    for (const {x:px,y:py} of path) {
      if (count === limit) { result.truncated = true; break; }
      const point = new DOMPoint(px,py).matrixTransform(matrix);
      const dx = vx ?? x.estimate(point.x), dy = vy ?? y.estimate(point.y);
      if (!explicit && (!dx || !dy)) continue;
      if (!groups.has(key)) {
        const series = {name, points:[]};
        result.series.push(series);
        groups.set(key, series);
      }
      const row = {pixel:{x:point.x,y:point.y}, x:dx, y:dy};
      if (label) row.label = label;
      if (!dx || !dy) row.status = 'unsupported';
      else mapped++;
      groups.get(key).points.push(row);
      count++;
    }
    if (pathTotal > limit) result.truncated = true;
  }
  if (totalPoints > count) {
    result.truncated = true;
    result.points_returned = count;
    result.points_total = totalPoints;
    result.points_omitted = totalPoints - count;
  }
  if (!mapped) return {...result, ...unsupported(count ? 'No fully mapped point. Check ticks or use chart_hover.' :
    'No supported SVG marks. Select plotted circles, polylines or straight line paths.')};
  return {...result, status:mapped === count && !result.unsupported_geometry ? 'ok' : 'partial'};
}
