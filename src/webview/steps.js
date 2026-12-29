// While a CSS animation runs on the page's main thread, Chromium restyles the page on every screen
// refresh, also when the animation moves in steps() and looks the same for many refreshes in a row.
// This holds such an animation at speed 0, which needs no refreshes, and moves it on when its next
// step is due, so the page shows the same steps at the same times. An animation the page controls
// from its own script goes back to Chromium.
(() => {
  const later = setTimeout, stop = clearTimeout, now = performance.now.bind(performance);
  const timeline = document.timeline;
  const inDocument = Document.prototype.getAnimations, onElement = Element.prototype.getAnimations;
  // Chromium's compositor runs these by itself and already skips the refreshes between steps.
  const COMPOSITED = /^(opacity|transform|translate|rotate|scale|filter|backdropFilter|clipPath)$/;
  const STEPS = /^steps\((\d+)[,)]/;
  const NOT_PROPERTIES = new Set(['offset', 'computedOffset', 'easing', 'composite']);
  const MAX_STEPS_PER_SECOND = 30, SETTLE_MS = 250, WATCH_MS = 1000, TOGETHER_MS = 4;
  const held = new Map(), waiting = new Set(), started = new Map(), skip = new WeakSet();
  let moveTimer = 0, lookTimer = 0, watchTimer = 0;

  // The animation's properties, each with its value and easing along the round.
  function tracksOf(effect) {
    const { iterations, iterationStart, duration } = effect.getTiming();
    if (iterations !== Infinity || iterationStart || !(duration > 0)) return;
    const tracks = new Map();
    for (const frame of effect.getKeyframes()) {
      for (const name in frame) {
        if (NOT_PROPERTIES.has(name)) continue;
        if (!tracks.has(name)) tracks.set(name, []);
        tracks.get(name).push({ at: frame.computedOffset, value: frame[name], easing: frame.easing });
      }
    }
    if (tracks.size) return tracks;
  }

  // The points in one round, from 0 to 1, where the picture can change. None when it can change
  // anywhere, or when the compositor runs the animation.
  function points(effect, tracks) {
    if ([...tracks.keys()].every(name => COMPOSITED.test(name))) return;
    const { easing, direction, duration } = effect.getTiming();
    const found = new Set([1]);
    const most = MAX_STEPS_PER_SECOND * duration / 1000;
    const add = (from, to, count) => {
      if (count <= most) for (let i = 0; i <= count; i++) found.add(from + (to - from) * i / count);
      return count <= most;
    };
    const whole = STEPS.exec(easing);
    if (whole) { if (!add(0, 1, +whole[1])) return; }
    else if (easing !== 'linear') return;
    else for (const track of tracks.values()) {
      if (track[0].at !== 0 || track.at(-1).at !== 1) return;
      for (let i = 1; i < track.length; i++) {
        const from = track[i - 1], to = track[i];
        const count = from.value === to.value ? [0, 1] : STEPS.exec(from.easing);
        if (!count || !add(from.at, to.at, +count[1])) return;
      }
    }
    if (direction !== 'normal') for (const at of [...found]) found.add(1 - at);
    const sorted = [...found].filter(at => at > 0).sort((a, b) => a - b);
    if (sorted.length <= most) return sorted;
  }

  // DevTools can slow a page's animations down; they follow Chromium's clock then, not this one.
  const clockRuns = () => Math.abs(timeline.currentTime - now()) < 200;

  function pointsOf({ effect }) {
    const tracks = effect && tracksOf(effect);
    return tracks && points(effect, tracks);
  }

  // Reads all the animations before it changes one: after a change, Chromium restyles the page for
  // the next read.
  function consider(animations) {
    const found = [];
    for (const animation of animations) {
      if (held.has(animation) || skip.has(animation)) continue;
      const at = animation.timeline === timeline && animation.playbackRate === 1 && pointsOf(animation);
      if (!at) { skip.add(animation); continue; }
      const { playState, startTime } = animation;
      if (playState === 'running' && !animation.pending && startTime !== null && clockRuns()) found.push([animation, at, startTime]);
      else if (playState !== 'idle') waiting.add(animation);
    }
    const time = now();
    for (const [animation, at, startTime] of found) {
      const entry = { at, start: startTime, startTime, set: animation.currentTime, moved: time, due: 0, round: 0 };
      aim(animation, entry, time);
      held.set(animation, entry);
    }
    for (const [animation] of found) animation.playbackRate = 0;
  }

  // Works out when the animation has to move next.
  function aim(animation, entry, time) {
    const { delay, duration } = animation.effect.getTiming();
    const rounds = (time - entry.start - delay) / duration, part = rounds - Math.floor(rounds);
    const next = entry.at.find(point => (point - part) * duration > .25) ?? 1 + entry.at[0];
    entry.round = Math.floor(rounds);
    entry.due = time + (next - part) * duration;
  }

  // Gives the animation back to Chromium, at the time it would have reached there.
  function letGo(animation, startTime) {
    held.delete(animation);
    animation.playbackRate = 1;
    if (startTime !== undefined) animation.startTime = startTime;
  }

  function release(animations) {
    const time = now(), ready = [];
    for (const animation of animations) {
      const entry = held.get(animation);
      if (!entry) continue;
      const moves = step(animation, entry, time);
      if (held.has(animation)) ready.push([animation, moves ? entry.start : undefined]);
    }
    for (const [animation, start] of ready) letGo(animation, start);
  }

  // Works out where a held animation is now, and whether it can go there.
  function step(animation, entry, time) {
    try { return follow(animation, entry, time); } catch { held.delete(animation); skip.add(animation); }
  }

  function follow(animation, entry, time) {
    const { playState, playbackRate, startTime, effect } = animation;
    if (playState === 'idle' || !effect) { held.delete(animation); return; }
    if (!Object.is(playbackRate, 0)) {
      // The page set a speed or, with -0, turned the animation around.
      held.delete(animation);
      skip.add(animation);
      if (playbackRate === 0) animation.playbackRate = -1;
      return;
    }
    if (playState !== 'running') { letGo(animation); waiting.add(animation); return; }
    if (animation.pending) { entry.due = time + 20; return; }
    if (Math.abs(animation.currentTime - entry.set) > 1 || !(effect.getTiming().duration > 0)) {
      // The page moved it, or left it nothing to show.
      letGo(animation);
      skip.add(animation);
      return;
    }
    if (startTime !== entry.startTime) {
      if (startTime === null || startTime < entry.moved - 20) { letGo(animation, startTime); skip.add(animation); return; }
      // Paused and running again since the last step.
      entry.startTime = startTime;
      entry.start = startTime - entry.set;
    }
    if (entry.due <= time + TOGETHER_MS) time = Math.max(time, entry.due + .5);
    const { round } = entry;
    aim(animation, entry, time);
    if (round !== entry.round) {
      entry.at = pointsOf(animation);
      if (!entry.at) { letGo(animation, entry.start); skip.add(animation); return; }
      aim(animation, entry, time);
    }
    entry.set = time - entry.start;
    entry.moved = time;
    return true;
  }

  function moveDue() {
    moveTimer = 0;
    if (!clockRuns()) { release([...held.keys()]); return; }
    const time = now(), ready = [];
    for (const [animation, entry] of held) {
      if (entry.due <= time + TOGETHER_MS && step(animation, entry, time)) ready.push([animation, entry]);
    }
    for (const [animation, { set }] of ready) animation.currentTime = set;
    plan();
  }

  function plan() {
    stop(moveTimer);
    moveTimer = 0;
    if (held.size) {
      let first = Infinity;
      for (const entry of held.values()) first = Math.min(first, entry.due);
      moveTimer = later(moveDue, Math.max(0, first - now()));
    }
    // Nothing tells a page that a paused animation runs again.
    if (waiting.size) watchTimer ||= later(checkWaiting, WATCH_MS);
  }

  function checkWaiting() {
    watchTimer = 0;
    if (document.hidden) return;
    const animations = [...waiting];
    waiting.clear();
    consider(animations.filter(animation => animation.playState !== 'paused' || !waiting.add(animation)));
    plan();
  }

  function checkStarted() {
    lookTimer = 0;
    if (document.hidden) return;
    const elements = [...started];
    started.clear();
    consider(new Set(elements.flatMap(([element, subtree]) =>
      element ? onElement.call(element, { subtree }) : inDocument.call(document))));
    plan();
  }

  function checkSoon(element, subtree) {
    started.set(element, subtree || started.get(element) || false);
    lookTimer ||= later(checkStarted, SETTLE_MS);
  }

  addEventListener('animationstart', event => {
    if (event.isTrusted) checkSoon(event.target, event.pseudoElement !== '');
  }, { capture: true, passive: true });
  addEventListener('visibilitychange', () => {
    if (!document.hidden) { checkSoon(null); return; }
    release([...held.keys()]);
    waiting.clear();
    started.clear();
    for (const timer of [moveTimer, lookTimer, watchTimer]) stop(timer);
    moveTimer = lookTimer = watchTimer = 0;
  }, true);
})();
