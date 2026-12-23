// Evaluated only for an explicit image pass. Lazy images load in place. An
// image waiting for the site's own loader is scrolled into view only when the
// caller may scroll, and every moved scroll position is put back at the end.
// Input from Tim stops the scrolling at once and keeps his view as it is.
async ({op, a, id, visible, resolve}) => {
  const key = Symbol.for('tachyon.images.v1');
  const sleep = ms => new Promise(done => setTimeout(done, Math.max(0, ms)));
  // A page without frames must not stall the pass.
  const frame = () => new Promise(done => { requestAnimationFrame(() => done()); setTimeout(done, 100); });
  const source = img => img.currentSrc || img.getAttribute('src') || '';
  // Say what a cut field lost. An inline image is its own data, so its start is enough.
  const cut = (key, text, max) => text.length <= max ? {[key]: text} :
    {[key]: text.slice(0, max), [key + '_truncated']: true, [key + '_length']: text.length};
  const status = img => {
    if (!img.isConnected) return 'removed';
    const src = source(img);
    if (!src || (src.startsWith('data:') && img.complete && img.naturalWidth <= 2 && img.naturalHeight <= 2))
      return 'no source';
    if (!img.complete) return 'loading';
    return img.naturalWidth > 0 ? 'loaded' : 'failed';
  };
  const inputs = ['pointerdown', 'keydown', 'wheel', 'touchstart'];
  const finish = (held, restore) => {
    if (window[key] === held) delete window[key];
    clearTimeout(held.timer);
    if (held.touch) for (const type of inputs) removeEventListener(type, held.touch, true);
    const loaded = [], missing = [];
    for (const {i, found, img} of held.items) {
      if (!img) {
        missing.push({i, reason: found ? 'no image' : 'element missing'});
        continue;
      }
      const state = status(img);
      const row = {i};
      if (img.isConnected) row.element = id(img);
      if (state === 'loaded') {
        loaded.push({...row, ...cut('src', source(img), source(img).startsWith('data:') ? 64 : 2048), width: img.naturalWidth, height: img.naturalHeight});
        continue;
      }
      row.reason = state;
      if (img.isConnected && !visible(img)) row.hidden = true;
      if (img.alt) Object.assign(row, cut('alt', img.alt, 120));
      missing.push(row);
    }
    const report = {images: held.items.length, loaded, missing};
    if (held.touched || held.stopped || (held.scroll && !restore)) report.interrupted_by = held.touched ? 'user' : 'tab_changed';
    report.scroll_status = !held.requested ? 'disabled' : !held.scroll ? 'unavailable' :
      !held.saved.size ? 'not_needed' : restore && !held.touched ? 'restored' : 'left_in_place';
    if (held.skipped) report.skipped = held.skipped;
    if (held.eager) report.started_lazy = held.eager;
    if (held.saved.size && restore && !held.touched) {
      for (const [box, [x, y]] of held.saved) box.scrollTo({left: x, top: y, behavior: 'instant'});
      report.scrolled_and_restored = true;
    } else if (held.saved.size) {
      report.left_scrolled = 'Tim used the tab during the pass, so its scroll position stays as it is';
    }
    if (missing.some(m => m.reason === 'no source')) {
      if (!held.requested) report.not_scrolled = 'Scrolling disabled by scroll=false';
      else if (!held.scroll) report.not_scrolled = 'Images are scrolled into view only in untouched tabs opened by this session';
      else if (held.stopped) report.not_scrolled = 'Scrolling stopped because Tim used the tab';
    }
    return report;
  };

  if (op === 'images_start') {
    if (window[key]) finish(window[key], true);
    let list;
    if (a.elements) list = a.elements.map(ref => resolve(ref) ?? null);
    else try { list = [...document.querySelectorAll(a.selector)]; } catch { throw Error('Invalid image selector'); }
    const limit = Math.min(200, a.limit ?? 60);
    // A card stands for its largest picture, usually the thumbnail rather than an avatar.
    const pick = el => {
      if (!el?.isConnected) return null;
      if (el.localName === 'img') return el;
      let best = null, area = -1;
      for (const img of el.querySelectorAll('img')) {
        const r = img.getBoundingClientRect();
        if (r.width * r.height > area) [best, area] = [img, r.width * r.height];
      }
      return best;
    };
    const items = list.slice(0, limit).map((el, i) => ({i, found: !!el?.isConnected, img: pick(el)}));
    let eager = 0;
    for (const {img} of items) {
      if (img?.loading === 'lazy' && status(img) !== 'loaded') {
        img.loading = 'eager';
        eager++;
      }
    }
    const held = {token: a.token, items, requested: a.scroll_requested ?? true, scroll: !!a.scroll, eager, skipped: Math.max(0, list.length - limit),
      saved: new Map(), visited: new Set()};
    if (held.scroll) {
      held.touch = event => { if (event.isTrusted) held.touched = true; };
      for (const type of inputs) addEventListener(type, held.touch, {capture: true, passive: true});
    }
    // The request finishes the pass itself. This only covers a lost request.
    held.timer = setTimeout(() => window[key] === held && finish(held, true), 70000);
    window[key] = held;
    return {images: items.length};
  }
  const held = window[key];
  if (!held || held.token !== a.token) throw Error('The page changed during the image pass');
  if (op === 'images_finish') return finish(held, !!a.restore);

  const until = performance.now() + a.budget;
  // The request checks the tab again before every step and may withdraw scrolling.
  if (held.scroll && (!a.scroll || held.touched)) held.stopped = true;
  if (held.scroll && !held.stopped) {
    for (const {img} of held.items) {
      if (!img?.isConnected || held.visited.has(img) || status(img) !== 'no source') continue;
      if (performance.now() >= until) return {done: false};
      if (held.touched) {
        held.stopped = true;
        break;
      }
      held.visited.add(img);
      if (!held.saved.size) held.saved.set(window, [scrollX, scrollY]);
      for (let n = img.parentElement ?? img.parentNode?.host; n && n !== document.documentElement;
        n = n.parentElement ?? n.parentNode?.host) {
        if (!held.saved.has(n) && (n.scrollHeight > n.clientHeight || n.scrollWidth > n.clientWidth))
          held.saved.set(n, [n.scrollLeft, n.scrollTop]);
      }
      img.scrollIntoView({block: 'center', inline: 'nearest', behavior: 'instant'});
      await frame();
      await frame();
      held.moved = true;
    }
    if (held.moved && !held.settled) {
      held.settled = true;
      // Site loaders often set the source shortly after an image comes into view.
      await sleep(Math.min(500, until - performance.now()));
    }
  }
  const pending = held.items.map(item => item.img).filter(img => img && status(img) === 'loading');
  const left = until - performance.now();
  if (pending.length && left > 0) {
    await Promise.race([sleep(left), Promise.all(pending.map(img => new Promise(done => {
      img.addEventListener('load', done, {once: true});
      img.addEventListener('error', done, {once: true});
    })))]);
  }
  return {done: held.items.every(({img}) => !img || status(img) !== 'loading')};
}
