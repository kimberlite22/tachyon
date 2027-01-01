// The element may no longer match the original selector. Only cancel this
// capture, including any pending play it initiated. Leave other playback alone.
token => {
  const session = globalThis[Symbol.for('tachyon.video.capture')];
  if (session?.token === token) session.stop();
}
