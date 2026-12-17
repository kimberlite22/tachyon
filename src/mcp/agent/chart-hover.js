async ({a, plot, svg, rect, axis, visible, exact, unsupported}) => {
  let scale = a.x_values && svg ? axis('x') : null;
  const requests = a.x_values ?? a.positions ??
    Array.from({length:a.count}, (_,i) => a.count === 1 ? 0.5 : i/(a.count-1));
  // A hidden or occluded page may run no frames at all. A reply after the
  // timer leaves the sample pending, so it is never read as the next one.
  const frame = () => new Promise(resolve => {
    const timer = setTimeout(resolve, 250);
    requestAnimationFrame(() => { clearTimeout(timer); resolve(); });
  });
  const inView = el => {
    if (!visible(el)) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && r.right > 0 && r.bottom > 0 &&
      r.left < innerWidth && r.top < innerHeight;
  };
  const tips = () => Array.from(document.querySelectorAll(a.tooltip || '[role=tooltip],.tooltip'))
    .filter(inView);
  const text = el => (el.innerText ?? el.textContent ?? '').trim();
  function actual(tip, value) {
    const labels = Array.from(tip.querySelectorAll(a.tooltip_x || '[data-x]')).filter(inView);
    if (!a.tooltip_x && tip.dataset.x?.trim())
      return tip.dataset.x.length <= 160 ? exact(tip.dataset.x.trim(),'tooltip.data-x') : null;
    if (labels.length === 1) {
      const label = labels[0];
      const x = (!a.tooltip_x && label.dataset.x) || text(label);
      if (x && x.length <= 160) return exact(x,'tooltip');
    }
    // A duration in the tooltip body can be the measured value, not the x label.
    if (a.tooltip_x || labels.length || !svg || value.length > 1024) return null;
    const times = value.match(/(?<![\d:])\b\d+:[0-5]\d(?::[0-5]\d)?(?:\.\d+)?\b(?!:\d)/g);
    if (times?.length !== 1 || times[0].length > 160 || !value.startsWith(times[0])) return null;
    scale ??= axis('x');
    return scale.matchesTime(times[0]) ? exact(times[0],'tooltip') : null;
  }

  // DOM events leave Chromium's actual cursor, :hover chain and capture
  // untouched. Balance each synthetic enter even if parsing the label fails.
  const focus = document.activeElement, left = scrollX, top = scrollY;
  function unchanged() {
    const r = plot.getBoundingClientRect();
    return plot.isConnected && !plot.matches(':hover') && document.activeElement === focus &&
      left === scrollX && top === scrollY && rect.x === r.x && rect.y === r.y &&
      rect.width === r.width && rect.height === r.height;
  }
  // The page supplies no request ID. Once a dispatch goes unanswered, a
  // late tooltip would be indistinguishable from the next sample's reply.
  let pending = false, previous;
  async function sample(requested) {
    if (pending) return unsupported('An earlier hover did not yield a clear reading');
    const target = a.x_values ? scale?.locate(requested) : rect.x + rect.width * requested;
    if (target == null || target < rect.left || target > rect.right)
      return unsupported('No matching x tick or linear scale in this plot');
    if (rect.width < 2 || rect.height < 2 || !unchanged() || tips().length)
      return unsupported('Plot moved, already hovered, or tooltip already visible');
    const x = Math.min(rect.right-1, Math.max(rect.left, target));
    const y = Math.min(rect.bottom-1, rect.top + rect.height * (a.y ?? 0.5));
    const hit = document.elementFromPoint(x,y);
    if (!hit || !plot.contains(hit)) return unsupported('Point covered or outside viewport');
    const chain = [];
    for (let node = hit; node; node = node.parentElement) {
      chain.push(node);
      if (node === plot) break;
    }
    const send = (node, type, bubbles = true) => {
      const options = {clientX:x, clientY:y, bubbles, composed:true, pointerType:'mouse', isPrimary:true};
      node.dispatchEvent(new PointerEvent('pointer' + type,options));
      node.dispatchEvent(new MouseEvent('mouse' + type,options));
    };
    // A reused tooltip can unhide the previous label while waiting for new
    // data. Observe only its contents during this hover, not visibility.
    let updated = false;
    const changes = previous && new MutationObserver(() => { updated = true; });
    changes?.observe(previous, {subtree:true, childList:true, characterData:true, attributeFilter:['data-x']});
    try {
      pending = true;
      send(hit,'over');
      for (let i = chain.length-1; i >= 0; i--) send(chain[i],'enter',false);
      send(hit,'move');
      // Let the chart's own frame callback and layout complete once.
      await frame();
      await frame();
      const shown = tips();
      if (!unchanged() || shown.length !== 1)
        return unsupported('No unique visible tooltip on a stationary plot');
      if (shown[0] === previous && !updated)
        return unsupported('Tooltip still contains the previous sample');
      previous = shown[0];
      const value = text(previous);
      if (!value) return unsupported('Empty tooltip');
      const actual_x = actual(previous,value);
      pending = !actual_x;
      const row = {pixel:{x,y}, actual_x, tooltip:exact(value.slice(0,1024),'tooltip')};
      if (value.length > 1024) row.truncated = true;
      return actual_x ? {...row, status:'ok'} : {...row, ...unsupported('Missing x label. Supply tooltip_x.')};
    } finally {
      changes?.disconnect();
      send(hit,'out');
      for (const node of chain) send(node,'leave',false);
      await frame();
    }
  }

  const samples = [];
  for (const requested of requests) samples.push({requested, ...await sample(requested)});
  const success = samples.filter(row => row.status === 'ok').length;
  if (success && tips().length)
    return {samples, status:'partial', reason:'The page kept a tooltip visible after leave'};
  return {samples, status:success === samples.length ? 'ok' : success ? 'partial' : 'unsupported'};
}
