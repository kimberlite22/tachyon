// Counts what the page did with one drag. Counters only: no page text, values or drag data.
({phase, token, points}) => {
  const key = Symbol.for('tachyon.drag.v1');
  const live = window[key];
  if (phase !== 'watch') {
    if (live?.token !== token) return {navigated:true};
    if (phase === 'pressed') return live.reset();
    const seen = live.read();
    if (phase === 'end') live.off();
    return seen;
  }
  live?.off();
  let start = null, dropped = false, changes = 0;
  const count = () => { changes++; };
  const observer = new MutationObserver(records => { changes += records.length; });
  // The latest event is kept, as the page decides about it only after this listener.
  const invalidate = () => window[key]?.off();
  const listeners = {
    pagehide: invalidate, popstate: invalidate, hashchange: invalidate,
    load: event => { if (/^(iframe|frame)$/.test(event.target?.localName)) invalidate(); },
    dragstart: event => { if (event.isTrusted) start = event; },
    drop: event => { if (event.isTrusted) dropped = true; },
    input: count, change: count
  };
  for (const name in listeners) addEventListener(name, listeners[name], {capture:true, passive:true});
  window.navigation?.addEventListener('currententrychange', invalidate);
  observer.observe(document, {subtree:true, childList:true, attributes:true, characterData:true});
  // Events inside an embedded page never reach this document.
  const framed = points.some(({x,y}) => {
    let hit = document.elementFromPoint(x,y);
    while (hit?.shadowRoot) {
      const deeper = hit.shadowRoot.elementFromPoint(x,y);
      if (!deeper || deeper === hit) break;
      hit = deeper;
    }
    return /^(?:iframe|frame|object|embed|fencedframe)$/.test(hit?.localName ?? '');
  });
  window[key] = {
    token,
    // What a hover or the press itself changed is no answer to the drag.
    reset() { observer.takeRecords(); changes = 0; return true; },
    read() {
      changes += observer.takeRecords().length;
      return {started:Boolean(start && !start.defaultPrevented), cancelled:Boolean(start?.defaultPrevented), dropped, changes, framed};
    },
    off() {
      window.navigation?.removeEventListener('currententrychange', invalidate);
      observer.disconnect();
      for (const name in listeners) removeEventListener(name, listeners[name], {capture:true});
      delete window[key];
    }
  };
  return true;
}
