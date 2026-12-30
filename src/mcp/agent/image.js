// Evaluated only in the private tab opened to inspect one image URL. The tab
// belongs to this request, so the picture may be laid out for the capture.
async max => {
  const nav = performance.getEntriesByType('navigation')[0];
  const info = {url: location.href, type: document.contentType, http_status: nav?.responseStatus || null};
  if (nav?.encodedBodySize) info.bytes = nav.encodedBodySize;
  const fit = (width, height) => {
    const scale = Math.min(1, max / Math.max(width, height));
    return {width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)),
      scale: Math.round(scale * 1000) / 1000};
  };
  // Chromium shows a raster image as a document holding one img. Injected styles may sit beside it.
  const img = info.type.startsWith('image/') && document.images.length === 1 ? document.images[0] : null;
  const svg = document.documentElement instanceof SVGSVGElement ? document.documentElement : null;
  if (img) {
    await img.decode().catch(() => {});
    if (!img.naturalWidth) return {...info, broken: true};
    info.width = img.naturalWidth;
    info.height = img.naturalHeight;
    info.capture = fit(info.width, info.height);
    document.body.style.margin = '0';
    img.style.cssText = `position:absolute;left:0;top:0;margin:0;max-width:none;max-height:none;` +
      `width:${info.capture.width}px;height:${info.capture.height}px`;
    info.clip = {x: 0, y: 0, width: info.capture.width, height: info.capture.height, scale: 1};
  } else if (svg) {
    const r = svg.getBoundingClientRect();
    if (!(r.width > 0 && r.height > 0)) return {...info, broken: true};
    info.width = Math.round(r.width);
    info.height = Math.round(r.height);
    info.capture = fit(r.width, r.height);
    info.clip = {x: r.left + scrollX, y: r.top + scrollY, width: r.width, height: r.height,
      scale: info.capture.scale};
  } else {
    const title = document.title.replace(/\s+/g, ' ').trim();
    info.title = title.slice(0, 200);
    if (title.length > 200) info.title_truncated = true;
  }
  if (info.clip) {
    // Give the compositor two painted frames after restyling so captures are not blank on macOS.
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  }
  return info;
}
