// Agent tabs only. A finished player never hands the site its ended event, so the
// site's autoplay cannot move an idle agent tab on to other videos. Tachyon turns
// this off for good once the user uses the tab. Costs one listener, no timers.
(() => {
  const key = Symbol.for('tachyon.ended.v1');
  if (window[key]) return;
  function hold(event) {
    if (!(event.target instanceof HTMLMediaElement)) return;
    event.stopImmediatePropagation();
    event.target.pause();
  }
  addEventListener('ended', hold, true);
  window[key] = {off() { removeEventListener('ended', hold, true); }};
})();
