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

  // The points in one round, from 0 to 1, where the picture can change. None when it can change
  // anywhere, or when the compositor runs the animation.
  function points(effect) {
    const { easing, iterations, iterationStart, direction, duration } = effect.getTiming();
    if (iterations !== Infinity || iterationStart || !(duration > 0)) return;
    const found = new Set([1]), tracks = new Map();
    const add = (from, to, steps) => {
      for (let i = 0; i <= steps; i++) found.add(from + (to - from) * i / steps);
    };
    let main = false;
    for (const frame of effect.getKeyframes()) {
      for (const name in frame) {
        if (NOT_PROPERTIES.has(name)) continue;
        main ||= !COMPOSITED.test(name);
        if (!tracks.has(name)) tracks.set(name, []);
        tracks.get(name).push({ at: frame.computedOffset, value: frame[name], easing: frame.easing });
      }
    }
    if (!main) return;
    const whole = STEPS.exec(easing);
    if (whole) add(0, 1, +whole[1]);
    else if (easing !== 'linear') return;
    else for (const track of tracks.values()) {
      if (track[0].at !== 0 || track.at(-1).at !== 1) return;
      for (let i = 1; i < track.length; i++) {
        const from = track[i - 1], to = track[i];
        const steps = from.value === to.value ? [0, 1] : STEPS.exec(from.easing);
        if (!steps) return;
        add(from.at, to.at, +steps[1]);
      }
    }
    if (direction !== 'normal') for (const at of [...found]) found.add(1 - at);
    const sorted = [...found].filter(at => at > 0).sort((a, b) => a - b);
    if (sorted.length * 1000 / duration <= MAX_STEPS_PER_SECOND) return sorted;
  }

  // DevTools can slow a page's animations down; they follow Chromium's clock then, not this one.
  const clockRuns = () => Math.abs(timeline.currentTime - now()) < 200;

  function consider(animation) {
    if (held.has(animation) || skip.has(animation)) return;
    const { effect, playState } = animation;
    const at = animation.timeline === timeline && animation.playbackRate === 1 && effect && points(effect);
    if (!at) { skip.add(animation); return; }
    if (playState === 'running' && !animation.pending && clockRuns()) hold(animation, at);
    else if (playState !== 'idle') waiting.add(animation);
  }

  function hold(animation, at) {
    const { startTime } = animation;
    const entry = { at, start: startTime, startTime, set: animation.currentTime, moved: now(), due: 0, round: 0 };
    animation.playbackRate = 0;
    held.set(animation, entry);
    aim(animation, entry, entry.moved);
  }

  // Works out when the next step is due.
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
    const running = animation.playState === 'running' && !animation.pending;
    animation.playbackRate = 1;
    if (running) animation.startTime = startTime;
  }

  function move(animation, entry, time) {
    const { playState, playbackRate, startTime } = animation;
    if (playState === 'idle' || !animation.effect) { held.delete(animation); return; }
    if (!Object.is(playbackRate, 0)) {
      // The page set a speed or, with -0, turned the animation around.
      held.delete(animation);
      skip.add(animation);
      if (playbackRate === 0) animation.playbackRate = -1;
      return;
    }
    if (playState !== 'running') { letGo(animation); waiting.add(animation); return; }
    if (animation.pending) { entry.due = time + 20; return; }
    if (Math.abs(animation.currentTime - entry.set) > 1) {
      // The page moved it.
      held.delete(animation);
      skip.add(animation);
      animation.playbackRate = 1;
      return;
    }
    if (startTime !== entry.startTime) {
      if (startTime === null || startTime < entry.moved - 20) { skip.add(animation); letGo(animation, startTime); return; }
      // Paused and running again since the last step.
      entry.startTime = startTime;
      entry.start = startTime - entry.set;
    }
    time = Math.max(time, entry.due + .5);
    const round = entry.round;
    aim(animation, entry, time);
    if (round !== entry.round) {
      entry.at = points(animation.effect);
      if (!entry.at) { skip.add(animation); letGo(animation, entry.start); return; }
      aim(animation, entry, time);
    }
    animation.currentTime = entry.set = time - entry.start;
    entry.moved = time;
  }

  function moveDue() {
    moveTimer = 0;
    if (!clockRuns()) { letAllGo(); return; }
    const time = now();
    for (const [animation, entry] of held) {
      if (entry.due > time + TOGETHER_MS) continue;
      try { move(animation, entry, time); } catch { held.delete(animation); skip.add(animation); }
    }
    plan();
  }

  function letAllGo() {
    for (const [animation, entry] of held) {
      try { move(animation, entry, now()); if (held.has(animation)) letGo(animation, entry.start); } catch {}
    }
    held.clear();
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
    if (waiting.size) watchTimer ||= later(watch, WATCH_MS);
  }

  function watch() {
    watchTimer = 0;
    if (document.hidden) return;
    const animations = [...waiting];
    waiting.clear();
    for (const animation of animations) if (animation.playState === 'paused') waiting.add(animation); else consider(animation);
    plan();
  }

  function look() {
    lookTimer = 0;
    if (document.hidden) return;
    const elements = [...started];
    started.clear();
    for (const [element, subtree] of elements) {
      for (const animation of element ? onElement.call(element, { subtree }) : inDocument.call(document)) consider(animation);
    }
    plan();
  }

  function lookSoon(element, subtree) {
    started.set(element, subtree || started.get(element) || false);
    lookTimer ||= later(look, SETTLE_MS);
  }

  addEventListener('animationstart', event => {
    if (event.isTrusted) lookSoon(event.target, event.pseudoElement !== '');
  }, { capture: true, passive: true });
  addEventListener('visibilitychange', () => {
    if (!document.hidden) { lookSoon(null); return; }
    letAllGo();
    waiting.clear();
    started.clear();
    for (const timer of [moveTimer, lookTimer, watchTimer]) stop(timer);
    moveTimer = lookTimer = watchTimer = 0;
  }, true);
})();
