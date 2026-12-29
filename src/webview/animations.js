// Chromium redraws a page on every screen refresh while an endless CSS animation runs, also when
// nobody can see a change. This holds two kinds of them at speed 0, which needs no refreshes:
// - `steps`, the screen's refresh rate: ones that move in steps(). They move on when their next
//   step is due, so the page shows the same steps at the same times.
// - `unseen`: ones on an element out of view. They move on once a round, and run normally again
//   just before the element scrolls into view.
// An animation the page controls from its own script goes back to Chromium.
((steps, unseen) => {
  const later = setTimeout, stop = clearTimeout, now = performance.now.bind(performance);
  const timeline = document.timeline, styleOf = getComputedStyle, Observer = IntersectionObserver;
  const inDocument = Document.prototype.getAnimations, onElement = Element.prototype.getAnimations;
  const findAll = Document.prototype.querySelectorAll;
  // Chromium's compositor moves these by itself, also while the page's scripts are busy. Between
  // steps it draws nothing, but still wakes up on every refresh.
  const COMPOSITED = /^(opacity|transform|translate|rotate|scale|filter|backdropFilter|clipPath)$/;
  // These change nothing outside the element's own box.
  const OWN_BOX = /^(background(PositionX|PositionY|Color|Size|Image)|border(Top|Right|Bottom|Left)Color|outlineColor|boxShadow)$/;
  // These also change what is inside the element.
  const CONTENT = /^(opacity|color|visibility|rotate|fill|stroke|strokeDasharray|strokeDashoffset|strokeWidth)$/;
  const TURN = /^(none|rotateZ?\([^()]*\))$/;
  // Drawings in these show wherever something refers to them.
  const DEFINITION = /^(defs|symbol|clipPath|mask|pattern|marker|linearGradient|radialGradient|filter)$/;
  const STEPS = /^steps\((\d+)[,)]/;
  const NOT_PROPERTIES = new Set(['offset', 'computedOffset', 'easing', 'composite']);
  // A step from here costs what about six of those wake-ups do.
  const MAX_COMPOSITED_STEPS_PER_SECOND = steps / 6, LATE_MS = 50, CALM_MS = 3000;
  const MAX_STEPS_PER_SECOND = 30, SETTLE_MS = 250, WATCH_MS = 1000, TOGETHER_MS = 4, UNSEEN_MS = 250, RECHECK_MS = 5000;
  const held = new Map(), waiting = new Set(), started = new Map(), skip = new WeakSet();
  // The animations of each watched element, and the elements out of view.
  const watched = new WeakMap(), away = new WeakSet();
  let moveTimer = 0, lookTimer = 0, watchTimer = 0, calmFrom = 0, observer;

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
  // anywhere or too often.
  function points(effect, tracks, perSecond) {
    if (!steps) return;
    const { easing, direction, duration } = effect.getTiming();
    const found = new Set([1]);
    const most = perSecond * duration / 1000;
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

  // Whether nothing inside the element shows outside it. The page's own overflow is the window's,
  // and inline text has none.
  function clips(element) {
    const { overflow, display } = styleOf(element);
    return !overflow.includes('visible') && element !== document.body && element !== document.documentElement
      && (element.tagName === 'svg' || /^(inline-)?(block|flex|grid)$|^(flow-root|list-item|table-cell)$/.test(display));
  }

  // Whether another drawing can show this part as well.
  const copied = ({ id }) => [...findAll.call(document, 'use, feImage')].some(({ href }) => href.baseVal.endsWith(`#${id}`));

  // The element that shows everything the animation changes. None when the change can show elsewhere.
  function boxOf(effect, tracks) {
    const { target, pseudoElement } = effect, names = [...tracks.keys()];
    if (!unseen || !target?.isConnected || target === document.body || target === document.documentElement) return;
    if (pseudoElement && !/^::(before|after)$/.test(pseudoElement)) return;
    let svg = target.closest('svg');
    while (svg?.parentElement?.closest('svg')) svg = svg.parentElement.closest('svg');
    if (svg) {
      for (let part = target; part; part = part === svg ? null : part.parentElement) {
        if (DEFINITION.test(part.tagName) || part.id && copied(part)) return;
      }
      if (!clips(svg)) return;
    }
    // Everything a box that clips has inside stays inside.
    const alone = !!pseudoElement || !target.firstElementChild;
    const outer = pseudoElement ? target : alone && target.parentElement;
    const { position } = styleOf(target, pseudoElement);
    const inside = position !== 'fixed' && outer && (position !== 'absolute' || styleOf(outer).position !== 'static');
    if (pseudoElement && !inside) return;
    if (names.every(name => OWN_BOX.test(name)
      || (alone || svg) && (CONTENT.test(name)
        || name === 'transform' && tracks.get(name).every(({ value }) => TURN.test(value))))) return svg || target;
    const frame = svg && svg !== target ? svg : inside && clips(outer) && outer;
    if (frame && !names.some(name => name.startsWith('--'))) return frame;
  }

  function watch(box, animation) {
    if (!watched.has(box)) {
      watched.set(box, new Set());
      // Chromium tells of a change with the next frame, so the margins leave it time.
      observer ??= new Observer(look, { rootMargin: '100px', scrollMargin: '100px' });
      observer.observe(box);
    }
    watched.get(box).add(animation);
  }

  function look(entries) {
    const changed = [];
    for (const { target, isIntersecting, boundingClientRect: { width, height } } of entries) {
      const gone = !isIntersecting && width > 0 && height > 0;
      if (gone === away.has(target)) continue;
      if (gone) away.add(target); else away.delete(target);
      const animations = watched.get(target) ?? new Set();
      for (const animation of animations) {
        if (animation.playState === 'idle') animations.delete(animation); else changed.push(animation);
      }
    }
    release(changed);
    consider(changed);
    plan();
  }

  // DevTools can slow a page's animations down; they follow Chromium's clock then, not this one.
  // Chromium's stands still between two frames, which can take long on a busy page.
  const clockRuns = () => Math.abs(timeline.currentTime - now()) < 2000;

  // When the animation has to move: `at` which points of a round, or not at all as long as it is
  // in view. `composited` is how many steps a second that takes from Chromium's compositor. Nothing
  // when Chromium always has to run it.
  function planFor(animation) {
    const { effect } = animation, tracks = effect && tracksOf(effect);
    if (!tracks) return;
    const composited = [...tracks.keys()].every(name => COMPOSITED.test(name));
    const at = points(effect, tracks, composited ? MAX_COMPOSITED_STEPS_PER_SECOND : MAX_STEPS_PER_SECOND);
    const box = boxOf(effect, tracks);
    if (box) watch(box, animation);
    if (away.has(box)) return { at: [1], every: UNSEEN_MS, composited: 0 };
    if (at || box) return { at, every: 0, composited: at && composited ? at.length * 1000 / effect.getTiming().duration : 0 };
  }

  // Reads all the animations before it changes one: after a change, Chromium restyles the page for
  // the next read.
  function consider(animations) {
    const found = [];
    for (const animation of animations) {
      if (held.has(animation) || skip.has(animation)) continue;
      const next = animation.timeline === timeline && animation.playbackRate === 1 && planFor(animation);
      if (!next) { skip.add(animation); continue; }
      if (!next.at) continue;
      const { playState, startTime } = animation;
      if (playState === 'running' && !animation.pending && startTime !== null && clockRuns()) found.push([animation, next, startTime]);
      else if (playState !== 'idle') waiting.add(animation);
    }
    const time = now(), taken = [];
    // The compositor's own are only worth taking all together.
    const composited = [...held.values(), ...found.map(([, next]) => next)].reduce((sum, next) => sum + next.composited, 0);
    const leave = composited > MAX_COMPOSITED_STEPS_PER_SECOND || time < calmFrom || document.readyState !== 'complete';
    for (const [animation, next, startTime] of found) {
      if (leave && next.composited) { waiting.add(animation); continue; }
      const entry = { ...next, start: startTime, startTime, set: animation.currentTime, moved: time, checked: time, due: 0, round: 0 };
      aim(animation, entry, time);
      held.set(animation, entry);
      taken.push(animation);
    }
    for (const animation of taken) animation.playbackRate = 0;
    if (leave) giveBack();
  }

  // Lets the compositor run its own animations again until the next look.
  function giveBack() {
    const own = [...held].filter(([, { composited }]) => composited).map(([animation]) => animation);
    release(own);
    for (const animation of own) waiting.add(animation);
  }

  // Works out when the animation has to move next.
  function aim(animation, entry, time) {
    const { delay, duration } = animation.effect.getTiming();
    const rounds = (time - entry.start - delay) / duration, part = rounds - Math.floor(rounds);
    const next = entry.at.find(point => (point - part) * duration > .25) ?? 1 + entry.at[0];
    entry.round = Math.floor(rounds);
    entry.due = time + (next - part) * duration;
    if (entry.every) entry.due = Math.ceil(entry.due / entry.every) * entry.every;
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
    if (round !== entry.round && (!entry.every || time - entry.checked > RECHECK_MS)) {
      const next = planFor(animation);
      if (!next?.at) { letGo(animation, entry.start); if (!next) skip.add(animation); return; }
      Object.assign(entry, next, { checked: time });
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
    // The page's scripts kept this from running. The compositor would have moved on meanwhile.
    if ([...held.values()].some(({ composited, due }) => composited && time > due + LATE_MS)) {
      calmFrom = time + CALM_MS;
      giveBack();
    }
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
})
