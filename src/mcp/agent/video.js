async (el, options) => {
  if (!(el instanceof HTMLMediaElement)) throw Error('No matching player');
  const player = el.closest('#movie_player');
  function identity() {
    const url = new URL(location.href);
    const youtube = /(^|\.)(youtube\.com|youtube-nocookie\.com)$/.test(url.hostname);
    const valid = s => /^[A-Za-z0-9_-]{11}$/.test(s ?? '') ? s : null;
    const page_id = youtube ? valid(url.searchParams.get('v') ??
      url.pathname.match(/^\/(?:embed|shorts|live)\/([^/]+)/)?.[1]) : null;
    let player_id = null;
    if (youtube) {
      try { player_id = valid(player?.getVideoData?.()?.video_id); } catch { /* Player not ready. */ }
    }
    const ad = player ? player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting') : null;
    const {x,y,width,height} = el.getBoundingClientRect();
    return {page_id,player_id,ad,rect:{x,y,width,height}};
  }
  // Neither currentSrc nor the free-form decoder error is safe to echo. Both can carry signed URLs.
  const initial = identity();
  const types = {
    avc:'video/mp4; codecs="avc1.42E01E"', aac:'audio/mp4; codecs="mp4a.40.2"',
    vp9:'video/webm; codecs="vp9"', av1:'video/mp4; codecs="av01.0.04M.08"'
  };
  const declared = Array.from(el.querySelectorAll('source')).find(s=>s.src && s.src===el.currentSrc)?.type;
  const codecs = (declared ?? '').match(/\b(?:avc[13]|mp4a|av01|vp0?9|opus|vorbis|hev1|hvc1)\b/gi) ?? [];
  const report = {...initial,ready_state:el.readyState,network_state:el.networkState,
    declared_codecs:[...new Set(codecs)].slice(0,8),
    error_code:el.error?.code ?? null,
    error:el.error ? (['','aborted','network','decode','unsupported source'][el.error.code] || 'unknown') : null,
    support:Object.fromEntries(Object.entries(types).map(([k,type])=>[k,el.canPlayType(type) || 'unsupported']))};
  if (!options.times) return report;
  if (!(el instanceof HTMLVideoElement) || !Number.isFinite(el.duration) || el.duration <= 0)
    throw Error('Choose a loaded, finite video');
  if (!el.requestVideoFrameCallback) throw Error('Decoded frame timestamps are unavailable');
  const source = el.currentSrc, duration = el.duration;
  const expected = options.video_id ?? initial.page_id ?? initial.player_id;
  function changed(info) {
    if (info.ad) return 'ad playing';
    if (expected && (info.page_id !== expected || info.player_id !== expected)) return 'video ID mismatch or unavailable';
    if (!el.isConnected || el.currentSrc !== source || el.duration !== duration ||
        (options.selector && document.querySelector(options.selector) !== el)) return 'source changed';
    return null;
  }
  const firstError = changed(initial);
  if (firstError) throw Error(firstError);
  el.pause();
  const width = options.frame_width ?? 320;
  const height = Math.round(width * 9 / 16);
  const columns = Math.min(3,options.times.length);
  const canvas = document.createElement('canvas');
  canvas.width = width * columns;
  canvas.height = (height+22) * Math.ceil(options.times.length/columns);
  const g = canvas.getContext('2d');
  g.fillStyle = '#171719';
  g.fillRect(0,0,canvas.width,canvas.height);
  g.font = '13px sans-serif';
  g.fillStyle = '#fff';
  const timeout = options.frame_timeout_ms ?? Math.floor(8000 / options.times.length);
  function seek(time,x,y) {
    return new Promise(resolve => {
      let callback, done = false;
      function finish(result) {
        if (done) return;
        done = true;
        clearTimeout(timer);
        if (callback != null) el.cancelVideoFrameCallback(callback);
        resolve(result);
      }
      const timer = setTimeout(()=>finish({missing:'frame timeout'}), timeout);
      function decoded(_, frame) {
        if (done) return;
        const info = identity();
        const stop = changed(info);
        if (stop || !el.paused) return finish({missing:stop || 'playback resumed',stop:true});
        if (el.seeking || el.readyState < 2 || !Number.isFinite(frame.mediaTime) ||
            Math.abs(frame.mediaTime-time) > 0.1 || Math.abs(el.currentTime-time) > 0.1) {
          callback = el.requestVideoFrameCallback(decoded);
          return;
        }
        try {
          // Draw during the matching callback so a later composited page cannot replace the sample.
          const scale = Math.min(width/el.videoWidth,height/el.videoHeight);
          const w = el.videoWidth*scale, h = el.videoHeight*scale;
          g.drawImage(el,x+(width-w)/2,y+(height-h)/2,w,h);
          return finish({actual:frame.mediaTime,clock:el.currentTime,...info});
        } catch { return finish({missing:'frame unavailable'}); }
      }
      try {
        callback = el.requestVideoFrameCallback(decoded);
        el.currentTime = time;
      } catch { finish({missing:'seek rejected'}); }
    });
  }
  const frames = [];
  let stopped;
  for (const [i,time] of options.times.entries()) {
    const x = (i%columns)*width, y = Math.floor(i/columns)*(height+22);
    stopped ||= changed(identity()) || (!el.paused && 'playback resumed');
    const sample = stopped ? {missing:stopped} : time >= duration ? {missing:'outside duration'} : await seek(time,x,y);
    if (sample.stop) stopped = sample.missing;
    frames.push({requested:time,...sample});
    g.fillText(sample.missing ? time+'s missing' : sample.actual.toFixed(3)+'s',x+5,y+height+16,width-10);
  }
  if (frames.some(f=>!f.missing)) {
    try {
      const url = canvas.toDataURL('image/jpeg',0.85);
      if (!url.startsWith('data:image/jpeg;base64,') || !url.split(',')[1]) throw Error('Missing image');
      report.jpeg = url.split(',')[1];
    }
    catch {
      for (const f of frames) f.missing ??= 'player does not permit frame export';
    }
  }
  return {...report,frames,missing:frames.filter(f=>f.missing).map(f=>f.requested)};
}
