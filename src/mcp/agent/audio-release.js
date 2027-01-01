token => {
  const key = Symbol.for('tachyon.playback.v1');
  if (window[key]?.token === token) delete window[key];
  const tap = window[Symbol.for('tachyon.media.v1')];
  if (tap?.token === token) tap.finish();
}
