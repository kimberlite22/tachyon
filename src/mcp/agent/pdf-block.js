// Read only the original bytes from the owned plugin, never fetch a second
// copy or change the selection, zoom, form edits or scroll position.
async (offset, expected) => {
  const plugin = document.querySelector('embed[type="application/x-google-chrome-pdf"]');
  if (!plugin || typeof plugin.postMessage !== 'function') throw Error('PDF plugin unavailable');
  const key = Symbol.for('tachyon.pdf.v1');
  if (window[key]) throw Error('A PDF request is already running');
  const controller = new AbortController();
  const {signal} = controller;
  const abort = reason => controller.abort(Error(reason));
  function block(offset, blockSize) {
    signal.throwIfAborted();
    const token = crypto.getRandomValues(new Uint32Array(4)).join('-');
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => abort('PDF plugin timed out waiting for document data'), 2000);
      function cleanup() {
        clearTimeout(timer);
        plugin.removeEventListener('message', receive, true);
        signal.removeEventListener('abort', cancel);
      }
      function cancel() {
        cleanup();
        reject(signal.reason);
      }
      function receive(event) {
        if (event.data?.type !== 'saveDataBlock' || event.data.token !== token) return;
        event.stopImmediatePropagation();
        cleanup();
        resolve(event.data);
      }
      signal.addEventListener('abort', cancel);
      plugin.addEventListener('message', receive, true);
      try {
        plugin.postMessage({type:'getSaveDataBlock',saveRequestType:'ORIGINAL',offset,blockSize,token});
      } catch (e) {
        cleanup();
        reject(e);
      }
    });
  }
  window[key] = () => abort('PDF request cancelled');
  try {
    const range = 1024 * 1024;
    let chunk = await block(offset, offset ? Math.min(expected-offset,range) : 0);
    const size = chunk.totalFileSize;
    if (!Number.isSafeInteger(size) || size <= 0) throw Error('PDF not loaded or locked');
    if (size > 64 * 1024 * 1024) throw Error('PDF exceeds 64 MiB');
    if (!offset) {
      // On macOS the probe may report only the size while PDFium loads.
      for (const delay of [0,250,750]) {
        if (chunk.dataToSave.byteLength) break;
        if (delay) await scheduler.postTask(() => {}, {delay,signal});
        chunk = await block(0, Math.min(size,range));
      }
    }
    const data = new Uint8Array(chunk.dataToSave);
    if ((offset && expected !== size) || chunk.totalFileSize !== size || offset + data.length > size)
      throw Error('PDF changed during loading');
    if (!data.length) throw Error('PDF has not finished loading');
    return {size, length:data.length, bytes:data.toBase64()};
  } finally {
    delete window[key];
  }
}
