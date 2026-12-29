import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const script = readFileSync(new URL('../src/webview/steps.js', import.meta.url), 'utf8');

// A page with the parts of Web Animations the script uses, on a clock the test moves.
function page() {
  let time = 0, timers = [], ids = 0, refreshes = 0, restyles = 0, dirty = false;
  const listeners = {}, animations = [];
  const timeline = {get currentTime() { return time; }};

  class Animation {
    #rate = 1; #start = time; #held = null; #paused = false;
    constructor(timing, keyframes) {
      this.timing = {delay: 0, iterations: Infinity, iterationStart: 0, direction: 'normal', easing: 'linear', ...timing};
      this.keyframes = keyframes;
      this.timeline = timeline;
      this.pending = false;
      this.effect = {getTiming: () => ({...this.timing}), getKeyframes: () => this.keyframes};
      animations.push(this);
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

  class Element { getAnimations() { return animations.filter(a => a.element === this); } }
  class Document { getAnimations() { return animations.filter(a => !a.gone); } }
  const document = Object.assign(new Document(), {timeline, hidden: false});
  runInNewContext(script, {
    document, Document, Element, performance: {now: () => time},
    setTimeout: (run, delay) => { timers.push({id: ++ids, at: time + Math.max(1, delay), run}); return ids; },
    clearTimeout: id => { timers = timers.filter(timer => timer.id !== id); },
    addEventListener: (type, listener) => { listeners[type] = listener; },
  });

  return {
    document,
    refreshes: () => refreshes,
    restyles: () => restyles,
    timers: () => timers.length,
    animate(timing, keyframes) {
      const animation = new Animation(timing, keyframes);
      animation.element = new Element();
      listeners.animationstart({isTrusted: true, target: animation.element, pseudoElement: ''});
      return animation;
    },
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

test('only stepped animations that Chromium runs on the main thread are held', () => {
  const cases = [
    [true, {duration: 1000}, frames('steps(4, start)')],
    [true, {duration: 1000, easing: 'steps(10)'}, frames('linear')],
    [true, {duration: 1000}, frames('linear', 'color', ['red', 'red'])],
    [false, {duration: 1000}, frames('linear')],
    [false, {duration: 1000}, frames('steps(60)')],
    [false, {duration: 1000}, frames('steps(4)', 'opacity', ['0', '1'])],
    [false, {duration: 1000}, frames('steps(4)', 'transform', ['none', 'rotate(1turn)'])],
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
