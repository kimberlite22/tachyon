// Only evaluated in the disposable decoder's private renderer.
async (a, capture, search, load, data) => {
  const key = Symbol.for('tachyon.pdf.v1');
  const controller = new AbortController();
  const {signal} = controller;
  const abort = reason => controller.abort(Error(reason));
  // Each budget needs a clock check and a timer: decoding can occupy the event loop.
  const REQUEST_MS = 8000, PAGE_MS = 3000;
  const deadline = performance.now() + REQUEST_MS;
  let pageDeadline = Infinity, pageTimer, channel, worker, task, reader, rendering, canvas;
  function checkTime() {
    const now = performance.now();
    if (now >= deadline) abort('PDF request timed out');
    if (now >= pageDeadline) abort('PDF page timed out');
    signal.throwIfAborted();
  }
  async function getPage(pdf, n) {
    checkTime();
    clearTimeout(pageTimer);
    pageDeadline = performance.now() + PAGE_MS;
    pageTimer = setTimeout(() => abort('PDF page ' + n + ' timed out'), PAGE_MS);
    return pdf.getPage(n);
  }
  async function image(pdf, first) {
    const page = await getPage(pdf, first);
    const {width,height} = page.getViewport({scale:1});
    const viewport = page.getViewport({scale:Math.min(2,1800/Math.max(width,height))});
    if (!(viewport.width > 0 && viewport.height > 0 && viewport.width <= 1801 && viewport.height <= 1801))
      throw Error('Invalid PDF page size');
    canvas = document.createElement('canvas');
    canvas.width = Math.min(1800, Math.ceil(viewport.width));
    canvas.height = Math.min(1800, Math.ceil(viewport.height));
    // Display rendering waits for requestAnimationFrame, which a hidden
    // PDF frame on macOS may never get. Print intent paints offscreen.
    rendering = page.render({canvas,viewport,annotationMode:0,intent:'print'});
    await rendering.promise;
    rendering = null;
    checkTime();
    return {type:'image',mimeType:'image/png',data:canvas.toDataURL().split(',')[1],
      _meta:{format:'PDF',page:first,page_count:pdf.numPages,width:canvas.width,height:canvas.height}};
  }
  async function text(pdf, first, last) {
    const limit = Math.min(50000,Math.max(1,a.limit ?? 12000));
    const offset = a.offset ?? 0;
    const scan = a.scan_limit ?? 50000;
    if (!Number.isSafeInteger(scan) || scan < 1) throw Error('Invalid PDF scan_limit');
    if (!Number.isSafeInteger(offset) || offset < 0 || offset > scan)
      throw Error('PDF offset must be between 0 and ' + scan + '. Increase scan_limit or choose a smaller range.');
    // One lookahead unit suffices for pagination. Searching and masking need
    // context outside the requested slice, but share the same hard scan cap.
    const cap = search || a.mask ? scan : Math.min(scan, offset + limit + 1);
    const empty = [];
    let value = '', cut = false, n = first;
    for (; n <= last; n++) {
      const page = await getPage(pdf, n);
      const header = (n === first ? '' : '\n\n') + 'Page ' + n + '\n';
      let part = '';
      reader = page.streamTextContent().getReader();
      for (;;) {
        checkTime();
        const {value:chunk,done} = await reader.read();
        if (done) {
          reader = null;
          break;
        }
        for (const item of chunk.items) {
          const left = Math.max(1, cap - value.length - header.length - part.length);
          part += item.str.slice(0,left);
          if (item.hasEOL && item.str.length < left) part += '\n';
          if (value.length + header.length + part.length >= cap) {
            cut = true;
            break;
          }
        }
        if (cut) {
          // Do not wait for a busy decoder to acknowledge cancellation.
          reader.cancel(Error('PDF text budget reached')).catch(() => {});
          reader = null;
          break;
        }
      }
      page.cleanup();
      if (!cut && !part.trim()) part = '';
      if (!part && !cut) empty.push(n);
      value += header + (part || (cut ? '' : '[no text layer]'));
      if (cut || value.length > cap || (value.length === cap && n < last)) {
        value = value.slice(0,cap);
        cut = true;
        break;
      }
    }
    const truncated = cut && cap === scan;
    if (truncated && /[\ud800-\udbff]/.test(value.at(-1))) value = value.slice(0,-1);
    if (a.mask) {
      // A partial email or URL at the hard boundary cannot be safely matched.
      if (cut) value = value.replace(/(^|\s)\S+$/, '$1[masked]');
      value = value.replace(/https?:\/\/[^\s?"<>]+\?[^\s"<>]*/gi, url => url.split('?')[0] + '?[masked]')
        .replace(/[\w.%+-]{1,64}@[\w.-]{1,255}\.[a-z]{2,63}\b/gi, '[email]');
    }
    const start = Math.min(offset,value.length);
    let end = Math.min(start + limit,value.length);
    if (!search) {
      if (/[\udc00-\udfff]/.test(value[start])) throw Error('Offset splits a UTF-16 pair');
      if (/[\ud800-\udbff]/.test(value[end-1])) {
        if (--end === start) throw Error('Increase limit to fit a UTF-16 pair');
      }
    }
    const result = search ? search(value,a.find,a.context ?? 100,start,limit,a.max_matches ?? 20) :
      {text:value.slice(start,end),start,end,total:value.length,next:end < value.length ? end : null};
    if (result.next != null) result.continue_with = {page:first,end_page:last,offset:result.next};
    if (cut) result.total = null;
    const notices = [];
    if (truncated) {
      result.truncated = true;
      result.truncated_page = n;
      notices.push('PDF text truncated at ' + scan + ' UTF-16 units on page ' + n + '. Increase scan_limit or try a smaller page range.');
      if (result.next == null && !a.mask && !search && value.length > start)
        result.continue_with = {page:first,end_page:last,offset:value.length,scan_limit:scan + limit + 1};
    }
    if (empty.length) notices.push('no text layer on page(s) ' + empty.join(', '));
    if (notices.length) result.notice = notices.join(' ');
    const endPage = truncated ? n : last;
    return {format:'PDF',page_count:pdf.numPages,page:first,end_page:endPage,
      next_page:endPage<pdf.numPages ? endPage+1 : null,...result};
  }
  // Guard synchronous work inside this private copy of PDF.js 6.5.438.
  // The loader shadows the native
  // DecompressionStream so PDF.js uses its incremental, bounded buffer path.
  const maxImageSize = 8*1024*1024;
  function guard({DecodeStream, Lexer, TimeSlotManager, PartialEvaluator, Font, PDFImage,
                  JpegStream, prepareComponents, getBlockBufferOffset, JpxImage, JpxStream,
                  Jbig2Stream, CCITTFaxStream, BrotliStream, PredictorStream, PDFFunction, Pattern}) {
    // PDF.js can finish rendering a partial page after an operator error.
    // Fail the whole request even if it catches the exception.
    function refuse(message) {
      abort(message);
      signal.throwIfAborted();
    }
    let remaining = 64 * 1024 * 1024;
    function reserve(bytes) {
      checkTime();
      if (!Number.isSafeInteger(bytes) || bytes < 0 || bytes > 32*1024*1024 || bytes > remaining)
        refuse('PDF exceeds decoded stream budget');
      remaining -= bytes;
    }
    // Validate before reading or allocating a row. PDF.js computes its
    // stride with signed shifts and allocates scratch outside ensureBuffer.
    for (const method of ['readBlockTiff','readBlockPng']) {
      const read = PredictorStream.prototype[method];
      PredictorStream.prototype[method] = function() {
        const {columns,colors,bits,rowBytes} = this;
        if (!Number.isSafeInteger(columns) || columns < 1 ||
            !Number.isInteger(colors) || colors < 1 || colors > 32 ||
            ![1,2,4,8,16].includes(bits) || rowBytes !== Math.ceil(columns*colors*bits/8))
          refuse('Invalid PDF predictor row');
        if (!this.bufferLength) reserve(rowBytes);
        checkTime();
        return read.call(this);
      };
    }
    const samples = PDFFunction.getSampleArray;
    PDFFunction.getSampleArray = function(size, outputs, bits, stream) {
      if (!size.length || size.length > 32 || !size.every(v => Number.isSafeInteger(v) && v > 0) ||
          !Number.isInteger(outputs) || outputs < 1 || outputs > 32 || ![1,2,4,8,12,16,24,32].includes(bits))
        refuse('Invalid PDF sampled function');
      reserve(8 * size.reduce((n,x) => n*x,outputs));
      return samples.call(this,size,outputs,bits,stream);
    };
    const shading = Pattern.parseShading;
    Pattern.parseShading = function(source,...args) {
      if ((source.dict || source).get('ShadingType') >= 4) refuse('Unsupported PDF mesh shading');
      return shading.call(this,source,...args);
    };
    const ensure = DecodeStream.prototype.ensureBuffer;
    DecodeStream.prototype.ensureBuffer = function(size) {
      if (size > this.buffer.byteLength) {
        let capacity = this.minBufferLength;
        while (capacity < size) capacity *= 2;
        if (capacity > 32*1024*1024) refuse('PDF exceeds decoded stream budget');
        reserve(capacity - this.buffer.byteLength);
      }
      return ensure.call(this,size);
    };
    // Refuse codecs that allocate outside DecodeStream on use. PDF.js
    // also constructs streams for unused resources while looking up text.
    for (const [codec,name] of [[JpxStream,'JPXDecode'],[Jbig2Stream,'JBIG2Decode'],
                               [CCITTFaxStream,'CCITTFaxDecode'],[BrotliStream,'BrotliDecode']]) {
      const unsupported = () => refuse('Unsupported PDF filter: ' + name);
      codec.prototype.readBlock = codec.prototype.decodeImage = unsupported;
      if (codec === JpxStream) JpxImage.parseImageProperties = unsupported;
      if (codec === BrotliStream) codec.prototype.asyncGetBytes = unsupported;
    }
    let pixels = 2 * maxImageSize;
    function checkImage(width, height, alreadyCounted = 0) {
      checkTime();
      pixels -= width * height - alreadyCounted;
      if (!Number.isSafeInteger(width) || width <= 0 ||
          !Number.isSafeInteger(height) || height <= 0 ||
          width * height > maxImageSize || pixels < 0)
        refuse('PDF image exceeds maximum allowed size or page image budget');
    }
    // PDF.js reports async decoding failures as a null image and keeps
    // painting. Reject the capture even if the remaining operators succeed.
    const send = PartialEvaluator.prototype._sendImgData;
    PartialEvaluator.prototype._sendImgData = function(id,image,common) {
      if (image == null) abort('PDF image decoding failed');
      return send.call(this,id,image,common);
    };
    const paint = PartialEvaluator.prototype.buildPaintImageXObject;
    PartialEvaluator.prototype.buildPaintImageXObject = function(options) {
      const dict = options.image.dict;
      const w = dict.get('W','Width'), h = dict.get('H','Height');
      checkImage(w,h);
      // Stencils go straight to createMask, bypassing createImageData.
      if (dict.get('IM','ImageMask')) reserve(4*w*h);
      return paint.call(this, options);
    };
    function components({width,height,numComps,bpc}) {
      if (!Number.isInteger(numComps) || numComps < 1 || numComps > 32 || ![1,2,4,8,16].includes(bpc))
        refuse('Unsupported PDF image components');
      // getComponents expands packed samples to one or two bytes each.
      if (bpc !== 8) reserve(width * height * numComps * Math.ceil(bpc/8));
    }
    const create = PDFImage.prototype.createImageData;
    PDFImage.prototype.createImageData = function(...args) {
      const {width,height,drawWidth,drawHeight} = this;
      const mask = this.smask || this.mask;
      if (mask instanceof PDFImage) {
        checkImage(mask.width,mask.height);
        components(mask);
        reserve(Math.ceil(mask.width * mask.bpc / 8) * mask.height);
        if (mask.width !== drawWidth || mask.height !== drawHeight) reserve(4*drawWidth);
      }
      checkImage(drawWidth,drawHeight,width*height);
      components(this);
      reserve(4 * drawWidth * drawHeight);
      if (width !== drawWidth || height !== drawHeight) {
        // fillRgb resizes through an intermediate RGB buffer and column map.
        reserve(3 * width * height);
        reserve(4 * drawWidth);
      }
      return create.apply(this,args);
    };
    // JpegStream.decodeImage synchronously parses the frame, including
    // any DNL retries. Intercept the parser's actual pre-allocation hook
    // instead of trying to find a matching SOF marker independently.
    let jpeg;
    const decode = JpegStream.prototype.decodeImage;
    JpegStream.prototype.decodeImage = function(...args) {
      const previous = jpeg;
      jpeg = this;
      try {
        return decode.apply(this,args);
      } finally {
        jpeg = previous;
      }
    };
    function prepareFrame(frame) {
      const {samplesPerLine:w, scanLines:h, components, maxH, maxV} = frame;
      if (!jpeg || w !== jpeg.drawWidth || h !== jpeg.drawHeight || !w || !h ||
          w*h > maxImageSize || ![1,3,4].includes(components.length))
        refuse('Invalid PDF JPEG dimensions or component count');
      // Match PDF.js MCU padding, including the extra block per row.
      // IDCT reuses each Int16 coefficient buffer in place.
      const cols = Math.ceil(w/8/maxH), rows = Math.ceil(h/8/maxV);
      for (const c of components) {
        if (!c.h || c.h > 4 || !c.v || c.v > 4) refuse('Invalid PDF JPEG sampling factors');
        reserve(2 * 64 * rows * c.v * (cols * c.h + 1));
      }
      // getData interleaves samples and builds a Uint32 column map.
      reserve(w*h*components.length);
      reserve(4*w);
      return prepareComponents(frame);
    }
    // A single literal string can be much larger than an entire text chunk.
    const next = Lexer.prototype.nextChar;
    let chars = 0;
    Lexer.prototype.nextChar = function() {
      if (++chars % 4096 === 0) checkTime();
      if (this.strBuf?.length > 65536) refuse('PDF token exceeds 65536 characters');
      return next.call(this);
    };
    // Count content operands as they are lexed. By the time TJ is read,
    // the whole array already exists and can be joined in one operation.
    // Allow multibyte font encodings and lookahead beyond the output cap.
    let operands = 256 * 1024;
    const token = Lexer.prototype.getObj;
    Lexer.prototype.getObj = function() {
      const value = token.call(this);
      if (this.knownCommands) {
        if (value?.cmd === '[') {
          if (!this.arrayDepth) this.arrayUnits = 0;
          this.arrayDepth = (this.arrayDepth || 0) + 1;
        }
        if (this.arrayDepth || typeof value === 'string') {
          // Empty strings and positioning numbers still consume array slots.
          const units = typeof value === 'string' ? Math.max(1,value.length) : 1;
          operands -= units;
          if (operands < 0 || (this.arrayDepth && (this.arrayUnits += units) > 65536))
            refuse('PDF text operand budget exceeded');
        }
        if (value?.cmd === ']' && this.arrayDepth) this.arrayDepth--;
      }
      return value;
    };
    // ToUnicode can expand a single code into a long string. Count every
    // use, including cached runs, before PDF.js joins or reorders the text.
    let unicode = 256 * 1024;
    const convert = Font.prototype.charsToGlyphs;
    Font.prototype.charsToGlyphs = function(value) {
      const run = convert.call(this,value);
      for (const glyph of run) {
        unicode -= glyph.unicode?.length || 1;
        if (unicode < 0) refuse('PDF expanded text budget exceeded');
      }
      return run;
    };
    let glyphs = 0, blocks = 0;
    const glyph = Font.prototype._charToGlyph;
    Font.prototype._charToGlyph = function(code,space) {
      if (++glyphs % 1024 === 0) checkTime();
      return glyph.call(this,code,space);
    };
    const check = TimeSlotManager.prototype.check;
    TimeSlotManager.prototype.check = function() {
      if (!this.checked) checkTime();
      return check.call(this);
    };
    return {
      prepareComponents:prepareFrame,
      getBlockBufferOffset(component,row,col) {
        if (++blocks % 1024 === 0) checkTime();
        return getBlockBufferOffset(component,row,col);
      }
    };
  }
  async function run() {
    checkTime();
    const scope = {document, navigator, TextDecoder, CSSStyleSheet, ImageBitmap, devicePixelRatio, guard};
    load(scope);
    // Deliver chunks as browser tasks so cancellation and timers get a
    // turn. Both ports close even if the decoder never acknowledges Stop.
    channel = new MessageChannel();
    scope.pdfjsWorker.WorkerMessageHandler.initializeFromPort(channel.port2);
    worker = new scope.pdfjsLib.PDFWorker({port:channel.port1});
    channel.port1.start();
    channel.port2.start();
    task = scope.pdfjsLib.getDocument({
      data, worker, maxImageSize, canvasMaxAreaInBytes:32*1024*1024,
      useWasm:false, useWorkerFetch:false, isEvalSupported:false, stopAtErrors:true,
      disableWorkerRendering:true, isImageDecoderSupported:false, isOffscreenCanvasSupported:false,
      enableXfa:false,
      disableFontFace:!capture, useSystemFonts:capture
    });
    const pdf = await task.promise;
    checkTime();
    const first = a.page ?? 1;
    const last = a.end_page ?? (a.page ?? Math.min(pdf.numPages,10));
    if (last > pdf.numPages) throw Error('PDF has only ' + pdf.numPages + ' pages');
    const result = await (capture ? image(pdf,first) : text(pdf,first,last));
    checkTime();
    return result;
  }
  async function destroy() {
    // Keep the ports alive for Terminate. If it stalls, use the same
    // request-local loader that WorkerTransport.destroy would have cleared.
    let timeout;
    try {
      await Promise.race([task.destroy(), new Promise(resolve => {
        timeout = setTimeout(resolve,250);
      })]);
    } catch (error) {
      if (!signal.aborted) throw error;
    } finally {
      clearTimeout(timeout);
      task._transport?.fontLoader.clear();
      task._transport?.filterFactory.destroy();
    }
  }
  const interrupted = new Promise((_,reject) =>
    signal.addEventListener('abort', () => reject(signal.reason), {once:true}));
  window[key] = () => abort('PDF request cancelled');
  const timer = setTimeout(() => abort('PDF request timed out'), REQUEST_MS);
  try {
    return await Promise.race([run(),interrupted]);
  } finally {
    clearTimeout(timer);
    clearTimeout(pageTimer);
    try {
      rendering?.cancel();
      reader?.cancel(signal.reason ?? Error('PDF reader closed')).catch(() => {});
      if (task) await destroy();
    } finally {
      delete window[key];
      worker?.destroy();
      channel?.port1.close();
      channel?.port2.close();
      if (canvas) canvas.width = canvas.height = 0;
    }
  }
}
