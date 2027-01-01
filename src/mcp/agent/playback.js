// Keep only a weak reference across the two probes. The signed URL never leaves the page.
async ({selector, token, begin, interval}) => {
  const key = Symbol.for('tachyon.playback.v1');
  if (!begin) {
    const current = window[key];
    if (current?.token !== token) return {changed:true};
    delete window[key];
    return current.report();
  }
  const page = location.href;
  const target = selector && document.querySelector(selector);
  const players = [...document.querySelectorAll('video,audio')];
  const el = target instanceof HTMLMediaElement ? target :
    players.find(p=>!p.paused && !p.ended) ?? players[0];
  if (!el) return false;
  const snapshot = player => {
    const r = player.getBoundingClientRect();
    const x = r.x + r.width / 2, y = r.y + r.height / 2;
    const visible = r.width > 0 && r.height > 0 && x >= 0 && x < innerWidth && y >= 0 && y < innerHeight;
    const hit = visible && document.elementFromPoint(x,y);
    const dialog = hit && hit.closest('dialog[open],[role="dialog"],[aria-modal="true"]');
    return {time:player.currentTime,paused:player.paused,ready_state:player.readyState,
      rate:player.playbackRate,ended:player.ended,center_in_view:visible,
      dialog_over_player:Boolean(dialog && !dialog.contains(player))};
  };
  // Give a loading player one sampling interval to advance. Paused and
  // non-media pages are still valid visual captures.
  const before = el.currentTime;
  if ((!el.paused || el.networkState === 2) && !el.ended && !el.error && el.readyState < 3) {
    await new Promise(resolve=>{
      const timer = setTimeout(finish,interval);
      function finish() {
        clearTimeout(timer);
        for (const event of ['timeupdate','pause','error']) el.removeEventListener(event,onChange);
        resolve();
      }
      function onChange() {
        if (el.currentTime !== before || el.paused || el.error) finish();
      }
      for (const event of ['timeupdate','pause','error']) el.addEventListener(event,onChange);
    });
  }
  const start = snapshot(el);
  const keep = (ref,src,url) => () => {
    const player = ref.deref();
    if (!player?.isConnected || player.currentSrc !== src || location.href !== url)
      return {start,changed:true};
    const end = snapshot(player);
    return {start,end,advanced_seconds:end.time-start.time};
  };
  window[key] = {token,samePage:()=>location.href === page,report:keep(new WeakRef(el),el.currentSrc,location.href)};
  return true;
}
