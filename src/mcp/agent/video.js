async (el, options) => {
  const phase = options.phase ?? 'report';
  function identity(media) {
    const url = new URL(location.href);
    const youtube = /(^|\.)(youtube\.com|youtube-nocookie\.com)$/.test(url.hostname);
    const valid = s => /^[A-Za-z0-9_-]{11}$/.test(s ?? '') ? s : null;
    const page_id = youtube ? valid(url.searchParams.get('v') ??
      url.pathname.match(/^\/(?:embed|shorts|live)\/([^/]+)/)?.[1]) : null;
    const player = media?.closest('#movie_player');
    let player_id = null;
    if (youtube) {
      try { player_id = valid(player?.getVideoData?.()?.video_id); } catch { /* Player not ready. */ }
    }
    const ad = player ? player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting') : null;
    const box = media?.getBoundingClientRect();
    return {page_id,player_id,ad,rect:box ? {x:box.x,y:box.y,width:box.width,height:box.height} : null};
  }
  if (phase === 'park') {
    // Pause every player, so nothing ends and hands the site a reason to move on.
    const all = Array.from(document.querySelectorAll('video,audio'));
    const main = all.find(m => !m.paused) ?? all.find(m => m.localName === 'video') ?? all[0];
    const playing = all.filter(m => !m.paused).length;
    for (const media of all) media.pause();
    const {page_id,player_id,ad} = identity(main);
    return {url:location.href,time:main ? main.currentTime : null,
      duration:Number.isFinite(main?.duration) ? main.duration : null,
      video_id:player_id ?? page_id,ad,paused_players:playing};
  }
  if (!(el instanceof HTMLMediaElement)) throw Error('No matching player');
  // Never echo currentSrc. Decoder messages can name the signed media URL too:
  // keep only its origin, and drop long opaque tokens.
  const redact = s => s ? String(s)
    .replace(/\b(?:[a-z][\w+.-]*:\/\/|blob:|data:)[^\s"<>]*/gi, (u, offset, text) => {
      let origin = null;
      try { origin = new URL(u).origin; } catch { /* Not a URL. */ }
      // Parentheses and apostrophes are valid inside a signed path.
      const close = text[offset-1] === '(' && u.endsWith(')') ? ')' : '';
      return (origin && origin !== 'null' ? origin + '/[redacted]' : u.split(':')[0] + ':[redacted]') + close;
    })
    .replace(/(\/[^/\s"<>?#]*|\.[\w-]+)[?#][^\s"<>]*/g, '$1[redacted]')
    .replace(/([\w~-])\?[\w.%+-]+=[^\s"<>]*/g, '$1[redacted]')
    .replace(/\b(?=[\w-]*\d)(?=[\w-]*[a-z])[\w-]{32,}/g, '[redacted]') : null;
  // Compared within one call only. A short hash keeps a signed URL out of every result.
  const fingerprint = s => {
    let h = 0x811c9dc5;
    for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193);
    return (h >>> 0).toString(36) + ':' + s.length;
  };
  const initial = identity(el);
  const types = {
    avc:'video/mp4; codecs="avc1.42E01E"', aac:'audio/mp4; codecs="mp4a.40.2"',
    vp9:'video/webm; codecs="vp9"', av1:'video/mp4; codecs="av01.0.04M.08"'
  };
  const declared = Array.from(el.querySelectorAll('source')).find(s=>s.src && s.src===el.currentSrc)?.type;
  const codecs = (declared ?? '').match(/\b(?:avc[13]|mp4a|av01|vp0?9|opus|vorbis|hev1|hvc1)\b/gi) ?? [];
  const names = [...new Set(codecs)], message = redact(el.error?.message);
  const mse = globalThis.MediaSource?.isTypeSupported;
  function readiness() {
    const ranges = el.buffered;
    const rect = el.getBoundingClientRect();
    return {ready_state:el.readyState,network_state:el.networkState,seeking:el.seeking,
      in_view:rect.width > 0 && rect.height > 0 && rect.x < innerWidth &&
        rect.y < innerHeight && rect.x + rect.width > 0 && rect.y + rect.height > 0,
      buffered:Array.from({length:ranges.length},(_,i)=>[ranges.start(i),ranges.end(i)])};
  }
  const report = {...initial,...readiness(),
    declared_codecs:names.slice(0,8),
    error_code:el.error?.code ?? null,
    error:el.error ? (['','aborted','network','decode','unsupported source'][el.error.code] || 'unknown') : null,
    error_message:message && message.slice(0,300),
    support:Object.fromEntries(Object.entries(types).map(([k,type])=>[k,el.canPlayType(type) || 'unsupported'])),
    mse_support:mse ? Object.fromEntries(Object.entries(types).map(([k,type])=>[k,MediaSource.isTypeSupported(type)])) : null};
  if (names.length > 8) report.declared_codecs_omitted = names.length - 8;
  if (message?.length > 300) report.error_message_truncated = true;
  if (phase === 'report') {
    // Site tracks are separate from selectable HTML text tracks. Read only
    // metadata for the current page. Caption URLs can carry credentials.
    const url = new URL(location.href);
    const post = /(^|\.)tiktok\.com$/.test(url.hostname) &&
      url.pathname.match(/\/video\/(\d+)/)?.[1];
    try {
      if (initial.page_id && !initial.ad &&
          (!initial.player_id || initial.player_id === initial.page_id)) {
        const response = el.closest('#movie_player')?.getPlayerResponse?.() ?? globalThis.ytInitialPlayerResponse;
        const tracks = response?.captions?.playerCaptionsTracklistRenderer?.captionTracks;
        if (response?.videoDetails?.videoId === initial.page_id && Array.isArray(tracks)) {
          report.page_captions = tracks.map(track=>({
            source:'youtube',language:redact(track.languageCode),automatic:track.kind === 'asr'
          }));
        }
      } else if (post) {
        const data = document.querySelector('#__UNIVERSAL_DATA_FOR_REHYDRATION__')?.textContent;
        const item = data && JSON.parse(data)?.__DEFAULT_SCOPE__?.['webapp.video-detail']?.itemInfo?.itemStruct;
        const tracks = item?.video?.subtitleInfos;
        if (item?.id === post && Array.isArray(tracks)) {
          report.page_captions = tracks.map(track=>({
            source:'tiktok',language:redact(track.LanguageCodeName ?? track.languageCodeName)
          }));
        }
      }
    } catch { report.page_captions_unreadable = true; }
    if (!initial.page_id) return report;
    const expander = document.querySelector('#description-inline-expander, ytd-text-inline-expander, #description');
    const expanded = expander?.querySelector('#expanded, .ytd-text-inline-expander[slot="expanded-content"]');
    const collapsedNode = expander?.querySelector('#snippet, #attributed-snippet-text');
    const fullText = (expanded?.textContent || expander?.textContent || '').trim();
    const metaDesc = (document.querySelector('meta[name="description"]')?.getAttribute('content') || '').trim();
    const collapsed = expander
      ? Boolean(expander.hasAttribute('is-collapsed') || (collapsedNode && !expander.hasAttribute('is-expanded')))
      : null;
    report.description = {
      loaded: fullText.length > 0,
      length: fullText.length || null,
      preview_length: !fullText && metaDesc ? metaDesc.length : undefined,
      source: fullText ? 'dom' : metaDesc ? 'meta' : null,
      collapsed,
    };
    return report;
  }
  const expect = options.expect ?? {source:fingerprint(el.currentSrc),duration:el.duration,
    video_id:options.video_id ?? initial.page_id ?? initial.player_id};
  function changed(info) {
    if (info.ad) return 'ad playing';
    if (expect.video_id && (info.page_id !== expect.video_id || info.player_id !== expect.video_id))
      return 'video ID mismatch or unavailable';
    if (!el.isConnected || fingerprint(el.currentSrc) !== expect.source || el.duration !== expect.duration)
      return 'source changed';
    return null;
  }
  const key = Symbol.for('tachyon.video.capture');
  const inputs = ['pointerdown','keydown','wheel','touchstart','pagehide'];
  function guard() {
    // The request thread holds this tab's capture turn through restoration.
    // Only an abandoned page operation can still own the previous guard.
    globalThis[key]?.stop();
    const session = {
      token:options.token, taken:false, cancel:null, target:null, stop,
      release() {
        if (el[key] !== session) return;
        delete el[key];
        if (globalThis[key] === session) delete globalThis[key];
        for (const name of inputs) globalThis.removeEventListener?.(name, input, true);
        el.removeEventListener('seeking', seek);
        el.removeEventListener('play', hold);
        el.removeEventListener('emptied', stop);
      },
      hold() { el.addEventListener('play', hold); },
      unhold() { el.removeEventListener('play', hold); }
    };
    function hold() { if (!session.taken) el.pause(); }
    function stop() {
      session.taken = true;
      session.release();
      session.cancel?.();
    }
    function input(event) { if (event.isTrusted) stop(); }
    function seek() {
      if (session.target == null || Math.abs(el.currentTime - session.target) > 0.1) stop();
    }
    el[key] = globalThis[key] = session;
    for (const name of inputs) globalThis.addEventListener?.(name, input, true);
    el.addEventListener('seeking', seek);
    el.addEventListener('emptied', stop);
    return session;
  }
  if (phase === 'prepare') {
    // A failed player still reports its error and playback support with the refusal.
    const unavailable = !(el instanceof HTMLVideoElement) ? 'Choose a video element' :
      el.error ? 'Video failed to load' :
      !Number.isFinite(el.duration) || el.duration <= 0 ? 'Choose a loaded, finite video' :
      !el.requestVideoFrameCallback ? 'Decoded frame timestamps are unavailable' : changed(initial);
    if (unavailable) return {...report,unavailable};
    const start = el.currentTime, was_playing = !el.paused;
    guard();
    el.pause();
    return {...report,expect,start,...(options.allow_playback && {was_playing})};
  }
  const session = el[key];
  if (session && session.token !== options.token) return phase === 'restore' ? {restored:false} :
    {missing:'capture superseded',stop:true};
  if (!session || session.taken) return phase === 'restore' ? {restored:false,taken:true} :
    {missing:'user interaction',stop:true};
  if (phase === 'resume') {
    // A separate host dispatch checks ownership again after the asynchronous seek.
    if (!session.resume || !options.allow_playback || !options.was_playing ||
        changed(identity(el)) || el.seeking || Math.abs(el.currentTime-options.time) > 0.1) {
      session.release();
      return {restored:false};
    }
    session.resume = false;
    session.unhold();
    try {
      if (el.paused) {
        const started = await new Promise(resolve => {
          const finish = ok => {
            if (session.cancel !== cancel) return;
            clearTimeout(timer);
            session.cancel = null;
            resolve(ok);
          };
          const cancel = () => {
            // A hidden player can defer this start until the tab becomes visible.
            if (!el.paused) el.pause();
            finish(false);
          };
          const timer = setTimeout(cancel, options.frame_timeout_ms ?? 4000);
          session.cancel = cancel;
          try { Promise.resolve(el.play()).then(()=>finish(true),()=>finish(false)); }
          catch { finish(false); }
        });
        if (!started || session.taken) return {restored:false,playing:!el.paused};
      }
      return {restored:!el.paused,playing:!el.paused};
    } finally { session.release(); }
  }
  if (phase === 'restore') {
    const state = restored => ({restored,...(options.allow_playback && {playing:!el.paused})});
    if (changed(identity(el))) { session.release(); return state(false); }
    const resume = options.allow_playback && options.was_playing;
    if (resume && !el.paused) { session.release(); return state(false); }
    // Keep the hold through both seek completion and presentation of the restored frame.
    session.hold();
    el.pause();
    session.target = options.time;
    try {
      let confirmed = true;
      if (el.currentTime !== options.time || el.seeking) {
        confirmed = await new Promise((resolve,reject) => {
          let callback, settled, presented = false, seeked = false;
          const finish = () => {
            clearTimeout(timer);
            clearTimeout(settled);
            if (callback != null) el.cancelVideoFrameCallback(callback);
            el.removeEventListener('seeked', check);
            session.cancel = null;
            resolve(presented && seeked && !el.seeking && !session.taken);
          };
          const check = event => {
            if (event) seeked = true;
            // Presentation may precede the seeked task. Let its site listeners run
            // before the final pause check, even if they registered after ours.
            if (seeked && presented && !el.seeking && settled == null)
              settled = setTimeout(finish,0);
          };
          const timer = setTimeout(finish, options.frame_timeout_ms ?? 4000);
          session.cancel = finish;
          el.addEventListener('seeked', check);
          try {
            const observe = (_, frame) => {
              if (session.taken || session.cancel !== finish) return;
              if (Math.abs(frame.mediaTime - options.time) <= 0.1) {
                presented = true;
                check();
              } else {
                callback = el.requestVideoFrameCallback(observe);
              }
            };
            callback = el.requestVideoFrameCallback(observe);
            el.currentTime = options.time;
          } catch (error) { reject(error); finish(); }
        });
      }
      if (session.taken || el.seeking || changed(identity(el)) ||
          Math.abs(el.currentTime - options.time) > 0.1) return state(false);
      // A seeked handler can start playback before the queued play event arrives.
      if (!el.paused) el.pause();
      if (resume) session.resume = true;
      return {...state(!resume && confirmed && el.paused), ...(resume && {resume:true}),
        ...(!confirmed && {presentation_timeout:true})};
    } catch { return state(false); }
    finally { if (!session.resume) session.release(); }
  }
  if (phase !== 'frame') throw Error('Unknown video step');
  const time = options.time;
  const allow = options.allow_playback === true;
  const stop = changed(identity(el)) || (!el.paused && !allow && 'playback resumed');
  if (stop) return {missing:stop,stop:true};
  if (time >= expect.duration) return {missing:'outside duration'};
  const width = options.frame_width ?? 320;
  const height = Math.round(width * 9 / 16);
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height + 22;
  const g = canvas.getContext('2d');
  g.fillStyle = '#171719';
  g.fillRect(0,0,canvas.width,canvas.height);
  const sample = await new Promise(resolve => {
    let callback, done = false;
    const events = ['seeked','loadeddata',...(allow ? ['timeupdate'] : [])];
    function finish(result) {
      if (done) return;
      done = true;
      session.cancel = null;
      clearTimeout(timer);
      if (callback != null) el.cancelVideoFrameCallback(callback);
      for (const event of events) el.removeEventListener(event, currentFrame);
      resolve(result);
    }
    session.cancel = () => finish({missing:'user interaction',stop:true});
    const timer = setTimeout(()=>{
      currentFrame();
      if (!done) finish({missing:'frame timeout',clock:el.currentTime,...readiness()});
    }, options.frame_timeout_ms ?? 4000);
    function draw(source, actual, method) {
      const info = identity(el);
      const stopped = changed(info);
      const playing = !el.paused;
      if (stopped || (playing && !allow)) return finish({missing:stopped || 'playback resumed',stop:true});
      if (el.seeking || el.readyState < 2 || !Number.isFinite(actual) ||
          Math.abs(actual-time) > 0.1 || (!playing && Math.abs(el.currentTime-time) > 0.1)) return;
      try {
        const scale = Math.min(width/el.videoWidth,height/el.videoHeight);
        const w = el.videoWidth*scale, h = el.videoHeight*scale;
        g.drawImage(source,(width-w)/2,(height-h)/2,w,h);
        finish({actual,clock:el.currentTime,method:playing ? 'playback' : method,...info});
      } catch { finish({missing:'frame unavailable'}); }
    }
    // A paused or offscreen player may never schedule another compositor
    // callback. Check the decoded frame itself, never just the seek clock.
    // While it plays the clock runs ahead, but the frame still carries its own time.
    function currentFrame() {
      if (done) return;
      if (!el.paused && !allow) return finish({missing:'playback resumed',stop:true});
      if (el.seeking || el.readyState < 2) return;
      if ((el.paused && Math.abs(el.currentTime-time) > 0.1) || !globalThis.VideoFrame) return;
      let frame;
      try {
        frame = new VideoFrame(el);
        if (Number.isFinite(frame.timestamp)) draw(frame, frame.timestamp / 1e6, 'paused');
      } catch { /* A callback may still supply a readable frame. */ }
      finally { frame?.close(); }
    }
    function seek() {
      if (session.taken || done) return;
      session.target = time;
      el.currentTime = time;
    }
    function decoded(_, frame) {
      if (done) return;
      // A pause can arrive between presentation and this callback. For opt-in
      // playback always sample the timestamp and pixels from the same object.
      if (allow || !el.paused) {
        currentFrame();
        if (!done && !globalThis.VideoFrame)
          finish({missing:'timestamped playback frame unavailable'});
      } else {
        draw(el, frame.mediaTime, 'callback');
      }
      if (!done) callback = el.requestVideoFrameCallback(decoded);
    }
    try {
      if (el.currentTime === time) currentFrame();
      if (done) return;
      for (const event of events) el.addEventListener(event, currentFrame);
      callback = el.requestVideoFrameCallback(decoded);
      seek();
    } catch { finish({missing:'seek rejected'}); }
  });
  if (sample.missing) return sample;
  g.font = '13px sans-serif';
  g.fillStyle = '#fff';
  g.fillText(sample.actual.toFixed(3)+'s',5,height+16,width-10);
  try {
    const url = canvas.toDataURL('image/jpeg',0.85);
    const prefix = 'data:image/jpeg;base64,';
    const jpeg = url.startsWith(prefix) ? url.slice(prefix.length) : '';
    if (!jpeg) throw Error('Missing image');
    return {...sample,jpeg};
  } catch {
    return {missing:'player does not permit frame export',stop:true};
  }
}
