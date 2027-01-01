// The element may no longer match the original selector. Only cancel this
// capture's listeners and callbacks. Never seek, resume or pause from cleanup.
token => {
  const session = globalThis[Symbol.for('tachyon.video.capture')];
  if (session?.token === token) session.stop();
}
