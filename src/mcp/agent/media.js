// For an already-playing, normally audible tab CEF cannot attach a new
// loopback until the next audio start. Tap the player's stream instead.
// Don't change its output routing, volume, play state or current time.
async ({start, seconds, selector, token, watch}) => {
  const key = Symbol.for('tachyon.media.v1');
  const current = window[key];
  if (!start) {
    if (!current || current.token !== token) throw Error('Player capture ended or the page changed');
    const data = current.finish();
    if (!data.length) throw Error('No audio received. Verify playback and media access.');
    let binary = '';
    for (let i=0; i<data.length; i+=16384) binary += String.fromCharCode(...data.subarray(i,i+16384));
    return btoa(binary);
  }
  if (current) throw Error('Player capture is already in progress');
  const target = selector && document.querySelector(selector);
  const player = selector && (!watch || target instanceof HTMLMediaElement) ? target :
    [...document.querySelectorAll('audio,video')].find(el=>!el.paused);
  if (!player?.captureStream) throw Error('No live tab audio. Start playback, then retry listen.');
  // An element playing a MediaStream may return the site's actual tracks.
  // Never stop those when the clip ends. Own only the cloned audio tracks.
  const sourceStream = player.srcObject instanceof MediaStream ? player.srcObject : player.captureStream();
  const tracks = sourceStream.getAudioTracks().map(track=>track.clone());
  if (!tracks.length) throw Error('Player exposes no audio track');
  const stream = new MediaStream(tracks);
  const stop = () => tracks.forEach(track=>track.stop());
  let ctx, node;
  const samples = new Int16Array(seconds*16000);
  let length = 0, timer;
  function finish() {
    clearTimeout(timer);
    if (node) { node.onaudioprocess = null; node.disconnect(); }
    stop();
    ctx?.close().catch(()=>{});
    if (window[key]?.token === token) delete window[key];
    return new Uint8Array(samples.buffer,0,length*2);
  }
  try {
    // Never open a speaker output for the capture graph. On pages without
    // sink selection, terminate the graph at a private, unplayed stream.
    ctx = new AudioContext({sampleRate:16000, sinkId:{type:'none'}});
    const source = ctx.createMediaStreamSource(stream);
    // ScriptProcessor also works for non-secure pages where worklets are unavailable.
    node = ctx.createScriptProcessor(1024,1,1);
    node.onaudioprocess = e => {
      const input = e.inputBuffer.getChannelData(0);
      for (let i=0; i<input.length && length<samples.length; ++i)
        samples[length++] = Math.round(Math.max(-1,Math.min(1,input[i]))*32767);
      e.outputBuffer.getChannelData(0).fill(0);
    };
    const sink = ctx.sinkId?.type === 'none' ? ctx.destination : ctx.createMediaStreamDestination();
    source.connect(node).connect(sink);
    window[key] = {token,finish};
    timer = setTimeout(finish, (seconds+10)*1000);
    await ctx.resume();
    return true;
  } catch (e) { finish(); throw e; }
}
