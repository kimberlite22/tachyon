import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const script = readFileSync(new URL('../src/webview/animations.js', import.meta.url), 'utf8');

// A page with the parts of Web Animations the script uses, on a clock the test moves.
function page({steps = 240, unseen = true} = {}) {
  let time = 0, timers = [], ids = 0, refreshes = 0, restyles = 0, dirty = false, observer;
  const listeners = {}, animations = [];
  const timeline = {behind: 0, get currentTime() { return time - this.behind; }};

  class Animation {
    #rate = 1; #start = time; #held = null; #paused = false;
    constructor(timing, keyframes) {
      this.timing = {delay: 0, iterations: Infinity, iterationStart: 0, direction: 'normal', easing: 'linear', ...timing};
      this.keyframes = keyframes;
      this.timeline = timeline;
      this.pending = false;
      this.effect = {getTiming: () => ({...this.timing}), getKeyframes: () => this.keyframes};
      animations.push(this);
      this.rounds = 0;
    }
    get currentTime() { return this.#held ?? (time - this.#start) * this.#rate; }
    set currentTime(value) {
      dirty = true;
      if (this.#held !== null || this.#rate === 0) this.#held = value;
      else this.#start = time - value / this.#rate;
    }
    get playbackRate() { return this.#rate; }
    set playbackRate(rate) {
      dirty = true;
      const at = this.currentTime;
      this.#rate = rate;
      if (this.#paused || rate === 0) this.#held = at;
      else { this.#held = null; this.#start = time - at / rate; }
    }
    get startTime() { return this.#paused ? null : this.#start; }
    set startTime(value) { this.#start = value; if (this.#rate !== 0) this.#held = null; }
    get playState() {
      // Chromium brings the page's style up to date to answer.
      if (dirty) { restyles++; dirty = false; }
      return this.gone ? 'idle' : this.#paused ? 'paused' : 'running';
    }
    css(state) {
      if (state === 'paused') { this.#held = this.currentTime; this.#paused = true; return; }
      this.#paused = false;
      this.#start = this.#rate === 0 ? time : time - this.#held / this.#rate;
      if (this.#rate !== 0) this.#held = null;
    }
  }

  class Element {
    style = {position: 'static', overflow: 'visible', display: 'block'};
    isConnected = true;
    constructor(tag = 'div', parent = null, id = '') { Object.assign(this, {tagName: tag, parentElement: parent, id, firstElementChild: null}); }
    closest(tag) { return this.tagName === tag ? this : this.parentElement?.closest(tag) ?? null; }
    getAnimations() { return animations.filter(a => a.element === this); }
  }
  class IntersectionObserver {
    boxes = [];
    constructor(tell) { this.tell = tell; observer = this; }
    observe(box) { this.boxes.push(box); }
  }
  const uses = [];
  class Document {
    getAnimations() { return animations.filter(a => !a.gone); }
    querySelectorAll() { return uses; }
  }
  const document = Object.assign(new Document(), {timeline, hidden: false, readyState: 'complete'});
  runInNewContext(`(${script})(${steps}, ${unseen})`, {
    document, Document, Element, IntersectionObserver, getComputedStyle: (element, pseudo) => pseudo ? element.pseudo : element.style, performance: {now: () => time},
    setTimeout: (run, delay) => { timers.push({id: ++ids, at: time + Math.max(1, delay), run}); return ids; },
    clearTimeout: id => { timers = timers.filter(timer => timer.id !== id); },
    addEventListener: (type, listener) => { listeners[type] = listener; },
  });

  return {
    document,
    refreshes: () => refreshes,
    restyles: () => restyles,
    timers: () => timers.length,
    use: href => uses.push({href: {baseVal: href}}),
    Element,
    watched: () => observer?.boxes ?? [],
    animate(timing, keyframes, element = new Element(), pseudoElement = null) {
      const animation = new Animation(timing, keyframes);
      animation.element = element;
      Object.assign(animation.effect, {target: element, pseudoElement});
      listeners.animationstart({isTrusted: true, target: element, pseudoElement: pseudoElement ?? ''});
      return animation;
    },
    scroll(inView, target, size = 10) {
      observer.tell([{target, isIntersecting: inView, boundingClientRect: {width: size, height: size}}]);
    },
    // The page's own script runs that long, so no timer can.
    block(ms) { time += ms; },
    show(visible) { document.hidden = !visible; listeners.visibilitychange({}); },
    run(ms, each = () => {}) {
      for (const end = time + ms; time < end;) {
        time++;
        for (const timer of timers.filter(timer => timer.at <= time)) {
          if (!timers.includes(timer)) continue;
          timers.splice(timers.indexOf(timer), 1);
          timer.run();
        }
        if (animations.some(a => a.playState === 'running' && a.playbackRate !== 0)) refreshes++;
        each(time);
      }
    },
  };
}

const frames = (easing, property = 'backgroundPositionX', values = ['0px', '100px']) => values.map((value, i) =>
  ({computedOffset: i / (values.length - 1), offset: null, composite: 'auto', easing, [property]: value}));

// Which step an animation shows after `at` ms.
function step(at, {duration, delay = 0, direction = 'normal'}, steps) {
  const rounds = (at - delay) / duration;
  let part = rounds - Math.floor(rounds);
  if (direction === 'reverse' || (direction === 'alternate' && Math.floor(rounds) % 2)) part = 1 - part;
  return Math.floor(part * steps + 1e-9);
}

test('a held animation shows the same steps at the same times without a refresh in between', () => {
  for (const [timing, steps] of [
    [{duration: 2200}, 30], [{duration: 1000, delay: -300}, 4], [{duration: 1500, direction: 'alternate'}, 7],
    [{duration: 900, direction: 'reverse'}, 5], [{duration: 60000}, 60],
  ]) {
    const tab = page(), animation = tab.animate(timing, frames(`steps(${steps})`));
    tab.run(1000);
    assert.equal(animation.playbackRate, 0, JSON.stringify(timing));
    const before = tab.refreshes();
    let wrong = 0, moves = 0, last = null;
    tab.run(20000, time => {
      const shown = step(animation.currentTime, timing, steps);
      if (shown !== step(time, timing, steps)) wrong++;
      if (shown !== last) moves++;
      last = shown;
    });
    assert.equal(tab.refreshes(), before);
    assert.ok(wrong <= moves * 4, `${JSON.stringify(timing)}: ${wrong} ms wrong in ${moves} steps`);
    animation.gone = true;
    tab.run(61000);
    assert.equal(tab.timers(), 0, 'a timer runs for a page without animations');
  }
});

test('only stepped animations are held', () => {
  const cases = [
    [true, {duration: 1000}, frames('steps(4, start)')],
    [true, {duration: 1000, easing: 'steps(10)'}, frames('linear')],
    [true, {duration: 1000}, frames('linear', 'color', ['red', 'red'])],
    [false, {duration: 1000}, frames('linear')],
    [false, {duration: 1000}, frames('steps(60)')],
    [true, {duration: 1000}, frames('steps(4)', 'opacity', ['0', '1'])],
    [true, {duration: 1000}, frames('steps(4)', 'transform', ['none', 'rotate(1turn)'])],
    [false, {duration: 1000}, frames('linear', 'transform', ['none', 'rotate(1turn)'])],
    [false, {duration: 1000, iterations: 3}, frames('steps(4)')],
    [false, {duration: 'auto'}, frames('steps(4)')],
    [false, {duration: 1000}, frames('steps(4)').slice(1)],
  ];
  for (const [held, timing, keyframes] of cases) {
    const tab = page(), animation = tab.animate(timing, keyframes);
    tab.run(3000);
    assert.equal(animation.playbackRate, held ? 0 : 1, JSON.stringify([timing, keyframes]));
  }
});

const pulse = tab => tab.animate({duration: 1000}, frames('steps(9)', 'opacity', ['0', '1']));
const isHeld = animation => animation.playbackRate === 0;

test("Chromium's compositor keeps its own while a page loads or its scripts are busy", () => {
  const tab = page(), animation = pulse(tab), other = tab.animate({duration: 1000}, frames('steps(9)'));
  tab.document.readyState = 'interactive';
  tab.run(3000);
  assert.deepEqual([animation, other].map(isHeld), [false, true]);
  tab.document.readyState = 'complete';
  tab.run(1100);
  assert.deepEqual([animation, other].map(isHeld), [true, true]);
  tab.block(300);
  tab.run(2);
  assert.deepEqual([animation, other].map(isHeld), [false, true]);
  assert.ok(Math.abs(animation.currentTime - 4402) < 1, String(animation.currentTime));
  tab.run(2000);
  assert.equal(isHeld(animation), false);
  tab.run(2100);
  assert.equal(isHeld(animation), true);
});

test('the compositor keeps its own when holding them would cost more', () => {
  // Ten steps a second each. The slower the screen, the less a held one saves.
  for (const [hz, most] of [[240, 4], [120, 2], [60, 1], [50, 0]]) {
    const tab = page({steps: hz}), animations = Array.from({length: most}, () => pulse(tab));
    const other = tab.animate({duration: 1000}, frames('steps(9)'));
    tab.run(3000);
    assert.ok(animations.every(isHeld), `${hz} Hz`);
    const last = pulse(tab);
    tab.run(3000);
    assert.ok(![...animations, last].some(isHeld), `${hz} Hz, one more`);
    assert.ok(isHeld(other));
    last.gone = true;
    tab.run(1100);
    assert.ok(animations.every(isHeld), `${hz} Hz, one less`);
  }
});

test('pausing and resuming goes on from the same place', () => {
  for (const pause of [30, 5000]) {
    const tab = page(), timing = {duration: 1000}, animation = tab.animate(timing, frames('steps(4)'));
    tab.run(2300);
    animation.css('paused');
    const stopped = animation.currentTime;
    tab.run(pause);
    assert.equal(animation.currentTime, stopped);
    animation.css('running');
    let least = Infinity, most = -Infinity;
    tab.run(3000, () => {
      const jump = animation.currentTime - stopped;
      least = Math.min(least, jump); most = Math.max(most, jump);
    });
    assert.ok(least >= 0 && most > 2700 && most <= 3001, `${pause}: ${least} to ${most}`);
    assert.equal(animation.playbackRate, 0, 'not held again');
  }
});

test('an animation the page takes over keeps what the page set', () => {
  const tab = page(), timing = {duration: 1000};
  const [faster, seeked, synced, turned] = [0, 0, 0, 0].map(() => tab.animate(timing, frames('steps(4)')));
  tab.run(2300);
  faster.playbackRate = 2;
  seeked.currentTime = 100;
  synced.startTime = 500;
  turned.playbackRate = -0;
  tab.run(1000);
  assert.equal(faster.playbackRate, 2);
  assert.equal(seeked.playbackRate, 1);
  assert.ok(seeked.currentTime > 800 && seeked.currentTime < 1101);
  assert.equal(turned.playbackRate, -1);
  assert.equal(synced.playbackRate, 1);
  assert.equal(synced.currentTime, 2800);
});

test('a hidden page runs no timers and gets its animations back at the right time', () => {
  const tab = page(), animation = tab.animate({duration: 1000}, frames('steps(4)'));
  tab.run(1100);
  assert.equal(animation.playbackRate, 0);
  tab.show(false);
  assert.equal(tab.timers(), 0);
  assert.equal(animation.playbackRate, 1);
  assert.equal(Math.round(animation.currentTime), 1100);
  tab.run(5000);
  assert.equal(tab.timers(), 0);
  tab.show(true);
  tab.run(500);
  assert.equal(animation.playbackRate, 0);
  assert.equal(step(animation.currentTime, {duration: 1000}, 4), step(6600, {duration: 1000}, 4));
});

test('a changed speed or shape takes effect by the next round', () => {
  const tab = page(), slower = tab.animate({duration: 1000}, frames('steps(4)'));
  const smooth = tab.animate({duration: 1000}, frames('steps(4)'));
  tab.run(1100);
  slower.timing.duration = 4000;
  smooth.keyframes = frames('linear');
  tab.run(1500);
  assert.equal(slower.playbackRate, 0);
  assert.equal(step(slower.currentTime, {duration: 4000}, 4), step(2600, {duration: 4000}, 4));
  assert.equal(smooth.playbackRate, 1);
  assert.equal(Math.round(smooth.currentTime), 2600);
});

test('an endless animation rests out of view and comes back where it would have been', () => {
  const tab = page(), timing = {duration: 1500}, animation = tab.animate(timing, frames('ease-in-out'));
  tab.run(1000);
  assert.equal(animation.playbackRate, 1);
  tab.scroll(true, animation.element);
  assert.equal(animation.playbackRate, 1);
  tab.scroll(false, animation.element);
  assert.equal(animation.playbackRate, 0);
  const before = tab.refreshes(), rounds = new Set();
  let late = 0;
  tab.run(15000, time => {
    rounds.add(Math.floor(animation.currentTime / 1500));
    if (Math.floor(animation.currentTime / 1500) !== Math.floor(time / 1500)) late++;
  });
  assert.equal(tab.refreshes(), before);
  // The page still gets every animationiteration event, at most a quarter of a second late.
  assert.equal(rounds.size, 11);
  assert.ok(late <= 10 * 255, `${late} ms late in ten rounds`);
  tab.run(700);
  tab.scroll(true, animation.element);
  assert.equal(animation.playbackRate, 1);
  assert.ok(Math.abs(animation.currentTime - 16700) < 1, String(animation.currentTime));
  assert.equal(tab.timers(), 0);
});

test('a stepped animation goes between its steps, a rest and its steps again', () => {
  const tab = page(), timing = {duration: 1000}, animation = tab.animate(timing, frames('steps(10)'));
  const moves = ms => { const seen = new Set(); tab.run(ms, () => seen.add(animation.currentTime)); return seen.size; };
  tab.run(500);
  assert.ok(moves(5000) >= 49);
  tab.scroll(false, animation.element);
  assert.ok(moves(5000) <= 7);
  tab.scroll(true, animation.element);
  assert.ok(moves(5000) >= 49);
  assert.equal(step(animation.currentTime, timing, 10), step(15500, timing, 10));
});

test('only animations whose whole change is out of view with their element rest', () => {
  const smooth = (property, values) => frames('linear', property, values);
  const slide = smooth('transform', ['translate(-100%)', 'translate(100%)']);
  const cases = [
    [true, {}, smooth('backgroundPositionX')],
    [true, {}, smooth('opacity', ['0', '1'])],
    [true, {}, smooth('transform', ['none', 'rotate(360deg)'])],
    [false, {}, smooth('transform', ['translateX(-100vw)', 'translateX(100vw)'])],
    [false, {}, smooth('left')],
    [false, {}, smooth('--angle')],
    [false, {iterations: 2}, smooth('backgroundPositionX')],
    // Children can show outside the element.
    [true, {}, smooth('backgroundPositionX'), {firstElementChild: {}}],
    [false, {}, smooth('opacity', ['0', '1']), {firstElementChild: {}}],
    [true, {}, smooth('backgroundPositionX'), {pseudo: {position: 'relative'}}, '::after'],
    [false, {}, smooth('backgroundPositionX'), {pseudo: {position: 'absolute'}}, '::after'],
    [true, {}, smooth('backgroundPositionX'), {pseudo: {position: 'absolute'}, style: {position: 'relative'}}, '::after'],
    [false, {}, smooth('backgroundPositionX'), {pseudo: {position: 'fixed'}}, '::before'],
    // A box that clips hides all of a shine that slides through it.
    [true, {}, slide, {pseudo: {position: 'static'}, style: {position: 'static', overflow: 'hidden'}}, '::after'],
    [true, {}, slide, {pseudo: {position: 'absolute'}, style: {position: 'relative', overflow: 'hidden'}}, '::after'],
    [false, {}, slide, {pseudo: {position: 'absolute'}, style: {position: 'static', overflow: 'hidden'}}, '::after'],
    [false, {}, slide, {pseudo: {position: 'static'}, style: {position: 'static', overflow: 'visible'}}, '::after'],
    [false, {}, slide, {pseudo: {position: 'static'}, style: {position: 'static', overflow: 'visible clip'}}, '::after'],
  ];
  for (const [rests, timing, keyframes, about = {}, pseudo] of cases) {
    const tab = page(), element = new tab.Element();
    const {style, ...rest} = about;
    Object.assign(element, rest);
    Object.assign(element.style, style);
    const animation = tab.animate({duration: 1000, ...timing}, keyframes, element, pseudo);
    tab.run(1000);
    if (tab.watched().includes(element)) tab.scroll(false, element);
    assert.equal(animation.playbackRate, rests ? 0 : 1, JSON.stringify([timing, keyframes, about]));
  }
});

test('animations stay held on a page with slow frames, but not once DevTools slows them down', () => {
  const tab = page(), animation = tab.animate({duration: 1000}, frames('steps(4)'));
  tab.document.timeline.behind = 700;
  tab.run(1000);
  assert.equal(animation.playbackRate, 0);
  tab.document.timeline.behind = 2500;
  tab.run(1000);
  assert.equal(animation.playbackRate, 1);
});

test('a part of a drawing rests with the drawing, unless another one can show it', () => {
  for (const [rests, overflow, id, tag = 'g', use = '#other'] of [
    [true, 'hidden', ''], [false, 'visible', ''], [true, 'hidden', 'dot'], [false, 'hidden', 'dot', 'g', '#dot'],
    [false, 'hidden', 'dot', 'g', 'https://example.com/#dot'], [false, 'hidden', '', 'symbol'], [false, 'hidden', 'cut', 'clipPath'],
  ]) {
    const tab = page(), svg = new tab.Element('svg'), group = new tab.Element(tag, svg, id);
    tab.use(use);
    svg.style.overflow = overflow;
    const animation = tab.animate({duration: 1000}, frames('linear', 'transform', ['none', 'translate(9px)']), new tab.Element('circle', group));
    tab.run(1000);
    if (rests) tab.scroll(false, svg); else assert.equal(tab.watched().length, 0);
    assert.equal(animation.playbackRate, rests ? 0 : 1);
  }
});

test('an element inside a box that clips rests with the box', () => {
  const slide = frames('linear', 'transform', ['translate(-100%)', 'translate(100%)']);
  for (const [rests, position, outer, about] of [
    [true, 'static', {position: 'static', overflow: 'hidden'}], [true, 'absolute', {position: 'relative', overflow: 'clip'}],
    [false, 'absolute', {position: 'static', overflow: 'hidden'}], [false, 'fixed', {position: 'relative', overflow: 'hidden'}],
    [false, 'static', {position: 'static', overflow: 'visible'}],
    [false, 'static', {position: 'static', overflow: 'hidden', display: 'inline'}],
    [false, 'static', {position: 'static', overflow: 'hidden'}, {firstElementChild: {}}],
  ]) {
    const tab = page(), box = new tab.Element(), shine = Object.assign(new tab.Element('div', box), about);
    Object.assign(box.style, outer);
    shine.style.position = position;
    const animation = tab.animate({duration: 1000}, slide, shine);
    tab.run(1000);
    assert.equal(tab.watched().includes(box), rests, JSON.stringify([position, outer, about]));
    if (rests) tab.scroll(false, box);
    assert.equal(animation.playbackRate, rests ? 0 : 1);
  }
});

test('an element without a size counts as in view', () => {
  const tab = page(), animation = tab.animate({duration: 1000}, frames('linear'));
  tab.run(1000);
  tab.scroll(false, animation.element, 0);
  assert.equal(animation.playbackRate, 1);
});

test('each kind can be off', () => {
  const only = options => {
    const tab = page(options), stepped = tab.animate({duration: 1000}, frames('steps(4)')), smooth = tab.animate({duration: 1000}, frames('linear'));
    tab.run(1000);
    for (const box of tab.watched()) tab.scroll(false, box);
    return [stepped.playbackRate, smooth.playbackRate];
  };
  assert.deepEqual(only({unseen: false}), [0, 1]);
  assert.deepEqual(only({steps: false}), [0, 0]);
});

test('an animation that loses its duration goes back to Chromium without a busy timer', () => {
  const tab = page(), animation = tab.animate({duration: 1000}, frames('steps(4)'));
  tab.run(1100);
  assert.equal(animation.playbackRate, 0);
  animation.timing.duration = 0;
  tab.run(1000);
  assert.equal(animation.playbackRate, 1);
  assert.equal(tab.timers(), 0);
});

test('moving many animations restyles the page once', () => {
  const tab = page(), all = Array.from({length: 50}, () => tab.animate({duration: 1000}, frames('steps(4)')));
  tab.run(1000);
  const before = tab.restyles();
  tab.run(1000);
  assert.ok(tab.restyles() - before <= 8, `${tab.restyles() - before} restyles for 4 steps`);
  assert.ok(all.every(animation => animation.playbackRate === 0));
});
