import assert from 'node:assert/strict';
import {webcrypto} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = name => readFileSync(new URL('../src/mcp/agent/' + name, import.meta.url), 'utf8');
const reader = name => '(input, ...args) => (' + source(name) + ')(input,' + source('mask.js') + ',...args)';
const page = reader('page.js');
const search = source('find.js');
const address = source('address.js');

test('a responsive Canvas clears a transient read failure without losing edits or other errors', async () => {
  const window={}, handlers=new Map();
  let slow=false;
  const port={
    addEventListener(_,fn){this.receive=fn;},
    removeEventListener(){},
    postMessage({id,patch}){
      if (slow) return;
      this.receive({data:{id,error:patch?'edit failed':undefined,result:{ready:true}}});
    }
  };
  const node=()=>({
    classList:{toggle(){}},querySelector:node,setAttribute(){},toggleAttribute(){},
    getBoundingClientRect:()=>({}),replaceChildren(){},remove(){},removeAttribute(){},
    cloneNode:()=>({...node(),style:{},contentWindow:{}}),
    after(frame){
      handlers.get('message')({source:frame.contentWindow,data:{canvasReady:{ready:true}},ports:[port]});
    }
  });
  const document={head:{append(){}},body:{},getElementById:node,querySelector:node,createElement:node};
  const mount=runInNewContext('('+source('canvas.js')+')',{
    window,document,location:{href:'canvas'},TextEncoder,
    addEventListener:(name,fn)=>handlers.set(name,fn),removeEventListener:name=>handlers.delete(name),
    setTimeout:fn=>setTimeout(fn,0),clearTimeout
  });
  mount('canvas','',{},'','');
  const read=window.__tachyonCanvas;
  await read({title:'Choices',html:'<main>'+ 'x'.repeat(1600000)+'</main>'});
  port.onmessage({data:{name:'answer',value:'one'}});
  slow=true;
  const failed=await read({after:0});
  assert.ok(failed.error);
  assert.equal(failed.health.ready,false);
  assert.equal(failed.events[0].value,'one');
  slow=false;
  const recovered=await read({after:failed.cursor});
  assert.equal(recovered.error,undefined);
  assert.equal(recovered.health.ready,true);
  assert.equal(recovered.events.length,0);
  await assert.rejects(read({patch:{slot:'change'}}));
  assert.equal((await read({})).error,'edit failed');
});

test('guarded player capture refuses a replacement document before opening the stream', async () => {
  let starts = 0;
  const window = {}, location = {href:'https://example.test/clip'};
  const player = {paused:false, captureStream(){ ++starts; throw Error('stream opened'); }};
  const document = {querySelectorAll:()=>[player]};
  const audio = runInNewContext('('+source('media.js')+')',{
    window,location,document,MediaStream:class {}
  });
  const start = () => audio({start:true,watch:true,guarded:true,seconds:1,token:'a'});
  await assert.rejects(start());
  window[Symbol.for('tachyon.playback.v1')] = {token:'b',samePage:()=>true};
  await assert.rejects(start());
  window[Symbol.for('tachyon.playback.v1')] = {token:'a',samePage:()=>false};
  await assert.rejects(start());
  assert.equal(starts,0);
  window[Symbol.for('tachyon.playback.v1')].samePage = () => true;
  await assert.rejects(start());
  assert.equal(starts,1);
});

test('audio cleanup leaves a replacement capture and its probe untouched', () => {
  const window = {}, media = Symbol.for('tachyon.media.v1'), probe = Symbol.for('tachyon.playback.v1');
  const release = runInNewContext('('+source('audio-release.js')+')',{window});
  let finished = 0;
  window[media] = {token:'new',finish(){ ++finished; delete window[media]; }};
  window[probe] = {token:'new'};
  release('old');
  assert.equal(finished,0);
  assert.equal(window[probe].token,'new');
  release('new');
  release('new');
  assert.equal(finished,1);
  assert.equal(window[probe],undefined);
});

test('capture tracks sample timing, independent of callback arrival time', async () => {
  const node = {disconnect(){},connect(){}};
  const track = {clone:()=>({stop(){}})};
  class MediaStream { getAudioTracks() { return [track]; } }
  class AudioContext {
    sampleRate = 16000;
    sinkId = {type:'none'};
    createMediaStreamSource() { return {connect:()=>node}; }
    createScriptProcessor() { return node; }
    async close() {}
    async resume() {}
  }
  const player = {paused:false,captureStream:()=>new MediaStream()};
  const audio = runInNewContext('('+source('media.js')+')',{
    window:{},AudioContext,MediaStream,setTimeout,clearTimeout,btoa,
    document:{querySelectorAll:()=>[player]}
  });
  await audio({start:true,seconds:1,token:'a'});
  const buffer = {getChannelData:()=>new Float32Array(1024)};
  for (const sample of [0,1024,3072,3584])
    node.onaudioprocess({playbackTime:sample/16000,inputBuffer:buffer,outputBuffer:buffer});
  const result = await audio({start:false,token:'a'});
  assert.equal(result.clock_gap_samples,1024);
  assert.equal(result.clock_overlap_samples,512);
});
const ready = `args => (${source('ready.js')})(args, ${address})`;
const view = source('view.js');

test('watch reports stalls and covering dialogs without mixing different players', async () => {
  class Player {
    getBoundingClientRect() { return {x:0,y:0,width:400,height:300}; }
  }
  const player = Object.assign(new Player(),{currentTime:3,readyState:4,isConnected:true,currentSrc:'private-url'});
  const watch = runInNewContext('('+source('playback.js')+')',{
    window:{},HTMLMediaElement:Player,location:{href:'page'},innerWidth:640,innerHeight:480,
    document:{querySelectorAll:()=>[player],elementFromPoint:()=>({closest:()=>({contains:()=>false})})}
  });
  const start = () => watch({token:'a',begin:true});
  const end = () => watch({token:'a',begin:false});
  assert.equal(await start(),true);
  const stalled = await end();
  assert.equal(stalled.advanced_seconds,0);
  assert.equal(stalled.start.dialog_over_player,true);
  await start();
  player.currentTime = 6;
  assert.equal((await end()).advanced_seconds,3);
  await start();
  player.currentSrc = 'different';
  const changed = await end();
  assert.equal(changed.changed,true);
  assert.equal(changed.advanced_seconds,undefined);
  assert.ok(!JSON.stringify(changed).includes('private-url'));
});

test('chart scales reject conflicting ticks, units, extrapolation and nonlinear intervals', async () => {
  const box = {checkVisibility:()=>true,getClientRects:()=>[{}],getBoundingClientRect:()=>({width:0,height:0})};
  function scale(labels) {
    const ticks = labels.map((textContent,i) => ({...box,textContent,closest:()=>null,
      getBoundingClientRect:()=>({x:i*50,width:0})}));
    const svg = {...box, isConnected:true, matches:()=>true, closest:s=>s==='svg' ? svg : null,
      querySelectorAll:s=>s==='text' ? ticks : []};
    const chart = runInNewContext('('+source('chart.js')+')',{document:{querySelectorAll:()=>[svg]}});
    return chart({selector:'svg',x_ticks:'text'}, ({axis}) => axis('x'));
  }
  const time = await scale(['0:01:00','0:01:05','0:01:10']);
  assert.equal(time.locate(68),80);
  assert.equal(time.locate('0:01:05'),50);
  assert.equal(time.estimate(25).value,62.5);
  assert.equal(time.estimate(25).exact,false);
  assert.equal(time.locate(71),null);
  assert.equal(time.estimate(-1),null);
  assert.equal(time.matchesTime('0:01:08'),true);
  assert.equal(time.matchesTime('1:08'),false);
  assert.equal(time.matchesTime('0:01:11'),false);
  const reversed = await scale(['100%','50%','0%']);
  assert.equal(reversed.estimate(75).value,25);
  for (const labels of [[],['1'],['1','100'],['1','10','100'],['1','1'],['1','2%'],['Mon','Tue'],['1,200','2,400']]) {
    const result = await scale(labels);
    assert.equal(result.estimate(25),null);
    assert.equal(result.locate(1),null);
  }
  assert.equal((await scale(['1','100'])).locate('100'),50);
  assert.equal((await scale(['Mon','Tue'])).locate('Tue'),50);
  assert.equal((await scale(['Mon','Mon'])).locate('Mon'),null);
  const clipped = await scale(Array.from({length:65},(_,i)=>String(i)));
  assert.equal(clipped.truncated,true);
  assert.equal(clipped.estimate(25),null);
});

test('chart hover settles and balances every hover in a page that draws no frames', async () => {
  const area = (left,top,width,height) => ({x:left,y:top,left,top,width,height,right:left+width,bottom:top+height});
  const rect = area(0,0,200,100);
  const label = {innerText:'', getBoundingClientRect:()=>area(0,110,40,10)};
  const tip = {hidden:true, dataset:{}, get innerText() { return label.innerText + ' views'; },
    querySelectorAll:()=>[label], getBoundingClientRect:()=>area(0,110,80,20)};
  let events = [], replies = true, observed = null;
  const plot = {isConnected:true, parentElement:null, matches:()=>false, contains:()=>true,
    getBoundingClientRect:()=>rect,
    dispatchEvent(e) {
      events.push(e.type);
      // A chart that draws its tooltip in a frame callback never replies here.
      if (e.type === 'mousemove' && replies) {
        label.innerText = 'Day ' + (e.clientX / 100 + 1);
        tip.hidden = false;
        observed?.();
      }
      if (e.type === 'mouseleave') tip.hidden = true;
    }};
  class MouseEvent { constructor(type, init) { Object.assign(this, init, {type}); } }
  class MutationObserver {
    constructor(fn) { this.fn = fn; }
    observe() { observed = this.fn; }
    disconnect() { observed = null; }
  }
  let nextTimer = 1, clock = 0, pumping = false;
  const timers = new Map();
  const pump = () => {
    if (pumping) return;
    pumping = true;
    queueMicrotask(() => {
      pumping = false;
      if (!timers.size) return;
      let soonest = null;
      for (const entry of timers.values()) if (!soonest || entry.at < soonest.at) soonest = entry;
      timers.delete(soonest.id);
      clock = soonest.at;
      soonest.fn();
      if (timers.size) pump();
    });
  };
  const fakeSetTimeout = (fn, ms = 0) => {
    const id = nextTimer++;
    timers.set(id, {id, at: clock + Math.max(0, Number(ms) || 0), fn});
    pump();
    return id;
  };
  const fakeClearTimeout = id => { timers.delete(id); };
  const hover = runInNewContext('('+source('chart-hover.js')+')', {
    document:{activeElement:null, querySelectorAll:()=>[tip], elementFromPoint:()=>plot},
    scrollX:0, scrollY:0, innerWidth:800, innerHeight:600, MouseEvent, PointerEvent:MouseEvent,
    MutationObserver, setTimeout:fakeSetTimeout, clearTimeout:fakeClearTimeout, requestAnimationFrame:()=>{}});
  const run = async a => {
    events = [];
    const result = await hover({a, plot, svg:null, rect, visible:el => !el.hidden,
      exact:(value,source) => ({value,source,exact:true}), unsupported:reason => ({status:'unsupported',reason})});
    for (const [enter, leave] of [['over','out'],['enter','leave']])
      for (const kind of ['pointer','mouse'])
        assert.equal(events.filter(t => t === kind+enter).length, events.filter(t => t === kind+leave).length);
    return result;
  };
  const shown = await run({positions:[0,0.5], tooltip_x:'b'});
  assert.equal(shown.status,'ok');
  assert.deepEqual([...shown.samples].map(s => s.actual_x.value),['Day 1','Day 2']);
  replies = false;
  const silent = await run({positions:[0,0.5], tooltip_x:'b'});
  assert.equal(silent.status,'unsupported');
  assert.equal(silent.samples.length,2);
  assert.ok(silent.samples.every(s => typeof s.reason === 'string' && s.reason.length > 0));
  assert.equal(events.filter(t => t === 'mousemove').length,1,'no hover follows an unanswered one');
});

function comparisonFixture(live=true) {
  const events = [], listeners = {}, changes = new Map([['src','current']]);
  const previous = {localName:'img',currentSrc:'earlier',complete:true,naturalWidth:480};
  const node = {
    localName:'img', dataset:{compare:'old',send:'choose'},getRootNode:()=>({getElementById:()=>previous}),
    setPointerCapture(){},matches:()=>false,closest:()=>null,
    setAttribute:(name,value)=>changes.set(name,value),hasAttribute:name=>changes.has(name),
    getAttribute:name=>changes.get(name),removeAttribute:name=>changes.delete(name),
  };
  class Channel { port1 = {postMessage:event=>events.push({...event})}; }
  const content = runInNewContext('('+source('canvas-content.js')+')',{
    MessageChannel:Channel,addEventListener:(type,fn)=>(listeners[type]??=[]).push(fn),
    document:{hidden:false}
  });
  content({},live,null);
  const fire = (type,args={})=>{
    let stopped = false;
    const e = {isTrusted:true,type,button:0,isPrimary:true,composedPath:()=>[node,{}],
      preventDefault(){},stopImmediatePropagation(){stopped=true;},...args};
    for (const fn of listeners[type]) if (!stopped) fn(e);
    return stopped;
  };
  return {events,fire,changes};
}

test('comparison holds never submit choices and only the active pointer can release',()=>{
  const {events,fire,changes} = comparisonFixture();
  fire('pointerdown',{isTrusted:false,pointerId:1});
  assert.equal(changes.get('src'),'current');
  fire('pointerdown',{pointerId:1});
  fire('pointerdown',{pointerId:2});
  fire('pointerup',{pointerId:2});
  assert.equal(changes.get('src'),'earlier');
  assert.equal(changes.has('data-comparing'),true);
  fire('pointercancel',{pointerId:1});
  fire('lostpointercapture',{pointerId:1});
  assert.equal(changes.get('src'),'current');
  assert.equal(fire('click'),true);
  assert.deepEqual(events,[{name:'comparison',value:'old',phase:'start'},{name:'comparison',value:'old',phase:'end'}]);
});

test('keyboard comparison restores on focus loss and standalone copies do not send events',()=>{
  for (const live of [true,false]) {
    const {events,fire,changes} = comparisonFixture(live);
    fire('keydown',{key:' '});
    fire('keydown',{key:' ',repeat:true});
    assert.equal(changes.get('src'),'earlier');
    fire('blur');
    assert.equal(changes.get('src'),'current');
    assert.equal(events.length,live ? 2 : 0);
  }
});

test('choices are picked by ID first, then by exact label, and never post feedback',async ()=>{
  const posted = [], listeners = {};
  let receive;
  const radio = (label,id,checked=false,disabled=false) => {
    const node = {localName:'input',type:'radio',name:'branch',value:label,checked,disabled,dataset:{send:'branch'},
      labels:[{textContent:' '+label+' ',dataset:id ? {canvasId:id} : {}}],
      matches:s=>s.includes('input[type=radio]'),closest:()=>null,getAttribute:()=>null,
      click(){
        for (const n of radios) n.checked = n===node;
        node.clicks = (node.clicks ?? 0)+1;
        // As a browser does for a scripted click: the page's handlers run, untrusted.
        for (const type of ['click','change'])
          for (const fn of listeners[type] ?? []) fn({type,isTrusted:false,composedPath:()=>[node]});
      }};
    return node;
  };
  const radios = [radio('Branch 1','b1',true),radio('Branch 2','b2'),radio('Same'),radio('Same'),
    radio('Locked',null,false,true),radio('b2','other')];
  class Channel { port1 = {postMessage:event=>posted.push(event),set onmessage(fn) { receive = fn; }}; }
  const content = runInNewContext('('+source('canvas-content.js')+')',{
    MessageChannel:Channel,addEventListener:(type,fn)=>(listeners[type]??=[]).push(fn),
    document:{hidden:false,querySelectorAll:s=>s==='*' ? [] : radios}
  });
  content({},true,null);
  const ask = async choose => {
    await receive({data:{id:1,choose}});
    return JSON.parse(JSON.stringify(posted.at(-1)));
  };
  assert.deepEqual((await ask('branch 2')).result,{id:'b2',label:'Branch 2',selected:true});
  assert.equal(radios[1].checked && !radios[0].checked,true);
  assert.equal((await ask('b2')).result.label,'Branch 2','an ID wins over a label');
  assert.equal(radios[1].clicks,1,'a selected choice is not clicked again');
  assert.match((await ask('Same')).error,/2 choices match/);
  assert.match((await ask('Locked')).error,/disabled/);
  assert.match((await ask('Branch 9')).error,/No radio/);
  assert.equal(posted.some(p=>'name' in p),false);
});

function playerFixture(VideoFrame, globals = {}) {
  const draws = [], labels = [], steps = [];
  let handler;
  const player = {id:'sample00001',ad:false,getVideoData(){return {video_id:this.id};},
    classList:{contains:()=>player.ad}};
  class Video extends EventTarget {
    buffered = {length:1,start:()=>0,end:()=>5};
    closest() { return player; }
    querySelectorAll() { return [{src:this.currentSrc,type:'video/mp4; codecs="avc1.42E01E, mp4a.40.2"'}]; }
    canPlayType(type) { return type.includes('vp9') ? 'probably' : ''; }
    getBoundingClientRect() { return {x:12,y:50,width:640,height:360}; }
    pause() { this.paused = true; }
    requestVideoFrameCallback(fn) { handler = fn; return 42; }
    cancelVideoFrameCallback() { handler = null; }
    set currentTime(t) {
      this.clock = t;
      steps.push(t);
      if (t===3) return queueMicrotask(()=>this.dispatchEvent(new Event('seeked')));
      if (t===4) player.id = 'sample00002';
      queueMicrotask(()=>{
        handler?.(0,{mediaTime:t-1});
        handler?.(0,{mediaTime:t-0.01});
        this.dispatchEvent(new Event('seeked'));
      });
    }
    get currentTime() { return this.clock; }
  }
  const el = Object.assign(new Video(),{duration:20,readyState:4,isConnected:true,localName:'video',
    paused:false,clock:2.5,currentSrc:'https://example.org/secret?token=hidden',videoWidth:640,videoHeight:360});
  const canvas = {
    getContext:()=>({fillRect(){},drawImage:(_, ...args)=>draws.push(args),fillText:s=>labels.push(s)}),
    toDataURL:()=> 'data:image/jpeg;base64,YQ=='
  };
  const [fn,release] = runInNewContext('[('+source('video.js')+'),('+source('video-release.js')+')]',{
    ...globals,VideoFrame,innerWidth:1000,innerHeight:500,
    HTMLMediaElement:Video,HTMLVideoElement:Video,URL,location:{href:'https://www.youtube.com/watch?v=sample00001'},
    document:{createElement:()=>canvas,querySelector:()=>null,querySelectorAll:()=>[el]},setTimeout,clearTimeout,
  });
  return {el,player,draws,labels,steps,canvas,release,read:options=>fn(el,options),park:()=>fn(null,{phase:'park'})};
}

test('site caption metadata follows the current page and never exposes track URLs', async () => {
  const {player,el,read} = playerFixture();
  const response = {videoDetails:{videoId:player.id},captions:{playerCaptionsTracklistRenderer:{
    captionTracks:[{languageCode:'de',kind:'asr',baseUrl:'https://example.test/token'}]
  }}};
  player.getPlayerResponse = ()=>response;
  assert.deepEqual(plain((await read({})).page_captions),[{source:'youtube',language:'de',automatic:true}]);
  response.videoDetails.videoId = 'sample00002';
  assert.equal((await read({})).page_captions,undefined);

  const itemStruct = {id:'123',video:{subtitleInfos:[{LanguageCodeName:'en',Url:'private'}]}};
  const media = runInNewContext('('+source('video.js')+')',{
    URL,HTMLMediaElement:el.constructor,innerWidth:1000,innerHeight:500,
    location:{href:'https://www.tiktok.com/@example/video/123'},
    document:{querySelector:()=>({textContent:JSON.stringify({
      __DEFAULT_SCOPE__:{'webapp.video-detail':{itemInfo:{itemStruct}}}
    })})}
  });
  assert.deepEqual(plain((await media(el,{})).page_captions),[{source:'tiktok',language:'en'}]);
  itemStruct.id = '234';
  assert.equal((await media(el,{})).page_captions,undefined);
});

// Results come from another realm. Compare their JSON.
const plain = value => JSON.parse(JSON.stringify(value));

test('media reports the exact error with URLs removed together with playback support', async () => {
  const {el,read} = playerFixture();
  el.error = {code:4,message:el.currentSrc};
  const status = await read({});
  assert.equal(status.error_code,4);
  assert.equal(status.error,'unsupported source');
  assert.equal(status.error_message,'https://example.org/[redacted]');
  assert.deepEqual([...status.declared_codecs],['avc1','mp4a']);
  assert.equal(status.support.avc,'unsupported');
  assert.equal(status.support.vp9,'probably');
  assert.equal(status.mse_support,null);
  assert.deepEqual(plain(status.description),{loaded:false,length:null,source:null,collapsed:null});
  assert.doesNotMatch(JSON.stringify(status),/secret|token/);
  el.error = {code:3,message:'CHUNK_DEMUXER_ERROR_APPEND_FAILED: (https://v16.tiktokcdn.com/a1b2/v.mp4?x-signature=SIGNED) ' +
    'blob:https://www.youtube.com/0f9e key ' + 'k7'.repeat(20)};
  assert.equal((await read({})).error_message, 'CHUNK_DEMUXER_ERROR_APPEND_FAILED: (https://v16.tiktokcdn.com/[redacted]) ' +
    'https://www.youtube.com/[redacted] key [redacted]');
});

test('successful media reads remove signed paths before returning decoder errors', async () => {
  const {el,read} = playerFixture();
  el.textTracks = [];
  const media = runInNewContext('('+source('page.js')+')',{
    window:{},crypto:webcrypto,HTMLMediaElement:el.constructor,document:{querySelector:()=>el}
  });
  for (const message of ['Playback stalled? Retry later.', 'Buffering? status=waiting', 'Ready?']) {
    el.error = {code:3,message};
    const status = await media({op:'media',args:{}},null,null,(_,options)=>read(options));
    assert.equal(status.error_message,message);
    assert.equal(status.error,'decode');
  }
  el.error = {code:3,message:'Playback failed: stream?sig=SHORT status=waiting'};
  const status = await media({op:'media',args:{}},null,null,(_,options)=>read(options));
  assert.doesNotMatch(JSON.stringify(status),/SHORT|sig=/);
  assert.match(status.error_message,/^Playback failed: stream.* status=waiting$/);
  for (const url of ["https://example.test/clip(1).mp4?sig=SHORT", "https://example.test/d'Art.mp4?sig=SHORT",
                     "clip(1).mp4?sig=SHORT", "/stream?sig=SHORT", "/a/b#SHORT",
                     "blob:https://example.test/d'Art(1)?sig=SHORT"]) {
    el.error = {code:3,message:'Playback failed ('+url+')'};
    const report = await media({op:'media',args:{}},null,null,(_,options)=>read(options));
    assert.equal(report.error_code,3);
    assert.doesNotMatch(JSON.stringify(report),/SHORT|sig=/);
    assert.match(report.error_message,/redacted/);
  }
});

test('paused video uses a timestamped frame without waiting for paint and rejects stale pixels', async () => {
  let closed = 0, stale = false;
  const {el,read,steps} = playerFixture(class {
    constructor(video) { this.timestamp = (video.currentTime - (stale ? 1 : 0)) * 1e6; }
    close() { ++closed; }
  });
  el.getBoundingClientRect = ()=>({x:0,y:-800,width:600,height:400});
  const ready = await read({phase:'prepare'});
  const frame = time => read({phase:'frame',time,expect:ready.expect,frame_timeout_ms:100});
  assert.equal((await frame(el.currentTime)).actual,2.5);
  assert.deepEqual(steps,[]);
  assert.equal((await frame(3)).actual,3);
  assert.equal(closed,2);
  stale = true;
  const miss = await frame(3);
  assert.equal(miss.jpeg,undefined);
  assert.equal(miss.in_view,false);
  assert.deepEqual(plain(miss.buffered),[[0,5]]);
  assert.ok(closed > 2);
});

test('video frames are taken one at a time with their own limits and put back afterwards', async () => {
  const {read,el,player,steps,draws,labels} = playerFixture();
  const ready = await read({phase:'prepare',video_id:'sample00001'});
  assert.equal(el.paused,true);
  assert.equal(ready.start,2.5);
  assert.equal(ready.expect.video_id,'sample00001');
  assert.doesNotMatch(JSON.stringify(ready),/secret|token/);
  const frame = time => read({phase:'frame',time,expect:ready.expect,frame_timeout_ms:100,frame_width:168});
  const first = await frame(1);
  assert.equal(first.actual,0.99);
  assert.equal(first.player_id,'sample00001');
  assert.equal(first.rect.x,12);
  assert.equal(first.jpeg,'YQ==');
  assert.equal(labels.at(-1),'0.990s');
  assert.equal((await frame(3)).missing,'frame timeout');
  assert.deepEqual(plain(await frame(25)),{missing:'outside duration'});
  assert.equal((await frame(2)).actual,1.99);
  const moved = await frame(4);
  assert.match(moved.missing,/mismatch/);
  assert.equal(moved.stop,true);
  player.id = 'sample00001';
  el.paused = false;
  assert.deepEqual(plain(await frame(5)),{missing:'playback resumed',stop:true});
  el.paused = true;
  assert.deepEqual(plain(await read({phase:'restore',time:2.5,expect:ready.expect})),{restored:true});
  assert.equal(el.currentTime,2.5);
  assert.deepEqual(steps,[1,3,2,4,2.5]);
  assert.equal(draws.length,2);
});

test('video frames refuse ads, mismatched players and failed media before seeking', async () => {
  const {read,el,player,steps,canvas} = playerFixture();
  assert.match((await read({phase:'prepare',video_id:'sample00002'})).unavailable,/mismatch/);
  player.ad = true;
  assert.equal((await read({phase:'prepare'})).unavailable,'ad playing');
  player.ad = false;
  el.error = {code:3,message:'PIPELINE_ERROR_DECODE: VDA Error 4'};
  const failed = await read({phase:'prepare'});
  assert.equal(failed.unavailable,'Video failed to load');
  assert.equal(failed.error_code,3);
  assert.equal(failed.error_message,'PIPELINE_ERROR_DECODE: VDA Error 4');
  assert.equal(failed.support.vp9,'probably');
  assert.deepEqual(steps,[]);
  assert.equal(el.paused,false);
  delete el.error;
  canvas.toDataURL = ()=>{throw Error('private URL');};
  const ready = await read({phase:'prepare'});
  const blocked = await read({phase:'frame',time:1,expect:ready.expect});
  assert.deepEqual(plain(blocked),{missing:'player does not permit frame export',stop:true});
});

function control(attrs = {}, fields = {}) {
  return {
    localName:'button', getAttribute:key=>attrs[key] ?? null, querySelector:()=>null,
    matches:name=>name.startsWith('a,'), closest:()=>null,
    checkVisibility:()=>true, getClientRects:()=>[{}], isConnected:true,
    ...fields,
  };
}

async function inspect(op, document, args = {}, window = {devicePixelRatio:2}) {
  if (op === 'snapshot') document.createTreeWalker = root => {
    const nodes = Array.from(root.querySelectorAll('*'));
    let i = 0;
    return {nextNode() {
      const el = nodes[i++];
      if (el && el.nodeType == null) {
        el.nodeType = 1;
        const matches = el.matches;
        el.matches = selector => selector.startsWith('a[href]') || matches(selector);
      }
      return el;
    }};
  };
  return runInNewContext('(' + page + ')(' + JSON.stringify({op,args,session:'test'}) + ')',
    {document,window,crypto:webcrypto,innerWidth:100,innerHeight:100,scrollX:0,scrollY:0,CSS:{escape:id=>id}});
}

test('restore waits for fresh ownership before resuming after a seek or timeout', async () => {
  for (const time of [2.5, 3]) {
    const {el,read,release} = playerFixture();
    let plays = 0;
    el.play = async () => { plays++; el.paused = false; };
    const opts = {token:'active',allow_playback:true,was_playing:true,time,frame_timeout_ms:100};
    const ready = await read({...opts,phase:'prepare'});
    el.clock = 1;
    const pending = read({...opts,phase:'restore',expect:ready.expect});
    const result = await pending;
    assert.equal(plays,0);
    assert.equal(result.resume,true);
    release('active');
    await read({...opts,phase:'resume',expect:ready.expect});
    assert.equal(plays,0);
  }
});

test('restore cancellation interrupts the matching seek and a pending hidden play', async () => {
  for (const stage of ['seek','play','timeout']) {
    const {el,read,release} = playerFixture();
    let plays = 0;
    el.play = () => { ++plays; el.paused = false; return new Promise(()=>{}); };
    const opts = {token:'active',allow_playback:true,was_playing:true,time:3,frame_timeout_ms:100};
    const ready = await read({...opts,phase:'prepare'});
    const step = phase => read({...opts,phase,expect:ready.expect});
    if (stage !== 'seek') {
      el.clock = 3;
      assert.equal((await step('restore')).resume,true);
    }
    const pending = step(stage === 'seek' ? 'restore' : 'resume');
    release('stale');
    assert.equal(plays,stage === 'seek' ? 0 : 1);
    if (stage !== 'timeout') release('active');
    assert.equal((await pending).restored,false);
    assert.equal(el.paused,true);
    assert.equal(el[Symbol.for('tachyon.video.capture')],undefined);
  }
});

test('playing fallback never labels mutable pixels with an earlier callback timestamp', async () => {
  const {el,read,draws} = playerFixture();
  const ready = await read({phase:'prepare',allow_playback:true});
  el.paused = false;
  const pending = read({phase:'frame',time:1,expect:ready.expect,allow_playback:true,frame_timeout_ms:100});
  el.clock = 1.07;
  const frame = await pending;
  assert.ok(frame.missing);
  assert.equal(draws.length,0);
  assert.equal(frame.jpeg,undefined);
});

test('pausing after a sample starts cannot relabel a later picture with a callback time', async () => {
  for (const bound of [false,true]) {
    const {el,read,draws} = playerFixture(bound ? class {
      constructor() { this.timestamp = 1070000; }
      close() {}
    } : undefined);
    const ready = await read({phase:'prepare',allow_playback:true});
    el.paused = false;
    const pending = read({phase:'frame',time:1,expect:ready.expect,allow_playback:true,frame_timeout_ms:100});
    el.clock = 1.07;
    el.paused = true;
    const frame = await pending;
    if (bound) {
      assert.equal(frame.actual,1.07);
      assert.equal(frame.jpeg,'YQ==');
    } else {
      assert.ok(frame.missing);
      assert.equal(draws.length,0);
      assert.equal(frame.jpeg,undefined);
    }
  }
});

test('paused restoration keeps the pause when play notification follows seeked', async () => {
  const {el,read} = playerFixture();
  el.paused = true;
  const ready = await read({phase:'prepare',allow_playback:true});
  el.addEventListener('seeked',()=>{
    el.paused = false;
    setTimeout(()=>el.dispatchEvent(new Event('play')),0);
  });
  // Deliver seeked in a later task, after presentation with seeking already false.
  const dispatch = el.dispatchEvent.bind(el);
  let deliver;
  const notified = new Promise(resolve=>{ deliver = resolve; });
  el.dispatchEvent = event => {
    if (event.type !== 'seeked') return dispatch(event);
    setTimeout(()=>{ dispatch(event); deliver(); },0);
    return true;
  };
  el.clock = 1;
  const result = await read({phase:'restore',expect:ready.expect,time:ready.start,allow_playback:true});
  await notified;
  assert.equal(result.restored,true);
  assert.equal(el.paused,true);
});

test('allow_playback takes a matching frame from a playing video and leaves it running', async () => {
  let ahead = 0;
  const {el,read,steps} = playerFixture(class {
    constructor(video) { this.timestamp = (video.currentTime + ahead) * 1e6; }
    close() {}
  });
  el.play = async () => { el.paused = false; };
  const ready = await read({phase:'prepare',allow_playback:true});
  assert.equal(ready.was_playing,true);
  assert.equal(el.paused,true);
  // The site starts the player again after every seek.
  el.paused = false;
  const frame = (time,allow_playback=true) =>
    read({phase:'frame',time,expect:ready.expect,frame_timeout_ms:100,allow_playback});
  ahead = 0.04;
  const taken = await frame(1);
  assert.equal(taken.method,'playback');
  assert.equal(taken.actual,1.04);
  assert.equal(taken.jpeg,'YQ==');
  assert.equal(el.paused,false);
  ahead = 0.5;
  assert.equal((await frame(2)).missing,'frame timeout','a frame from another moment never passes as this one');
  assert.deepEqual(plain(await frame(1,false)),{missing:'playback resumed',stop:true});
  // The site can also start it in its own handler for the seek, ahead of this one.
  el.paused = true;
  el.addEventListener('seeked',() => { el.paused = false; });
  assert.deepEqual(plain(await frame(3,false)),{missing:'playback resumed',stop:true});
  // Playing at the end: neither paused nor moved.
  const before = steps.length;
  const restore = options => read({phase:'restore',time:2.5,expect:ready.expect,...options});
  assert.deepEqual(plain(await restore({allow_playback:true,was_playing:true})),{restored:false,playing:true});
  assert.equal(steps.length,before);
  // It played before and the pause held, so it plays again.
  await read({phase:'prepare',allow_playback:true});
  assert.equal((await restore({allow_playback:true,was_playing:true})).resume,true);
  assert.deepEqual(plain(await restore({phase:'resume',allow_playback:true,was_playing:true})),{restored:true,playing:true});
  assert.equal(el.currentTime,2.5);
});

test('allow_playback restores a paused player unless the user took over', async () => {
  const listeners = new Map();
  const {el,read,steps} = playerFixture(undefined,{
    addEventListener:(name,fn)=>listeners.set(name,fn),removeEventListener:name=>listeners.delete(name)});
  el.play = () => { el.paused = false; el.dispatchEvent(new Event('play')); };
  el.clock = 3;
  el.paused = true;
  const ready = await read({phase:'prepare',allow_playback:true});
  assert.equal(ready.was_playing,false);
  el.addEventListener('seeked',() => el.play());
  el.clock = 9;
  el.play();
  const restore = () => read({phase:'restore',time:3,expect:ready.expect,allow_playback:true,was_playing:false,frame_timeout_ms:100});
  // The fake emits seeked but never presents time 3.
  assert.deepEqual(plain(await restore()),{restored:false,playing:false,presentation_timeout:true});
  assert.equal(el.currentTime,3);
  assert.equal(steps.at(-1),3);
  assert.equal(listeners.size,0);
  el.clock = 9;
  await read({phase:'prepare',allow_playback:true});
  const pending = restore();
  listeners.get('pointerdown')({isTrusted:true});
  assert.deepEqual(plain(await pending),{restored:false,playing:true});
  assert.equal(listeners.size,0);
  el.play();
  assert.equal(el.paused,false);
});

test('allow_playback cannot substitute a matching clock for a missing decoded timestamp', async () => {
  const {el,read,draws} = playerFixture(class {
    constructor() { this.timestamp = null; }
    close() {}
  });
  const ready = await read({phase:'prepare',allow_playback:true});
  el.paused = false;
  const frame = await read({phase:'frame',time:0,expect:ready.expect,allow_playback:true,frame_timeout_ms:100});
  assert.equal(frame.missing,'frame timeout');
  assert.equal(draws.length,0);
  await read({phase:'restore',time:ready.start,expect:ready.expect,allow_playback:true,was_playing:true});
  assert.equal(el.paused,false);
});

test('a video that was paused is paused again where it was, whatever its page does', async () => {
  const listeners = new Map();
  const {el,read,steps} = playerFixture(undefined,{
    addEventListener:(name,fn)=>listeners.set(name,fn),removeEventListener:name=>listeners.delete(name)});
  el.play = () => { el.paused = false; el.dispatchEvent(new Event('play')); };
  el.clock = 3;
  el.paused = true;
  const ready = await read({phase:'prepare'});
  el.addEventListener('seeked',() => el.play());
  el.clock = 9;
  el.play();
  const restore = () => read({phase:'restore',time:3,expect:ready.expect,frame_timeout_ms:100});
  // The fake emits seeked but never presents time 3.
  assert.deepEqual(plain(await restore()),{restored:false,presentation_timeout:true});
  assert.equal(el.currentTime,3);
  assert.equal(steps.at(-1),3);
  assert.equal(listeners.size,0);
  el.clock = 9;
  await read({phase:'prepare'});
  const pending = restore();
  listeners.get('pointerdown')({isTrusted:true});
  assert.deepEqual(plain(await pending),{restored:false});
  assert.equal(listeners.size,0);
  el.play();
  assert.equal(el.paused,false);
});

test('capture cleanup is scoped, safe after detachment and leaves the player alone', async () => {
  const listeners = new Map();
  const {el,read,release,steps} = playerFixture(undefined,{
    addEventListener:(name,fn)=>listeners.set(name,fn), removeEventListener:name=>listeners.delete(name)});
  await read({phase:'prepare',token:'active'});
  release('old');
  assert.ok(listeners.size);
  el.isConnected=false;
  el.paused=false;
  release('active');
  release('active');
  assert.equal(listeners.size,0);
  assert.equal(el[Symbol.for('tachyon.video.capture')],undefined);
  assert.equal(el.paused,false);
  assert.deepEqual(steps,[]);
});

test('late video work cannot seek or restore another capture on the same player', async () => {
  const {el,read,steps} = playerFixture();
  const first = await read({phase:'prepare',token:'first'});
  const pending = read({phase:'frame',token:'first',expect:first.expect,time:3});
  const next = await read({phase:'prepare',token:'next'});
  assert.ok((await pending).stop);
  assert.ok((await read({phase:'frame',token:'first',expect:first.expect,time:5})).stop);
  assert.equal((await read({phase:'restore',token:'first',expect:first.expect,time:first.start})).restored,false);
  assert.deepEqual(steps,[3]);
  assert.ok((await read({phase:'frame',token:'next',expect:next.expect,time:7})).jpeg);
  assert.equal((await read({phase:'restore',token:'next',expect:next.expect,time:2.5})).restored,true);
  assert.equal(el.currentTime,2.5);
  assert.equal(el[Symbol.for('tachyon.video.capture')],undefined);
});

test('default restoration pauses a site restart and in-flight user input cancels seeks', async () => {
  for (const name of ['pointerdown','wheel','keydown','touchstart','seeking']) {
    const listeners = new Map();
    const {el,read,steps} = playerFixture(undefined,{
      addEventListener:(name,fn)=>listeners.set(name,fn),removeEventListener:name=>listeners.delete(name)});
    el.paused = true;
    const {expect} = await read({phase:'prepare'});
    const frame = read({phase:'frame',time:3,expect,frame_timeout_ms:800});
    el.paused = false;
    el.clock = 11;
    if (name === 'seeking') el.dispatchEvent(new Event('seeking'));
    else listeners.get(name)?.({isTrusted:true});
    assert.equal((await frame).missing,'user interaction');
    assert.equal((await read({phase:'restore',time:2.5,expect})).restored,false);
    assert.deepEqual(steps,[3]);
    assert.equal(el.paused,false);
  }
  const {el,read} = playerFixture();
  const {expect} = await read({phase:'prepare'});
  el.clock = 9;
  el.paused = false;
  let present, registrations = 0;
  el.requestVideoFrameCallback = fn => { present = fn; return ++registrations; };
  const restoring = read({phase:'restore',time:2.5,expect});
  await new Promise(resolve => setTimeout(resolve,200));
  el.paused = false;
  el.dispatchEvent(new Event('play'));
  assert.equal(el.paused,true);
  present(0,{mediaTime:4});
  assert.equal(registrations,2);
  present(0,{mediaTime:2.5});
  assert.equal((await restoring).restored,true);
  assert.equal(el.currentTime,2.5);
  el.paused = false;
  el.dispatchEvent(new Event('play'));
  assert.equal(el.paused,false);
});

test('isolated input reporter includes subframes, wheel bursts and repeated keys', () => {
  const rust = readFileSync(new URL('../src/webview.rs', import.meta.url), 'utf8');
  const script = rust.match(/const INPUT_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];
  for (const main of [false,true]) {
    const listeners = {}, sent = [];
    const window = {__tachyonInteraction:payload=>sent.push(payload)};
    if (main) window.top = window;
    runInNewContext(script,{window,devicePixelRatio:1,performance:{timeOrigin:1000,now:()=>80},Date:{now:()=>1083},
      addEventListener:(name,fn)=>{ listeners[name] = fn; }});
    const fire = (name,fields = {}) => listeners[name]({isTrusted:true,timeStamp:45,...fields});
    fire('pointerdown',{pointerType:'mouse'});
    fire('pointerdown',{pointerType:'touch'});
    fire('keydown',{isTrusted:false});
    assert.deepEqual(sent.splice(0),['mouse:1045:1048:35','touch:1045:1048:35']);
    fire('pointerdown',{pointerType:'mouse',button:2});
    fire('wheel',{deltaY:-5});
    fire('keydown',{repeat:true});
    assert.deepEqual(sent.splice(0),['right:1045:1048:35','up:1045:1048:35','repeat:1045:1048:35']);
    for (let i = 0; i < 10; i++) { fire('wheel'); fire('keydown',{repeat:true}); }
    assert.equal(sent.length,20);
  }
});

test('drag counts only what the page did after the press and cleans up', () => {
  const listeners = new Map();
  let report;
  class MutationObserver {
    constructor(fn) { report = fn; }
    observe() {}
    takeRecords() { return []; }
    disconnect() { report = null; }
  }
  const window = {navigation:new EventTarget()};
  let under = 'div';
  const drag = runInNewContext('('+source('drag.js')+')',{window,MutationObserver,
    document:{elementFromPoint:()=>under === 'shadow' ?
      {localName:'x-card',shadowRoot:{elementFromPoint:()=>({localName:'iframe'})}} : {localName:under}},
    addEventListener:(name,fn)=>listeners.set(name,fn),
    removeEventListener:(name,fn)=>listeners.get(name) === fn && listeners.delete(name)});
  const points = [{x:1,y:1},{x:2,y:2}];
  const step = (phase,token='a') => plain(drag({phase,token,points}));
  step('watch');
  report([{}]);
  step('pressed');
  assert.deepEqual(step('read'),{started:false,cancelled:false,dropped:false,changes:0,framed:false});
  // The page may still cancel its dragstart after this listener ran.
  const start = {isTrusted:true,defaultPrevented:false};
  listeners.get('dragstart')(start);
  assert.equal(step('read').started,true);
  start.defaultPrevented = true;
  assert.equal(step('read').started,false);
  assert.equal(step('read').cancelled,true);
  listeners.get('drop')({isTrusted:false});
  assert.equal(step('read').dropped,false,'a drop the page made up is not a drop');
  listeners.get('drop')({isTrusted:true});
  report([{},{}]);
  assert.deepEqual(step('end'),{started:false,cancelled:true,dropped:true,changes:2,framed:false});
  assert.equal(listeners.size,0);
  assert.equal(report,null);
  assert.deepEqual(step('read'),{navigated:true});
  for (const change of [() => window.navigation.dispatchEvent(new Event('currententrychange')),
    () => listeners.get('load')({target:{localName:'iframe'}}), () => listeners.get('pagehide')()]) {
    step('watch');
    change();
    assert.deepEqual(step('read'),{navigated:true});
    assert.equal(listeners.size,0);
  }
  for (under of ['iframe','shadow']) {
    step('watch','b');
    assert.equal(step('end','b').framed,true,under);
  }
});

test('drag ends keep the scroll position they were found at', async () => {
  const scrolls = [];
  const target = control({}, {scrollIntoView:opts=>scrolls.push(opts.block),
    getBoundingClientRect:()=>({left:10,top:10,right:30,bottom:30,width:20,height:20})});
  target.contains = node => node === target;
  const doc = {querySelector:()=>target,elementFromPoint:()=>target};
  for (const scroll of ['center','nearest','none'])
    assert.deepEqual(plain(await inspect('point',doc,{selector:'a',scroll})),{x:20,y:20});
  assert.deepEqual(scrolls,['center','nearest']);
  await assert.rejects(inspect('point',doc,{x:100,y:5,scroll:'none'}),/outside the 100 by 100 viewport/);
  assert.deepEqual(plain(await inspect('point',doc,{x:100,y:5})),{x:100,y:5});
});

test('ordinary text beside controls participates in snapshots and their change baselines',async()=>{
  const heading = control({}, {innerText:'First month free',localName:'h1',matches:()=>false});
  const price = control({}, {localName:'div',matches:()=>false,nodeType:1});
  const copy = {nodeType:3,nodeValue:'Then $49 per month',parentElement:price};
  const hidden = control({}, {checkVisibility:()=>false});
  const nodes = [heading,{nodeType:3,nodeValue:heading.innerText,parentElement:heading},
    price,copy,{nodeType:3,nodeValue:'hidden price',parentElement:hidden},
    control({}, {innerText:'Submit'}),control({}, {localName:'iframe'}),
    control({}, {nodeType:1,matches:()=>false,shadowRoot:{}})];
  const body = control({}, {matches:()=>false,querySelectorAll:()=>nodes});
  const win = {};
  const first = await inspect('snapshot',{body},{},win);
  assert.match(first.view,/First month free\nThen \$49 per month\n.*Submit/);
  assert.equal(first.view.match(/First month free/g).length,1);
  assert.doesNotMatch(first.view,/hidden price/);
  assert.deepEqual({...first.uninspected},{frames:1,shadowRoots:1});
  copy.nodeValue='Then $99 per month';
  const changed=await inspect('snapshot',{body},{changes:true},win);
  assert.equal(changed.insert,copy.nodeValue);
  assert.equal(changed.base,first.revision);
  const again=await inspect('snapshot',{body},{changes:true},win);
  assert.equal(again.base,changed.revision);
  assert.equal(again.insert,'');
});

test('long labels, links and fallback text have reachable tails', async()=>{
  const label='x'.repeat(260)+' renewal clause';
  const href='https://example.test/'+'z'.repeat(250)+'/last';
  const link=control({'aria-label':label},{localName:'a',href});
  const body=control({}, {matches:()=>false,querySelectorAll:()=>[link]});
  const full=await inspect('snapshot',{body});
  assert.ok(full.view.includes(label) && full.view.endsWith(href));
  for(const scope of [body,control({}, {matches:()=>false,querySelectorAll:()=>[],innerText:label})]) {
    // Keep the same document. New documents have different random element IDs.
    const win={};
    let offset=0, value='';
    do {
      const part=await inspect('snapshot',{body:scope},{limit:73,offset},win);
      assert.ok(part.view.length<=73 && (part.next==null || part.next>offset));
      value+=part.view;
      offset=part.next;
    } while(offset!=null);
    assert.ok(value.includes(label));
    if(scope===body) assert.ok(value.endsWith(href));
  }
});

// A small element tree for the readers: enough selectors, text layout and tree walking to
// nest wrappers the way documentation sites do.
function tree(tag, attrs = {}, ...kids) {
  const el = {nodeType:1, localName:tag, attrs, childNodes:[], parentElement:null, isConnected:true,
    href:attrs.href?.startsWith('#') ? 'https://docs.test/page' + attrs.href : attrs.href, title:attrs.title ?? '',
    display:attrs.display ?? (/^(a|span|button|code)$/.test(tag) ? 'inline' : 'block'), ownerDocument:{URL:'https://docs.test/page#top'},
    getAttribute:key => attrs[key] ?? null, hasAttribute:key => key in attrs,
    checkVisibility:() => true, getClientRects:() => [{}],
    matches:selector => selector.split(',').some(part => {
      const m = part.trim().match(/^([a-z][\w-]*)?((?:\[[^\]]+\]|:not\([^)]*\))*)$/);
      if (!m || (m[1] && m[1] !== tag)) return false;
      return [...m[2].matchAll(/\[([\w-]+)(?:=([^\]]+))?\](?!\))/g)].every(([,key,want]) =>
        want === undefined ? key in attrs : attrs[key] === want);
    }),
    contains(node) { for (; node; node = node.parentElement) if (node === el) return true; return false; },
    closest(selector) { for (let n = el; n; n = n.parentElement) if (n.matches(selector)) return n; return null; },
    querySelectorAll:selector => descendants(el).filter(n => n.nodeType === 1 && (selector === '*' || n.matches(selector))),
    querySelector:selector => el.querySelectorAll(selector)[0] ?? null,
    get innerText() {
      return el.childNodes.map(n => n.nodeType === 3 ? n.nodeValue : n.display === 'inline' ? n.innerText : '\n' + n.innerText + '\n')
        .join('').replace(/\n+/g, '\n').trim();
    },
  };
  for (const kid of kids) {
    const node = typeof kid === 'string' ? {nodeType:3, nodeValue:kid} : kid;
    node.parentElement = el;
    el.childNodes.push(node);
  }
  return el;
}
const descendants = el => (el.childNodes ?? []).flatMap(n => [n, ...descendants(n)]);
// The globals page.js needs over such a tree. Reuse one to keep the page's state.
function treeContext(body, extra) {
  const document = {body, createTreeWalker:root => {
    const nodes = descendants(root);
    let i = 0;
    return {nextNode:() => nodes[i++]};
  }};
  return {document, window:{}, crypto:webcrypto, location:{href:'https://docs.test/page'},
    getComputedStyle:el => ({display:el.display}), ...extra};
}
function runTree(op, args, body, extra) {
  const code = `(${page})(${JSON.stringify({op,args})},${args.find ? search : 'null'},${args.view ? view : 'null'})`;
  return plain(runInNewContext(code, treeContext(body, extra)));
}
const rowsOf = result => result.view.replace(/^\[[^\]]+\] /gm, '').split('\n');

test('nested wrappers, wrapped controls and button words appear once and keep every control', () => {
  const body = tree('body', {},
    tree('div', {role:'presentation'}, tree('div', {tabindex:'0'}, tree('div', {role:'presentation'},
      tree('pre', {}, tree('span', {}, 'uv init'), ' weather')))),
    tree('ul', {}, tree('li', {}, tree('a', {href:'https://docs.test/intro'}, 'Intro')),
      tree('li', {}, 'See ', tree('a', {href:'#setup'}, 'setup'), ' first')),
    tree('button', {'aria-label':'Search the docs','aria-disabled':'false'}, 'Search', tree('span', {}, 'Ctrl K')),
    tree('div', {role:'alert'}, 'Saved ', tree('button', {}, 'Undo')),
    tree('a', {href:'https://docs.test/plan'}, tree('h3', {}, 'Annual'), tree('p', {}, '$49')),
    tree('td', {}, tree('p', {}, 'Only once')));
  assert.deepEqual(rowsOf(runTree('snapshot', {}, body)), [
    'div', 'pre uv init weather', 'a Intro https://docs.test/intro', 'li See setup first', 'a setup #setup',
    'button Search the docs', 'Ctrl K', 'alert', 'Saved', 'button Undo',
    'a Annual $49 https://docs.test/plan', 'td Only once']);
});

test('a snapshot that stops early says how to continue and when a row was split', () => {
  const body = tree('body', {}, tree('p', {}, 'x'.repeat(25)), tree('p', {}, 'last'));
  const first = runTree('snapshot', {limit:20, selector:undefined}, body);
  assert.deepEqual(first.continue_with, {offset:1});
  assert.equal(first.last_row_continues, true);
  assert.equal(first.first_row_continues_previous, undefined);
  const second = runTree('snapshot', {limit:20, offset:1}, body);
  assert.equal(second.first_row_continues_previous, true);
  assert.equal(second.last_row_continues, undefined);
  assert.equal(second.continue_with, undefined);
});

test('article text leaves out menus and contents lists, says so, and keeps warnings and tabs', () => {
  const link = (href, text, attrs = {}) => tree('li', {}, tree('a', {href, ...attrs}, text));
  const main = tree('main', {},
    tree('nav', {}, tree('a', {href:'https://docs.test/'}, 'Home')),
    tree('h1', {}, 'Install'),
    tree('div', {}, tree('h2', {}, 'On this page'), tree('ul', {}, link('#a','First'), link('#b','Second'))),
    tree('aside', {}, 'Caution: back up first. ', tree('a', {href:'https://docs.test/b'}, 'How')),
    tree('aside', {}, tree('a', {href:'https://docs.test/c'}, 'Related page')),
    tree('ul', {role:'tablist'}, link('#npm','npm',{role:'tab'}), link('#yarn','Yarn',{role:'tab'})),
    tree('div', {}, tree('p', {}, 'Run ', tree('code', {}, 'init'), ' now.')));
  const result = runTree('read', {view:'article'}, tree('body', {}, main));
  assert.equal(result.text.replace(/\n+/g,'|'), 'Install|Caution: back up first. How|npm|Yarn|Run init now.');
  assert.equal(result.excluded.navigation_blocks, 3);
  const hit = runTree('read', {view:'article', find:'Related'}, tree('body', {}, main));
  assert.equal(hit.matches.length, 0);
  assert.equal(hit.found_outside_view, true);
  assert.equal(runTree('read', {view:'article', find:'absent'}, tree('body', {}, main)).found_outside_view, undefined);
});

test('a table search names the columns of the row it found and marks cut excerpts', () => {
  const cells = (tag, ...text) => tree('tr', {}, ...text.map(t => tree(tag, {}, t)));
  const body = tree('body', {}, tree('table', {}, cells('th','Country','VAT'), cells('td','Austria','20%'), cells('td','Germany','19%')));
  const {matches} = runTree('read', {view:'tables', find:'germany', context:500}, body);
  assert.deepEqual(matches[0].columns, ['Country','VAT']);
  const sparse = tree('body', {}, tree('table', {},
    tree('tr', {}, tree('th', {}, 'Country'), tree('th', {'aria-colindex':'3'}, 'VAT')),
    cells('td','Germany','','19%')));
  const masked = runTree('read', {view:'tables', find:'germany', mask:true}, sparse);
  assert.deepEqual(masked.matches[0].columns, ['Country',null,'VAT']);
  assert.equal(matches[0].cut, undefined);
  assert.equal(runTree('read', {find:'germany', context:0}, tree('body', {}, tree('p', {}, 'in Germany today'))).matches[0].cut, 'both');
});

test('capture padding includes external outlines and checks the final pixel budget', async () => {
  const target = control({}, {getBoundingClientRect:()=>({x:2,y:5,width:30,height:10})});
  const doc = {querySelector:()=>target};
  const region = await inspect('measure',doc,{selector:'button',padding:4});
  assert.deepEqual({...region.clip},{x:0,y:1,width:36,height:18,scale:1});
  assert.equal(region.viewport.dpr,2);
  const big = {region:{x:0,y:0,width:4000,height:4000},padding:1};
  await assert.rejects(inspect('clip',doc,big),/megapixels/);
  const outside = {region:{x:90,y:25,width:20,height:30}};
  await assert.rejects(inspect('measure',doc,outside),/entire target/);
  assert.equal((await inspect('clip',doc,outside)).width,20);
});

test('snapshot identifies active options, accessible counts and dialog links', async () => {
  const nodes = [
    control({'aria-label':'Annual','role':'tab','aria-selected':'true','aria-pressed':'false'}),
    control({'role':'checkbox','aria-checked':'mixed','aria-disabled':'true'}, {innerText:'Include all'}),
    control({'aria-label':'12,345'}, {localName:'span',innerText:'12',matches:()=>false}),
    control({}, {localName:'a',innerText:'Sign in',closest:()=>({})}),
  ];
  const body = control({}, {localName:'body',matches:()=>false,querySelectorAll:()=>nodes});
  const result = await inspect('snapshot',{body});
  assert.match(result.view, /tab Annual pressed=false selected/);
  assert.match(result.view, /checkbox Include all checked=mixed disabled/);
  assert.match(result.view, /span 12,345/);
  assert.match(result.view, /Sign in in-dialog/);
});

test('duplicate controls keep their own IDs and point to visible row context after reordering',async()=>{
  const win={};
  const book=title=>{
    const row=control({}, {nodeType:1,localName:'div',matches:()=>false});
    return [row,{nodeType:3,nodeValue:title,parentElement:row},control({}, {innerText:'Details',parentElement:row})];
  };
  const a=book('Book A'), b=book('Book B');
  let nodes=[...a,...b];
  const doc={body:control({}, {matches:()=>false,querySelectorAll:()=>nodes})};
  const scan=()=>inspect('snapshot',doc,{},win);
  const first=await scan();
  const [idA,idB]=Object.keys(first.context_rows);
  assert.notEqual(idA,idB);
  assert.equal(first.context_rows[idA],0);
  assert.equal(first.context_rows[idB],2);
  nodes=[...b,...a];
  const reversed=await scan();
  assert.equal(reversed.context_rows[idA],2);
  assert.equal(reversed.context_rows[idB],0);
  b[1].nodeValue='Book A';
  assert.equal((await scan()).context_rows[idB],null);
  nodes=a;
  assert.equal((await scan()).context_rows,undefined);
});

test('shadow and iframe boundaries are scoped, masked, and stale after replacement or navigation',async()=>{
  const win={};
  const host=control({}, {nodeType:1,localName:'order-card',matches:()=>false});
  const button=control({}, {innerText:'Track order'});
  const slot=control({}, {localName:'slot',assignedNodes:()=>[
    {nodeType:3,nodeValue:'Slot text',parentElement:host}
  ]});
  const shadow={host,nodeType:11,querySelector:()=>null,contains:el=>el===button,
    querySelectorAll:selector=>selector==='*' ? [button,
      {nodeType:3,nodeValue:'Track order',parentElement:button},slot,
      {nodeType:3,nodeValue:'Then $49',parentElement:null}] : []};
  host.shadowRoot=shadow;
  const frame=control({}, {localName:'iframe',title:'Delivery'});
  const other=control({}, {localName:'iframe',title:'Delivery',contentDocument:null});
  const child=control({}, {innerText:'Extend return deadline'});
  const body=control({}, {localName:'body',matches:()=>false,innerText:'Return by Friday a@example.test',querySelectorAll:()=>[child]});
  const childDoc={defaultView:{frameElement:frame},body,contains:el=>el===child};
  frame.contentDocument=childDoc;
  body.ownerDocument=child.ownerDocument=childDoc;
  const doc={body:control({}, {matches:()=>false,querySelectorAll:()=>[host,frame,other]})};
  const scan=args=>inspect('snapshot',doc,args,win);
  const readAt=args=>inspect('read',doc,args,win);
  const ids=result=>[...result.view.matchAll(/^\[([^\]]+)\]/gm)].map(m=>m[1]);
  const first=await scan({});
  const [widget,local,foreign]=ids(first);
  assert.ok(widget && local && foreign && local!==foreign);
  assert.match(first.view,/open-shadow/);
  assert.match(first.view,/frame-unavailable/);
  assert.doesNotMatch(first.view,/Track order|Friday/);
  const inner=await scan({within:widget});
  assert.equal(inner.view.match(/Track order/g).length,1);
  assert.equal(inner.view.match(/Slot text/g).length,1);
  const text='Track order\nSlot text\nThen $49';
  assert.equal((await readAt({within:widget})).text,text);
  const sections=await read('',{within:widget,view:'sections',report:{}},null,doc.body,win);
  assert.equal(sections.text,text);
  assert.deepEqual(sections.report.currency_markers,['$']);
  assert.equal(ids((await scan({within:widget})))[0],ids(inner)[0]);
  assert.equal((await readAt({within:local,mask:true})).text,'Return by Friday [email]');
  const page=await scan({within:local});
  assert.equal(page.frame.references,'read and snapshot');
  const [ref]=ids(page);
  await assert.rejects(readAt({within:foreign}),/same-origin/);
  await assert.rejects(readAt({within:widget,element:ref}),/outside/);
  await assert.rejects(inspect('point',doc,{element:ref},win),/frame/i);
  frame.contentDocument={...childDoc};
  await assert.rejects(readAt({within:local}),/stale/);
  await assert.rejects(readAt({element:ref}),/stale/);
  assert.notEqual(ids(await scan({}))[1],local);
  host.isConnected=false;
  await assert.rejects(scan({within:widget}),/stale/);
});

test('a late confirmation and Cancel precede background content without repeating on page two',async ()=>{
  const background = control({}, {innerText:'Background '.repeat(24)});
  const cancel = control({}, {innerText:'Cancel',closest:()=>dialog});
  const confirm = control({}, {innerText:'Replace',disabled:true,closest:()=>dialog});
  const dialog = control({'aria-label':'New test'},{
    localName:'tp-yt-paper-dialog',innerText:'Deletes the running test for user@example.org.',
    closest:s=>s.startsWith('dialog')?dialog:null,querySelectorAll:()=>[cancel,confirm]
  });
  const hidden = control({}, {checkVisibility:()=>false,innerText:'Invisible'});
  const body = control({}, {matches:()=>false,querySelector:()=>dialog,
    querySelectorAll:s=>s.startsWith('dialog')?[hidden,dialog]:[background,hidden,dialog,cancel,confirm]});
  const first = await inspect('snapshot',{body},{limit:210,mask:true});
  assert.match(first.view,/New test Deletes the running test for \[email\]/);
  assert.match(first.view,/Cancel in-dialog/);
  assert.match(first.view,/Replace disabled in-dialog/);
  assert.doesNotMatch(first.view,/Background|Invisible|example.org/);
  assert.equal(first.next,3);
  const next = await inspect('snapshot',{body},{offset:first.next,mask:true});
  assert.match(next.view,/Background/);
  assert.doesNotMatch(next.view,/Cancel|Deletes|Replace/);
  assert.equal(next.next,null);
});

test('masked account snapshots keep the selected channel and omit other names, emails and link parameters', async ()=>{
  const row = selected=>({matches:()=>selected});
  const nodes = [true,false].map(active=>control({'aria-selected':String(active)}, {
    localName:'a',innerText:active?'Main contact@example.org':'Other name',href:'https://example.org/a?secret#hash',
    closest:sel=>sel==='.account'?row(active):null
  }));
  const body=control({}, {localName:'body',matches:()=>false,querySelectorAll:()=>nodes,innerText:'Other name'});
  const args={account_rows:'.account',mask:true};
  const result = await inspect('snapshot',{body},args);
  assert.match(result.view,/Main \[email\] selected/);
  assert.doesNotMatch(result.view,/Other name|contact@|secret|hash/);
  nodes.length=0;
  assert.equal((await inspect('snapshot',{body},args)).view,'');
});

test('page status reports only requested evidence and treats conflicting or dialog-only signs as unknown',()=>{
  const elements = {
    out:[control({}, {closest:()=>({})})], handle:[control({}, {innerText:'@Channel'})],
    rows:[control(),control(),control({}, {checkVisibility:()=>false})],
    confirmed:[control()]
  };
  const status=runInNewContext('('+source('page-status.js')+')',{
    document:{readyState:'complete',querySelectorAll:key=>elements[key]??[]}
  });
  const options={signed_in:'account',signed_out:'out',current_handle:'handle',expected_handle:'@channel',sections:'rows',confirmation:'confirmed'};
  const first=status(options);
  assert.equal(first.account,'unknown');
  assert.equal(first.dialog_sign_in,true);
  assert.equal(first.handle_matches,true);
  assert.equal(first.sections,2);
  assert.equal(first.confirmation,true);
  assert.doesNotMatch(JSON.stringify(first),/@channel/i);
  elements.account=[control()];
  assert.equal(status(options).account,'signed_in_marker');
  elements.out.push(control());
  elements.handle.push(control({}, {innerText:'@Other'}));
  assert.equal(status(options).account,'unknown');
  assert.equal(status(options).handle_matches,null);
});

test('only an unambiguous visible setting returns state without page labels',()=>{
  const label = control({}, {innerText:'Private   preference'});
  const field = control({}, {checked:false, labels:[label], matches:s=>s===':disabled'});
  const toggle = control({'aria-label':'Private preference','aria-checked':'mixed'});
  const fields = [field,control({'aria-label':'Private preference'},{checkVisibility:()=>false})];
  const status=runInNewContext('('+source('page-status.js')+')',{
    document:{readyState:'complete',querySelectorAll:css=>css.startsWith('input')?fields:css==='#prompt'?[field]:[]}
  });
  const query={checkbox_label:'Private preference',consent:'#prompt',verification:'#missing'};
  const result=status(query);
  assert.equal(result.consent,true);
  assert.equal(result.verification,false);
  assert.equal(result.checkbox.checked,false);
  assert.equal(result.checkbox.disabled,true);
  assert.doesNotMatch(JSON.stringify(result),/preference|prompt/);
  fields.push(toggle);
  assert.equal(status(query).checkbox_matches,2);
  assert.equal(status(query).checkbox,undefined);
  fields.shift();
  assert.equal(status(query).checkbox.checked,null);
  assert.equal(status({checkbox_label:'missing'}).checkbox_matches,0);
});

test('a covered target is centered once and identifies the covering dialog', async () => {
  const scrolls = [];
  const target = control({}, {contains:()=>false,scrollIntoView:opts=>scrolls.push(opts),
    getBoundingClientRect:()=>({left:10,top:15,right:110,bottom:45,width:100,height:30})});
  const blocker = control({role:'dialog','aria-label':'About'});
  const doc = {querySelector:()=>target,elementFromPoint:(x,y)=>{
    assert.equal(x,55);
    assert.equal(y,30);
    return control({}, {closest:()=>blocker});
  }};
  await assert.rejects(inspect('point',doc,{selector:'button'}), /covered by dialog "About"/);
  assert.equal(scrolls.length,1);
  assert.equal(scrolls[0].block,'center');
});

test('a wrapped inline link falls back to its client rects when bounding center misses', async () => {
  const link = control({localName:'a'}, {scrollIntoView:()=>{},
    getBoundingClientRect:()=>({left:0,top:10,right:100,bottom:50,width:100,height:40}),
    getClientRects:()=>[
      {left:70,top:10,right:100,bottom:30,width:30,height:20},
      {left:0,top:30,right:40,bottom:50,width:40,height:20},
    ]});
  link.contains = node => node === link;
  const main = control({localName:'main'}, {closest:()=>null});
  const doc = {querySelector:()=>link,elementFromPoint:(x,y)=>(x >= 70 && y <= 30) || (x <= 40 && y >= 30) ? link : main};
  const pt = await inspect('point',doc,{selector:'a'});
  assert.deepEqual(plain(pt), {x:85, y:20});
});

// Search fields at rows 10, 40 and 70 of a 100 pixel viewport. A dialog covers row 40.
function searchPage(hiddenTarget) {
  const doc = {activeElement:null};
  const field = (attrs, top, fields = {}) => {
    const el = control(attrs, {
      localName:'input',type:'text', id:'find', value:'private text', focus:()=>{},
      getBoundingClientRect:()=>({left:10,right:60,top,bottom:top+20,width:50,height:20}),
      getRootNode:()=>doc, ...fields});
    el.contains = node => node === el;
    return el;
  };
  const target = field({'aria-label':'Search playlists'}, 10, hiddenTarget ? {checkVisibility:()=>false} : {});
  const covered = field({'aria-label':'Search playlists'}, 40, {id:'other'});
  const old = field({'aria-label':'Old search'}, 70, {checkVisibility:()=>false});
  const shown = field({'aria-label':'Search playlists'}, 70, {readOnly:false});
  const dialog = control({role:'dialog','aria-label':'Cookie choices'}, {contains:()=>false});
  doc.querySelector = () => target;
  doc.querySelectorAll = css => css === '#find' ? [old, target, ...(hiddenTarget ? [shown] : [])] :
    [target, covered, old, ...(hiddenTarget ? [shown] : [])];
  doc.elementFromPoint = (x, y) => y === 50 ? dialog : y === 80 ? shown : target;
  return {doc, target, shown};
}

test('focus errors place fields with the same ID or label without echoing values', async () => {
  const {doc} = searchPage(false);
  await assert.rejects(inspect('fill',doc,{selector:'#find'}), error => {
    const report = JSON.parse(error.message.replace('Cannot focus element ', ''));
    assert.equal(report.target.state, 'visible');
    assert.equal(report.target.label, 'Search playlists');
    assert.deepEqual(report.matches.map(m => [m.state, m.same_id, m.same_label]),
      [['covered', false, true], ['hidden', true, false]]);
    assert.match(report.matches[0].covered_by, /dialog "Cookie choices"/);
    assert.equal(report.match_count, 2);
    return !error.message.includes('private text');
  });
});

test('a hidden fill target names its visible match once for an owned retry', async () => {
  const {doc, shown} = searchPage(true);
  const first = await inspect('fill',doc,{selector:'#find'});
  assert.equal(first.focused, false);
  assert.equal(first.target.state, 'hidden');
  assert.equal(first.retry, first.matches[0].element);
  assert.equal(first.matches[0].same_id, true);
  // The retry focuses that field only, and a second miss is reported instead.
  await assert.rejects(inspect('fill',doc,{selector:'#find',retry:false}), /Cannot focus element/);
  let selected = false;
  shown.focus = () => { doc.activeElement = shown; };
  shown.select = () => { selected = true; };
  doc.querySelector = () => shown;
  assert.equal(await inspect('fill',doc,{selector:'#find',retry:false}), true);
  assert.ok(selected);
});

test('hidden targets never use clipped labels, conflicting field types or the first of several matches', async()=>{
  const {doc,target,shown}=searchPage(true);
  const common='same '.repeat(60);
  const rename=(el,label)=>{el.getAttribute=key=>key==='aria-label'?label:null;};
  rename(target,common+'Book');
  rename(shown,common+'Author');
  const fill=()=>inspect('fill',doc,{selector:'#find'});
  await assert.rejects(fill(),/Cannot focus element/);
  shown.id='author';
  await assert.rejects(fill(),/Cannot focus element/);
  shown.id=target.id;
  rename(shown,common+'Book');
  shown.type='password';
  await assert.rejects(fill(),/Cannot focus element/);
  shown.type='text';
  shown.form={};
  await assert.rejects(fill(),/Cannot focus element/);
  shown.form=target.form;
  const win={};
  const first=await inspect('fill',doc,{selector:'#find'},win);
  assert.ok(first.retry);
  const clones=Array.from({length:51},()=>({...shown,checkVisibility:()=>false}));
  const duplicate={...shown,contains:()=>true};
  doc.querySelectorAll=()=>[target,shown,...clones,duplicate];
  await assert.rejects(fill(),e=>{
    const report=JSON.parse(e.message.replace('Cannot focus element ',''));
    return report.eligible===2 && report.omitted_matches===45 && !e.message.includes('private text');
  });
  let touched=false;
  shown.focus=()=>{touched=true;};
  await assert.rejects(inspect('fill',doc,{element:first.retry,retry:false,retry_from:first.target.element},win),/changed before focus/);
  assert.equal(touched,false);
});

test('fill verifies only its own live non-sensitive control without returning either value', async () => {
  const win={};
  const doc={};
  const field=control({}, {localName:'input',type:'text',value:'original draft',
    select(){},focus(){doc.activeElement=this;}});
  doc.querySelector=()=>field;
  const result=await inspect('fill',doc,{selector:'input',verify:true},win);
  assert.ok(result.field);
  assert.ok(!JSON.stringify(result).includes('original draft'));
  const check=expected=>inspect('verify_edit',doc,{element:result.field,expected},win);
  field.value='revised draft';
  assert.equal(await check('revised draft'),'matched');
  assert.equal(await check('different draft'),'changed');
  field.value='';
  assert.equal(await check(''),'matched');
  field.autocomplete='section-a one-time-code';
  assert.equal(await check(''),'unknown');
  field.autocomplete='';
  field.type='password';
  Object.defineProperty(field,'value',{get(){throw Error('sensitive value read');}});
  assert.equal(await check(''),'unknown');
  assert.equal((await inspect('fill',doc,{selector:'input',verify:true},win)).field,null);
  field.type='text';
  field.isConnected=false;
  doc.querySelector=()=>control({}, {localName:'input',type:'text',value:'other'});
  assert.equal(await check('other'),'unknown');
});

test('a host that delegates focus fills the field in its shadow root', async () => {
  let selected = false;
  const doc = {activeElement:null};
  const host = control({}, {focus:()=>{ doc.activeElement = host; }});
  const root = {delegatesFocus:true, host};
  const inner = {parentNode:root, select:()=>{ selected = true; }};
  root.activeElement = inner;
  host.shadowRoot = root;
  doc.querySelector = () => host;
  assert.equal(await inspect('fill',doc,{selector:'search-box'}), true);
  assert.ok(selected);
});

test('a panel and selection must be ready together even before load completes', () => {
  let scrolled = false;
  const panel = {
    checkVisibility:()=>true, getClientRects:()=>[{}], scrollIntoView:()=>{scrolled=true;},
    getAttribute:key=>key==='aria-label'?'Last 28 days':null,
    matches:()=>false, innerText:'Loading'
  };
  const document = {title:'Report', documentElement:{lang:'de'}, readyState:'interactive',
    querySelector:key=>key==='#missing'?null:panel};
  const check = runInNewContext('(' + ready + ')', {
    document, location:{href:'https://example.com/usage'}, performance:{timeOrigin:1}
  });
  const args = {selector:'main', selected:'#tab', url:'/usage', absent:'Loading',
    scroll:true, min_chars:3, stable_ms:100, label:'Last 28 days'};
  assert.equal(check(args).reason, 'control not selected');
  panel.matches = () => true;
  assert.equal(check(args).reason, 'old text still visible');
  assert.ok(scrolled);
  panel.innerText = '';
  assert.equal(check(args).reason, 'element empty');
  panel.innerText = '42 visits';
  const first = check(args);
  assert.equal(first.matched, true);
  assert.equal(first.language, 'de');
  assert.equal(first.rendered, '42 visits');
  assert.equal(first.label, 'Last 28 days');
  assert.equal(first.matched_on, 'label');
  const long = 'a'.repeat(239) + '\u{1f4d6} - final condition';
  panel.innerText = long;
  const evidence = check({...args,label:long});
  assert.equal(evidence.matched_on,'rendered');
  assert.equal(evidence.rendered_truncated,true);
  assert.equal(evidence.rendered_length,long.length);
  assert.equal(evidence.rendered,'a'.repeat(239));
  assert.equal(evidence.label_truncated,undefined);
  panel.innerText = '43 visits';
  assert.notDeepEqual(first.marker, check(args).marker);
  assert.equal(check({...args,selector:'#missing'}).reason, 'element missing');
  assert.equal(check({...args,url:'/other'}).matched, false);
});

async function read(text, args, section, root, window={}) {
  const document = {
    body: root ?? {innerText:text},
    createTreeWalker(main) {
      const nodes=main.querySelectorAll('*');
      let index=0;
      return {nextNode() {
        const node=nodes[index++];
        if (node) node.contains ??= other => node===other.parentElement;
        return node;
      }};
    },
    querySelector: name => name === 'main' && {innerText:section, isConnected:true},
  };
  const input = JSON.stringify({op:'read', args, session:'test'});
  const code = '(' + page + ')(' + input + ',' + (args.find == null ? 'null' : search) + ',' +
    (args.view ? view : 'null') + ',' + (args.report ? source('report.js') : 'null') + ')';
  return structuredClone(await runInNewContext(code, {window, document, crypto:webcrypto,location:{href:'https://example.com/doc'}}));
}

test('read continuations bind the document, scope, masked text and search query',async()=>{
  const win={}, body={innerText:'First month free. Then $49.'};
  const part=args=>read('',args,null,body,win);
  const first=await part({limit:8});
  const next={offset:first.next,revision:first.revision};
  assert.equal((await part(next)).text,body.innerText.slice(8));
  assert.equal((await part(next)).changed,false);
  body.innerText=body.innerText.replace('49','99');
  const stale=await part(next);
  assert.equal(stale.changed,true);
  assert.equal(stale.restart,0);
  assert.equal(stale.text,undefined);
  assert.equal((await part({offset:8})).continuity,'unchecked');
  assert.equal((await read('',next,null,body,{})).changed,true);
  body.innerText='a@example.com '+ 'price '.repeat(24);
  const masked=await part({find:'price',mask:true});
  const searchNext={mask:true,find:'price',offset:masked.next,revision:masked.revision};
  body.innerText=body.innerText.replace('a@example.com','longer@example.com');
  assert.equal((await part(searchNext)).changed,false);
  assert.equal((await part({...searchNext,mask:false})).changed,true);
  assert.equal((await part({...searchNext,find:'rice'})).changed,true);
  body.innerText=body.innerText.slice(10);
  assert.equal((await part(searchNext)).changed,true);
  body.innerText='abc\u{1f4d6}xyz';
  const boundary=await part({limit:4});
  assert.equal(boundary.text,'abc');
  assert.equal((await part({offset:3,limit:1,revision:boundary.revision})).text,'\u{1f4d6}');
});

test('links prefer descriptive labels and ignore hidden and non-web URLs', async () => {
  const href = 'https://example.com/plans?tracking=test';
  const root = {querySelectorAll:()=>[
    control({}, {href,innerText:'Here'}),control({}, {href,innerText:'Compare plans'}),
    control({}, {href:'data:text/plain,page',innerText:'Ignore'}),
    control({}, {href,innerText:'This one is hidden',checkVisibility:()=>false})
  ]};
  const result = await read('',{view:'links',mask:true},null,root);
  assert.equal(result.text,'Compare plans\thttps://example.com/plans?[masked]');
});

test('tables keep row labels, column gaps and empty cells and require explicit hidden access', async () => {
  const table = control({'aria-label':'Pricing'});
  const row = control({}, {id:'country', closest:()=>table,checkVisibility:()=>false});
  row.querySelectorAll = () => [
    control({}, {closest:()=>row,textContent:'DE'}),
    control({'aria-colindex':'3'}, {closest:()=>row,textContent:''})
  ];
  const root = {querySelectorAll:()=>[row]};
  assert.equal((await read('',{view:'tables'},null,root)).text,'');
  const result = await read('',{view:'tables',collapsed:true},null,root);
  assert.deepEqual(JSON.parse(result.text),{table:'Pricing',id:'country',hidden:true,cells:['DE',null,'']});
});

test('reports keep the visible heading in its own panel and read filters with the table', async () => {
  const panel = {}, other = {};
  const title = (text, section) => control({}, {matches:()=>true, closest:()=>section, innerText:text});
  const hidden = title('Old report', panel);
  hidden.checkVisibility = () => false;
  const row = control({}, {id:'row', matches:()=>false, closest:s=>s.startsWith('section') ? panel : null});
  row.querySelectorAll = () => [control({}, {closest:()=>row,innerText:'€29'})];
  const matches = {
    '.filter':[control({}, {innerText:'Shorts'}),control({}, {innerText:'user@example.com'}),
      control({}, {innerText:'hidden',checkVisibility:()=>false}),control({}, {innerText:'inactive',matches:()=>true})],
    '.dates':[control({}, {innerText:'Last 28 days'})],
    '.market':[control({}, {localName:'select',innerText:'France Germany',selectedOptions:[{label:'Germany'}]})],
    '.currency':[]
  };
  const root = control({}, {innerText:'€29 EUR $32 €30',querySelectorAll:s=>matches[s] ??
    [title('Obsolete', panel),title('Traffic',panel),hidden,title('Revenue',other),row]});
  const report = {filters:'.filter',date_range:'.dates',region:'.market',currency:'.currency'};
  const result = await read('',{view:'tables',mask:true,report},null,root);
  assert.equal(JSON.parse(result.text).heading,'Traffic');
  const longHeading='Traffic by channel '.repeat(11)+'final qualifier';
  root.querySelectorAll=s=>matches[s] ?? [title(longHeading,panel),row];
  assert.equal(JSON.parse((await read('',{view:'tables',report},null,root)).text).heading,longHeading);
  assert.deepEqual(result.report,{filters:['Shorts','[email]'],date_range:['Last 28 days'],
    region:['Germany'],currency:[],currency_markers:['€','EUR','$']});
});

test('sections retain headings and article reads can mask emails before filtering', async () => {
  const main = control({}, {matches:()=>true,innerText:'Owner user@example.com',querySelectorAll:s=>s.startsWith('nav,') ? [] : [
    control({}, {matches:()=>true,id:'billing',innerText:'Billing'}),
    control({}, {matches:s=>s.startsWith('p,'),innerText:'Next payment'})
  ]});
  assert.equal((await read('',{view:'article',mask:true},null,main)).text,'Owner [email]');
  const result = await read('',{view:'sections',find:'payment'},null,main);
  assert.equal(result.matches[0].text,'Billing\thttps://example.com/doc#billing\tNext payment');
});

test('sections include plain conditions beside paragraphs exactly once', async()=>{
  const heading=control({}, {matches:s=>s.startsWith('h1'),innerText:'Membership'});
  const paragraph=control({}, {matches:s=>s.startsWith('p,'),innerText:'First month free'});
  const terms=control({}, {localName:'span',matches:()=>false});
  const plain=(parentElement,nodeValue)=>({nodeType:3,parentElement,nodeValue});
  const nodes=[heading,plain(heading,heading.innerText),paragraph,plain(paragraph,paragraph.innerText),
    terms,plain(terms,'Then $49 per month'),plain(terms,'Annual commitment applies.'),
    plain(control({}, {checkVisibility:()=>false}),'Old price')];
  const main=control({}, {matches:()=>true,querySelectorAll:()=>nodes});
  const result=await read('',{view:'sections'},null,main);
  assert.equal(result.text,'Membership\tFirst month free\nMembership\tThen $49 per month\nMembership\tAnnual commitment applies.');
});

test('only the document MIME type marks a PDF, including extensionless URLs', async () => {
  const document = {contentType:'application/pdf'};
  const run = runInNewContext('(' + page + ')', {document});
  assert.equal((await run({op:'snapshot',args:{}})).format, 'PDF');
  assert.equal((await run({op:'read',args:{}})).pdf, true);
  document.contentType = 'text/html';
  document.URL = 'https://site/doc.pdf';
  assert.throws(() => run({op:'read',args:{page:1}}), /not a PDF/);
});

test('literal search in an element returns original reusable offsets', async () => {
  const text = 'İ\u{1f4d6} A.\u200bB+(x)\u00ad/1 and ACB';
  const args = {selector:'main', find:'a.b+(X)/1', context:0};
  const result = await read('unrelated a.b+(x)/1', args, text);
  assert.equal(result.total, text.length);
  assert.equal(result.next, null);
  assert.equal(result.matches.length, 1);
  const [hit] = result.matches;
  assert.equal(hit.offset, text.indexOf('A.'));
  assert.equal(hit.text, 'A.\u200bB+(x)\u00ad/1');
  const original = await read(text, {offset:hit.offset, limit:hit.length});
  assert.equal(original.text, hit.text);
  assert.equal(original.start, hit.offset);
  assert.equal(original.end, original.next);
});

test('search can reach beyond the read cap and resume at the next match', async () => {
  const text = 'x'.repeat(51000) + ' ab '.repeat(21);
  const page = await read(text, {limit:65000});
  assert.equal(page.text.length, 50000);
  assert.equal(page.next, 50000);
  const args = {find:'ab', context:1};
  const first = await read(text, args);
  assert.equal(first.matches.length, 20);
  assert.equal(first.matches[0].text, ' ab ');
  assert.equal(first.next, text.lastIndexOf('ab'));
  const second = await read(text, {...args, offset:first.next});
  assert.equal(second.matches.length, 1);
  assert.equal(second.next, null);
  const tiny = await read(text, {...args, limit:4});
  assert.equal(tiny.next, first.matches[1].offset);
  assert.equal(tiny.matches.length, 1);
  await assert.rejects(read(text, {...args, limit:1}), /budget/);
});

test('context respects surrogate pairs and missing matches terminate', async () => {
  const text = '\u{1f4d6}abc\u{1f4d6}';
  const result = await read(text, {find:'abc', context:1});
  assert.equal(result.matches[0].text, 'abc');
  assert.deepEqual(await read(text, {find:'.*'}), {
    matches:[],total:text.length,next:null,scope:'document',nested:'separate'
  });
  await assert.rejects(read(text, {find:'\u200b'}), /Empty search/);
});

function checkPage(elements, status = 200) {
  const check = runInNewContext('(' + source('check.js') + ')', {
    performance: {getEntriesByType: kind => kind === 'navigation' ? [{responseStatus: status}] : []},
    location: {href: 'https://shop.test/item#saved', hash: '#saved'},
    document: {title: 'Item', querySelectorAll(css) {
      if (css === '[') throw Error('SyntaxError');
      return elements[css] ?? [];
    }},
  });
  return selector => check({selector});
}

function fakeElement({tag = 'div', type, text = '', value, checked, aria = {}, shown = true, disabled = false}) {
  const is = {
    'input[type=password]': tag === 'input' && type === 'password',
    'input,textarea,select': ['input', 'textarea', 'select'].includes(tag),
    'input[type=checkbox],input[type=radio]': tag === 'input' && ['checkbox', 'radio'].includes(type),
    ':disabled': disabled,
  };
  return {innerText: text, value, checked, indeterminate: false, matches: css => !!is[css],
    getAttribute: name => aria[name] ?? null, closest: () => null,
    checkVisibility: () => shown, getClientRects: () => shown ? [{}] : []};
}

test('check reports the final document and only the requested element', () => {
  const check = checkPage({
    '#price': [fakeElement({text: ' 12 EUR '}), fakeElement({text: 'other'})],
    '#pass': [fakeElement({tag: 'input', type: 'password', value: 'secret'})],
    '#agree': [fakeElement({tag: 'input', type: 'checkbox', value: 'on', checked: true, disabled: true})],
    '#toggle': [fakeElement({tag: 'button', text: 'Dark', aria: {'aria-pressed': 'false'}, shown: false})],
    '#long': [fakeElement({text: 'x'.repeat(2500)})],
    '#value': [fakeElement({tag:'input',value:'x'.repeat(1999)+'\u{1f4d6}end'})],
  });
  assert.deepEqual({...check(null)}, {url: 'https://shop.test/item#saved', hash: '#saved', title: 'Item', status: 200});
  assert.deepEqual({...check('#price').element},
    {count: 2, exists: true, visible: true, text: '12 EUR', disabled: false});
  const pass = check('#pass').element;
  assert.equal(pass.value_hidden, true);
  assert.equal(pass.value_length, undefined);
  const value = check('#value').element;
  assert.equal(value.value_truncated,true);
  assert.equal(value.value_length,2004);
  assert.equal(value.value.length,1999);
  assert.ok(!JSON.stringify(pass).includes('secret'));
  assert.deepEqual({...check('#agree').element},
    {count: 1, exists: true, visible: true, text: '', value: 'on', checked: true, disabled: true});
  assert.deepEqual({...check('#toggle').element},
    {count: 1, exists: true, visible: false, text: 'Dark', checked: false, disabled: false});
  const long = check('#long').element;
  assert.equal(long.text.length, 2000);
  assert.equal(long.text_truncated, true);
  assert.deepEqual({...check('#missing').element}, {count: 0, exists: false});
  assert.throws(() => check('['), /Invalid check selector/);
  assert.equal(checkPage({}, 0)(null).status, null);
});

const layers = source('layers.js');
const imagePass = source('images.js');

// Like Chromium, style changes reach the attribute only when it is read, and removing
// an attribute that was never written clears the properties but leaves style="".
class Style {
  constructor(owner) { this.owner = owner; this.props = new Map(); }
  getPropertyValue(name) { return this.props.get(name)?.[0] ?? ''; }
  getPropertyPriority(name) { return this.props.get(name)?.[1] ?? ''; }
  setProperty(name, value, priority = '') { this.props.set(name, [String(value), priority]); this.owner.dirty = true; }
  removeProperty(name) { this.props.delete(name); this.owner.dirty = true; }
  get length() { return this.props.size; }
  text() { return [...this.props].map(([n, [v, p]]) => `${n}: ${v}${p ? ' !important' : ''};`).join(' '); }
}

function matchOne(node, selector) {
  if (selector === ':popover-open') return !!node.popoverOpen;
  const m = selector.match(/^(\w+)?(?:\[([\w-]+)(?:=(\w+))?\])?$/);
  if (!m || !(m[1] || m[2])) return false;
  const [, tag, attr, value] = m;
  if (tag && node.localName !== tag) return false;
  return !attr || (value === undefined ? attr in node.attrs : node.attrs[attr] === value);
}

function box(attrs = {}, fields = {}) {
  const node = {
    localName: 'div', attrs: {...attrs}, parentElement: null, parentNode: null, position: 'static',
    rect: {left: 0, top: 0, right: 100, bottom: 100, width: 100, height: 100}, isConnected: true,
    getAttribute(key) {
      if (key === 'style' && this.dirty) [this.attrs.style, this.dirty] = [this.style.text(), false];
      return this.attrs[key] ?? null;
    },
    removeAttribute(key) {
      if (key === 'style') {
        this.style.props.clear();
        if (!('style' in this.attrs)) return;
        this.dirty = false;
      }
      delete this.attrs[key];
    },
    getBoundingClientRect() { return this.rect; },
    checkVisibility: () => true, getClientRects: () => [{}],
    querySelector: () => null, querySelectorAll: () => [],
    matches(selector) { return selector.split(',').some(s => matchOne(this, s.trim())); },
    append(...kids) { for (const kid of kids) kid.parentElement = kid.parentNode = this; return this; },
    ...fields,
  };
  node.style = new Style(node);
  return node;
}

function capturePage(document, {status = 200, protocol = 'https:'} = {}) {
  const context = {document, window: {}, crypto: webcrypto, innerWidth: 100, innerHeight: 100, scrollX: 0,
    scrollY: 0, CSS: {escape: s => s}, location: {protocol},
    performance: {getEntriesByType: () => [{responseStatus: status}]},
    getComputedStyle: el => ({position: el.position, opacity: el.style.getPropertyValue('opacity') || '1'}),
    setTimeout: () => 0, clearTimeout: () => {}};
  return async (op, args) => runInNewContext('(' + page + ')(' + JSON.stringify({op, args, session: 'test'}) +
    ',null,null,null,' + layers + ')', context);
}

function shopFixture() {
  const html = box({}, {localName: 'html'});
  const body = box({}, {localName: 'body'});
  const main = box();
  const photo = box({}, {localName: 'img', rect: {left: 10, top: 10, right: 60, bottom: 60, width: 50, height: 50}});
  const consent = box({'aria-label': 'Cookie choices'}, {id: 'consent', position: 'fixed'});
  const words = box({}, {localName: 'p', innerText: 'We use cookies'});
  html.append(body);
  body.append(main, consent);
  main.append(photo);
  consent.append(words);
  const document = {body, documentElement: html, activeElement: body, title: 'Ryzen 7 5800X',
    querySelector: () => photo, querySelectorAll: s => s === '#consent' ? [consent] : [],
    elementsFromPoint: () => [words, consent, photo, main, body, html]};
  return {document, photo, main, body, html, words, consent};
}

test('element captures name the covering layer and the failed page instead of guessing', async () => {
  const {document, photo, main, body, html, words, consent} = shopFixture();
  const covered = await capturePage(document)('capture_prepare', {selector: 'img', token: 't'});
  assert.equal(covered.covered.label, 'Cookie choices');
  assert.equal(covered.covered.share, 1);
  assert.equal(covered.covered.selector, '#consent');
  assert.equal(covered.covered.position, 'fixed');
  assert.equal(covered.page, undefined);
  // Only the top row is under the banner: a third of the samples still counts as covered.
  document.elementsFromPoint = (x, y) => y <= 20 ? [words, consent, photo] : [photo, main, body, html];
  assert.equal((await capturePage(document)('capture_prepare', {selector: 'img'})).covered.share, 0.33);
  document.elementsFromPoint = (x, y) => x <= 20 && y <= 20 ? [words, consent, photo] : [photo, main, body, html];
  const corner = await capturePage(document)('capture_prepare', {selector: 'img'});
  assert.equal(corner.covered, undefined);
  assert.equal(corner.partly_covered.share, 0.11);
  const failed = await capturePage(document, {status: 404})('capture_prepare', {selector: 'img'});
  assert.deepEqual({...failed.page}, {failed: 'http_status', http_status: 404, title: 'Ryzen 7 5800X'});
  for (const [title, expected] of [['Error Page', 'error_title'], ['503 Service Unavailable', 'error_title'],
    ['Error handling in Rust', undefined], ['500 Days of Summer', undefined]]) {
    document.title = title;
    assert.equal((await capturePage(document)('capture_prepare', {}))?.page?.failed, expected, title);
  }
  document.title = 'example.test';
  const offline = await capturePage(document, {status: 0, protocol: 'chrome-error:'})('capture_prepare', {});
  assert.equal(offline.page.failed, 'network');
  document.querySelector = () => null;
  const missing = await capturePage(document, {status: 404})('capture_prepare', {selector: '.gallery img'});
  assert.equal(missing.missing, true);
  assert.equal(missing.page.http_status, 404);
});

test('popups turn transparent for one capture and come back without touching focus or values', async () => {
  const {document, body, html} = shopFixture();
  const form = box({}, {id: 'form'});
  const field = box({}, {localName: 'textarea', value: 'Guide copy #ta'});
  const list = box({role: 'listbox'}, {position: 'absolute', rect: {left: 0, top: 50, right: 50, bottom: 90, width: 50, height: 40}});
  const tip = box({}, {position: 'fixed', rect: {left: 0, top: 0, right: 20, bottom: 10, width: 20, height: 10}});
  const palette = box({role: 'menu'}, {position: 'absolute'});
  const hint = box({role: 'tooltip'}, {position: 'fixed', rect: {left: 0, top: 0, right: 30, bottom: 10, width: 30, height: 10}});
  const search = box({}, {localName: 'input', value: 'typed'});
  const combo = box({'aria-expanded': 'true', 'aria-controls': 'tip'}, {getRootNode: () => ({getElementById: id => id === 'tip' ? tip : null})});
  form.append(field, list, combo);
  palette.append(search);
  body.append(form, palette, tip, hint);
  list.style.setProperty('color', 'red');
  document.activeElement = search;
  document.querySelector = () => form;
  document.querySelectorAll = s => s.startsWith(':popover-open') ? [list, palette, hint] : s === '[aria-expanded=true]' ? [combo] : [];
  document.elementsFromPoint = () => [list, form, body, html];
  const run = capturePage(document);
  const ready = await run('capture_prepare', {selector: '#form', hide_popups: true, token: 'one'});
  assert.deepEqual([...ready.hidden].map(h => h.role), ['listbox', 'tooltip', 'div']);
  assert.equal(ready.covered, undefined);
  assert.equal(list.style.getPropertyValue('opacity'), '0');
  assert.equal(list.style.getPropertyPriority('transition-property'), 'important');
  assert.equal(palette.getAttribute('style'), null, 'the popup holding the focused field stays visible');
  assert.equal(document.activeElement, search);
  assert.deepEqual([field.value, search.value], ['Guide copy #ta', 'typed']);
  assert.deepEqual({...await run('capture_restore', {token: 'other'})}, {restored: 0});
  tip.style.setProperty('opacity', '0.5');
  assert.deepEqual({...await run('capture_restore', {token: 'one'})}, {restored: 3});
  assert.equal(list.getAttribute('style'), 'color: red;');
  assert.equal(hint.getAttribute('style'), null, 'no empty style attribute is left behind');
  assert.equal(tip.getAttribute('style'), 'opacity: 0.5;', 'a value the site set meanwhile is kept');
  await run('capture_prepare', {hide: '#tip-missing', token: 'two'});
  assert.equal(list.getAttribute('style'), 'color: red;');
  document.querySelectorAll = () => { throw Error('not a selector'); };
  await assert.rejects(run('capture_prepare', {hide: '[[', token: 'three'}), /Invalid hide selector/);
});

function picture(fields) {
  return box({}, {localName: 'img', loading: 'auto', complete: true, naturalWidth: 0, naturalHeight: 0,
    currentSrc: '', alt: '', listeners: {},
    addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); },
    arrive(width) {
      setTimeout(() => {
        Object.assign(this, {complete: true, naturalWidth: width, naturalHeight: width / 2});
        for (const fn of this.listeners.load ?? []) fn();
      }, 10);
    },
    ...fields});
}

function imageFixture() {
  const shown = picture({currentSrc: 'https://x.test/a.jpg', naturalWidth: 320, naturalHeight: 180});
  const lazy = picture({currentSrc: 'https://x.test/b.jpg', complete: false});
  let mode = 'lazy';
  Object.defineProperty(lazy, 'loading', {get: () => mode, set(value) { mode = value; if (value === 'eager') lazy.arrive(100); }});
  const scripted = picture({alt: 'Short 3', scrollIntoView() {
    Object.assign(scripted, {currentSrc: 'https://x.test/c.jpg', complete: false});
    scripted.arrive(200);
  }});
  const broken = picture({currentSrc: 'https://x.test/missing.jpg'});
  const empty = box();
  return [shown, lazy, scripted, broken, empty];
}

async function runPass(list, scroll, {restore = true, input = () => {}, stepScroll = scroll} = {}) {
  const moves = [];
  const listeners = new Map();
  const context = {document: {querySelector: () => null, querySelectorAll: () => list, documentElement: box(), body: box()},
    window: {scrollTo: to => moves.push(to)}, crypto: webcrypto, scrollX: 0, scrollY: 40, performance,
    setTimeout, clearTimeout, requestAnimationFrame: fn => setTimeout(fn, 0),
    addEventListener: (type, fn) => listeners.set(type, fn), removeEventListener: type => listeners.delete(type)};
  const run = (op, args) => runInNewContext('(' + page + ')(' + JSON.stringify({op, args, session: 'test'}) +
    ',null,null,null,' + imagePass + ')', context);
  assert.equal((await run('images_start', {selector: '.card', token: 'p', scroll})).images, list.length);
  assert.equal(listeners.size, scroll ? 4 : 0, 'input is watched only while the pass may scroll');
  input(type => listeners.get(type)?.({isTrusted: true}));
  let step;
  do step = await run('images_step', {token: 'p', budget: 2000, scroll: stepScroll}); while (!step.done);
  const report = await run('images_finish', {token: 'p', restore});
  assert.equal(listeners.size, 0);
  return {report, moves};
}

test('an image pass loads lazy images in place and scrolls only when allowed, then restores the view', async () => {
  const allowed = await runPass(imageFixture(), true);
  assert.deepEqual([...allowed.report.loaded].map(r => [r.i, r.width]), [[0, 320], [1, 100], [2, 200]]);
  assert.deepEqual([...allowed.report.missing].map(r => [r.i, r.reason]), [[3, 'failed'], [4, 'no image']]);
  assert.equal(allowed.report.started_lazy, 1);
  assert.equal(allowed.report.scrolled_and_restored, true);
  assert.deepEqual(allowed.moves.map(m => [m.left, m.top, m.behavior]), [[0, 40, 'instant']]);
  const held = await runPass(imageFixture(), false);
  assert.deepEqual([...held.report.loaded].map(r => r.i), [0, 1]);
  assert.deepEqual([...held.report.missing].map(r => [r.i, r.reason, r.alt]),
    [[2, 'no source', 'Short 3'], [3, 'failed', undefined], [4, 'no image', undefined]]);
  assert.equal(held.report.scroll_status, 'unavailable');
  assert.deepEqual(held.moves, []);
  const withdrawn = await runPass(imageFixture(), true, {restore: false});
  assert.equal(withdrawn.report.scrolled_and_restored, undefined);
  assert.equal(withdrawn.report.scroll_status, 'left_in_place');
  assert.equal(withdrawn.report.interrupted_by, 'tab_changed');
  assert.doesNotMatch(withdrawn.report.left_scrolled, /input/i);
  // Scrolling can also be withdrawn between steps, again without any input.
  const stopped = await runPass(imageFixture(), true, {restore: false, stepScroll: false});
  assert.doesNotMatch(stopped.report.not_scrolled, /input/i);
  assert.deepEqual(withdrawn.moves, []);
});

test('image, player and capture details say when something was cut', async () => {
  const {report} = await runPass([
    picture({currentSrc: 'https://x.test/' + 'a'.repeat(3000), naturalWidth: 9, naturalHeight: 9}),
    picture({currentSrc: 'data:image/png;base64,' + 'A'.repeat(5000), naturalWidth: 9, naturalHeight: 9}),
    picture({currentSrc: 'https://x.test/b.jpg', alt: 'w'.repeat(130)}),
    picture({currentSrc: 'https://x.test/c.jpg', naturalWidth: 9, naturalHeight: 9}),
    picture({currentSrc: 'https://x.test/d.jpg', alt: 'w'.repeat(119) + '\u{1F600}'})], false);
  assert.deepEqual([...report.loaded].map(r => [r.src.length, r.src_truncated, r.src_length]),
    [[2048, true, 3015], [2048, true, 5022], [20, undefined, undefined]]);
  assert.equal(report.missing[0].alt.length, 120);
  assert.equal(report.missing[0].alt_truncated, true);
  assert.equal(report.missing[1].alt, 'w'.repeat(119));

  const {el, read} = playerFixture();
  el.error = {code:3, message:'decoder failed '.repeat(30)};
  const player = await read({});
  assert.equal(player.error_message.length, 300);
  assert.equal(player.error_message_truncated, true);

  const {document, body} = shopFixture();
  const layers = Array.from({length:53}, (_, i) => box({role:'tooltip','aria-label':i ? 'Tip' : 't'.repeat(90)}));
  body.append(...layers);
  document.querySelectorAll = s => s === '.tip' ? layers : [];
  document.elementsFromPoint = () => [];
  const shot = await capturePage(document)('capture_prepare', {hide:'.tip', token:'t'});
  assert.equal(shot.hidden.length, 50);
  assert.equal(shot.hidden_omitted, 3);
  assert.deepEqual([shot.hidden[0].label.length, shot.hidden[0].label_truncated], [80, true]);
  assert.equal(shot.hidden[1].label_truncated, undefined);
});

test('input from the user stops an image pass at once and keeps their view', async () => {
  const list = imageFixture();
  let wheel;
  const later = picture({alt: 'Short 4', scrollIntoView() { throw Error('scrolled after the user interacted with the tab'); }});
  const first = list[2];
  const scrolled = first.scrollIntoView;
  first.scrollIntoView = () => { scrolled(); wheel('wheel'); };
  const pass = await runPass([...list, later], true, {input: fire => { wheel = fire; }});
  assert.deepEqual([...pass.report.loaded].map(r => r.i), [0, 1, 2]);
  assert.deepEqual([...pass.report.missing].map(r => [r.i, r.reason]), [[3, 'failed'], [4, 'no image'], [5, 'no source']]);
  assert.equal(pass.report.scroll_status,'left_in_place');
  assert.equal(pass.report.interrupted_by,'user');
  assert.deepEqual(pass.moves, [], 'the view the user scrolled stays where they left it');
});

test('direct image inspection reports the original size and fits the capture within the cap', async () => {
  class SVGSVGElement {}
  let frames = 0;
  const img = {naturalWidth: 3200, naturalHeight: 1600, decode: async () => {}, style: {}};
  const inspect = document => runInNewContext('(' + source('image.js') + ')', {document, SVGSVGElement, location: {href: 'https://x.test/a.jpg'},
    scrollX: 0, scrollY: 0, requestAnimationFrame: fn => { frames++; queueMicrotask(fn); },
    performance: {getEntriesByType: () => [{responseStatus: 200, encodedBodySize: 5000}]}})(1600);
  const photo = await inspect({contentType: 'image/jpeg', images: [img], body: {childElementCount: 1, style: {}}, documentElement: {}});
  assert.equal(frames, 2);
  assert.deepEqual([photo.width, photo.height, photo.bytes], [3200, 1600, 5000]);
  assert.deepEqual({...photo.capture}, {width: 1600, height: 800, scale: 0.5});
  assert.deepEqual({...photo.clip}, {x: 0, y: 0, width: 1600, height: 800, scale: 1});
  assert.match(img.style.cssText, /width:1600px;height:800px/);
  const listing = await inspect({contentType: 'text/html', title: ' Item  page ', images: [], body: {childElementCount: 4}, documentElement: {}});
  assert.equal(frames, 2);
  assert.equal(listing.title, 'Item page');
  assert.equal(listing.clip, undefined);
});

function pdfFixture({silent=false, stall=false, stallDestroy=false, sizeOnly=false, nullImage=false,
                     content='a'.repeat(80000)}={}) {
  const timers = new Map(), listeners = new Set(), window = {};
  const stats = {pages:[],blocks:[],reads:0,cancels:0,workers:0,fontCleanups:0,filterCleanups:0,images:[]};
  let evaluator;
  const plugin = {
    addEventListener(type, fn) { listeners.add(fn); },
    removeEventListener(type, fn) { listeners.delete(fn); },
    postMessage({token,offset,blockSize}) {
      if (silent) return;
      stats.blocks.push([offset,blockSize]);
      const dataToSave = new ArrayBuffer(sizeOnly && !blockSize ? 0 : 1);
      for (const fn of listeners) fn({stopImmediatePropagation(){},
        data:{type:'saveDataBlock',token,totalFileSize:1,dataToSave}});
    }
  };
  class PDFWorker {
    constructor({port}) { assert.ok(port); stats.workers++; }
    destroy() { stats.workers--; }
  }
  const pdf = {numPages:100, getPage(n) {
    stats.pages.push(n);
    return {cleanup(){},streamTextContent:()=>({getReader:()=>({
      read() {
        stats.reads++;
        if (stall) return new Promise(()=>{});
        assert.equal(stats.reads,1);
        // PDF.js catches a decoder exception and sends a null image, then keeps going.
        if (nullImage) evaluator._sendImgData('img_p0_1', null);
        return {value:{items:[{str:content}]}};
      },
      async cancel() { stats.cancels++; }
    })})};
  }};
  function load(scope) {
    if (nullImage) {
      // Install the request's real guard on stand-ins for the PDF.js classes it wraps.
      const classes = Object.fromEntries(['DecodeStream','Lexer','TimeSlotManager','PartialEvaluator',
        'Font','PDFImage','JpegStream','JpxImage','JpxStream','Jbig2Stream','CCITTFaxStream',
        'BrotliStream','PredictorStream','PDFFunction','Pattern'].map(name => [name, class {}]));
      classes.PartialEvaluator.prototype._sendImgData = (id, image) => { stats.images.push(image); };
      scope.guard({...classes, prepareComponents(){}, getBlockBufferOffset(){}});
      evaluator = new classes.PartialEvaluator();
    }
    scope.pdfjsWorker = {WorkerMessageHandler:{initializeFromPort(port) { assert.ok(port); }}};
    scope.pdfjsLib = {PDFWorker, getDocument(options) {
      assert.ok(options.worker instanceof PDFWorker);
      assert.ok(options.maxImageSize > 0 && options.maxImageSize <= 8*1024*1024);
      assert.ok(options.canvasMaxAreaInBytes > 0 && options.canvasMaxAreaInBytes <= 32*1024*1024);
      return {
        promise:Promise.resolve(pdf),
        _transport:{fontLoader:{clear(){ stats.fontCleanups++; }},
          filterFactory:{destroy(){ stats.filterCleanups++; }}},
        async destroy() {
          if (stallDestroy) return new Promise(()=>{});
          await new Promise(resolve=>setImmediate(resolve));
          assert.equal(stats.workers,1);
          this._transport.fontLoader.clear();
          this._transport.filterFactory.destroy();
          this._transport = null;
        }
      };
    }};
  }
  const context = {
    document:{querySelector:()=>plugin},window,crypto:webcrypto,AbortController,performance,
    Uint8Array:class extends Uint8Array { toBase64() { return Buffer.from(this).toString('base64'); } },
    navigator:{},TextDecoder,CSSStyleSheet:null,ImageBitmap:null,devicePixelRatio:1,MessageChannel,
    setTimeout(fn,ms){timers.set(ms,fn);return ms;},clearTimeout(ms){timers.delete(ms);}
  };
  const block = runInNewContext('('+source('pdf-block.js')+')',context);
  const run = runInNewContext('('+reader('pdf.js')+')',context);
  return {stats,window,timers,read:async args=>{
      const {bytes} = await block(0,0);
      return run(args,false,null,load,Buffer.from(bytes,'base64'));
    },
    clean() {
      assert.equal(listeners.size,0);
      assert.equal(timers.size,0);
      assert.equal(stats.workers,0);
      assert.equal(stats.fontCleanups, silent ? 0 : 1);
      assert.equal(stats.filterCleanups, silent ? 0 : 1);
      assert.equal(Reflect.ownKeys(window).length,0);
    }};
}

test('PDF reads mask URLs and email and hide an incomplete final token', async () => {
  const content = 'https://example.org/a?secret=1 user@example.org partial@example.org';
  const f = pdfFixture({content});
  const scan_limit = 'Page 1\n'.length + content.indexOf('partial') + 4;
  const result = await f.read({mask:true,scan_limit});
  assert.equal(result.text, 'Page 1\nhttps://example.org/a?[masked] [email] [masked]');
  f.clean();
});

test('PDF size-only probes request the first range explicitly', async () => {
  const f = pdfFixture({sizeOnly:true});
  assert.equal((await f.read({limit:9})).text, 'Page 1\naa');
  assert.deepEqual(f.stats.blocks,[[0,0],[0,1]]);
  f.clean();
});

test('a PDF image the decoder dropped fails the request instead of a blank result', async () => {
  const f = pdfFixture({nullImage:true});
  await assert.rejects(f.read({limit:9}), /PDF image decoding failed/);
  // PDF.js still received the null image, so nothing else waits on it.
  assert.deepEqual(f.stats.images, [null]);
  f.clean();
});

test('a PDF scan can resume beyond its first scan budget', async () => {
  const f=pdfFixture();
  const part=await f.read({page:3,limit:40,scan_limit:30});
  assert.equal(part.continue_with.offset,30);
  f.clean();
  const g=pdfFixture();
  const next=await g.read({...part.continue_with,limit:40});
  assert.equal(next.start,30);
  assert.equal(next.text.length,40);
  g.clean();
});

test('PDF text stops inside a chunk without reading later pages', async () => {
  for (const limit of [9,50000]) {
    const f = pdfFixture();
    const doc = await f.read({page:3,end_page:22,limit});
    assert.equal(doc.text.length,limit);
    assert.equal(doc.next,limit===9 ? 9 : null);
    assert.equal(doc.total,null);
    if (limit===50000) assert.equal(doc.truncated_page,3);
    assert.deepEqual(f.stats.pages,[3]);
    assert.equal(f.stats.cancels,1);
    f.clean();
  }
});

test('missing PDF data, page and total deadlines and Stop all release the request', async () => {
  for (const ms of [2000,3000,8000,0]) {
    const f = pdfFixture({silent:ms===2000,stall:true});
    const result = f.read({});
    await new Promise(resolve=>setImmediate(resolve));
    if (ms) f.timers.get(ms)();
    else f.window[Symbol.for('tachyon.pdf.v1')]();
    await assert.rejects(result,ms===2000 ? /plugin timed out/ : ms ? /timed out/ : /cancelled/);
    assert.equal(f.stats.cancels,ms===2000 ? 0 : 1);
    f.clean();
  }
});

test('Stop clears request fonts, styles and SVG filters even when PDF termination stalls', async () => {
  const f = pdfFixture({stall:true,stallDestroy:true});
  const result = f.read({});
  await new Promise(resolve=>setImmediate(resolve));
  f.window[Symbol.for('tachyon.pdf.v1')]();
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(f.stats.workers,1);
  assert.equal(f.stats.fontCleanups,0);
  f.timers.get(250)();
  await assert.rejects(result,/cancelled/);
  f.clean();
});

test('page.js and chart.js return plain values synchronously for non-async operations', () => {
  const box = {
    localName:'button', nodeType:1, isConnected:true, innerText:'Approve',
    checkVisibility:()=>true, getClientRects:()=>[{}],
    getBoundingClientRect:()=>({x:10,y:10,left:10,top:10,right:90,bottom:40,width:80,height:30}),
    scrollIntoView(){}, getAttribute:()=>null, matches:s=>s.includes('button'),
    closest:()=>null, contains(n){ return n === this; }, querySelector:()=>null, querySelectorAll:()=>[],
  };
  const body = {
    localName:'body', nodeType:1, isConnected:true, innerText:'Approve',
    checkVisibility:()=>true, getClientRects:()=>[{}],
    getAttribute:()=>null, matches:()=>false, closest:()=>null,
    querySelector:s=>s==='button' ? box : null, querySelectorAll:()=>[],
  };
  const doc = {
    contentType:'text/html', readyState:'complete', body, documentElement:body,
    querySelector:s=>s==='button' ? box : null, querySelectorAll:()=>[],
    elementFromPoint:()=>box,
    createTreeWalker:()=>({nextNode:()=>null}),
  };
  const ctx = {
    window:{}, document:doc, location:{href:'https://example.test/'},
    crypto:webcrypto, innerWidth:800, innerHeight:600, scrollX:0, scrollY:0,
    scrollBy(){},
  };
  ctx.window = ctx;
  const runPage = runInNewContext('(' + page + ')', ctx);
  for (const [op, args] of [
    ['read', {}],
    ['snapshot', {}],
    ['wait', {text:'Approve'}],
    ['point', {selector:'button'}],
    ['scroll', {y:100}],
  ]) {
    const out = runPage({op, args, cacheKey:'k'}, null, null, null, null, runInNewContext('(' + address + ')'));
    assert.equal(typeof out?.then, 'undefined', `${op} must not return a Promise`);
  }
  const svg = {...box, localName:'svg', matches:s=>s.includes('svg'), closest:s=>s==='svg' ? svg : null};
  const runChart = runInNewContext('(' + source('chart.js') + ')', {
    window:{}, document:{querySelectorAll:()=>[svg]}, Node:{DOCUMENT_POSITION_FOLLOWING:4},
  });
  const syncChart = runChart({selector:'svg'}, () => ({status:'ok'}));
  assert.equal(typeof syncChart?.then, 'undefined', 'synchronous chart projection must not return a Promise');
  assert.equal(syncChart.status, 'ok');
  const asyncChart = runChart({selector:'svg'}, async () => ({status:'ok'}));
  assert.equal(typeof asyncChart?.then, 'function', 'async chart projection must preserve its Promise');
});

test('an address keeps its fragment and says when a query was left out', () => {
  const read = runInNewContext('(' + address + ')');
  const of = href => plain(read(href));
  assert.deepEqual(of('https://a.test/doc#error-handling'), {url:'https://a.test/doc#error-handling'});
  assert.deepEqual(of('https://a.test/s?token=secret#top'), {url:'https://a.test/s#top', query_removed:true});
  assert.deepEqual(of('https://a.test/#/route?token=secret'), {url:'https://a.test/#/route', query_removed:true});
  const search = 'https://a.test/s?q=red%20shoes&page=2&sort=asc&sort=new#/items?view=grid';
  assert.deepEqual(of(search), {url:search});
  assert.deepEqual(of('https://a.test/?page=2&access%5Ftoken=s&Code=secret&next=private#top'),
    {url:'https://a.test/?page=2#top',query_removed:true});
  assert.deepEqual(of('https://a.test/?sort=date#access_token%3Dsecret'),
    {url:'https://a.test/?sort=date',fragment_removed:true});
  assert.deepEqual(of('https://a.test/#/items?view=grid&api-key=s&x=%zz'),
    {url:'https://a.test/#/items?view=grid',query_removed:true});
  assert.deepEqual(of('https://a.test/#'), {url:'https://a.test/'});
  assert.deepEqual(of('https://a.test/#access_token=secret&state=x'), {url:'https://a.test/', fragment_removed:true});
});

test('an unmet wait names its open conditions and the page outline stays short', () => {
  const heading = innerText => ({innerText, checkVisibility:() => true, getClientRects:() => [{}]});
  const document = {title:'Sign in', readyState:'complete', body:{innerText:'Sign in'}, querySelector:() => null,
    querySelectorAll:() => [heading('Welcome  back'), {...heading('Hidden'), checkVisibility:() => false},
      heading('x'.repeat(150)), ...Array.from({length:9}, (_, i) => heading('H' + i))]};
  const context = {document, window:{}, crypto:webcrypto, location:{href:'https://a.test/login?next=secret'}};
  const wait = args => plain(runInNewContext(`(${page})(${JSON.stringify({op:'wait',args})},null,null,null,null,${address})`, context));
  assert.deepEqual(wait({text:'Dashboard',url:'/home',selector:'#done'}).missing, ['text','url','selector']);
  assert.deepEqual(wait({text:'Sign in',url:'/login'}), {matched:true,url:'https://a.test/login',query_removed:true});
  const outline = plain(runInNewContext(source('outline.js'), context));
  assert.equal(outline.document, 'complete');
  assert.equal(outline.headings[0], 'Welcome back');
  assert.equal(outline.headings[1].length, 100);
  assert.equal(outline.headings.length, 8);
  assert.equal(outline.more_headings, 3);
});

test('snapshot changes=true explains when falling back to a full view', async () => {
  const win = {};
  const main = control({}, { localName: 'main', matches: () => false, innerText: 'Main body', querySelectorAll: () => [] });
  const body = control({}, { localName: 'body', matches: () => false, innerText: 'Full body', querySelectorAll: () => [] });
  const doc = { body, querySelector: sel => (sel === 'main' ? main : null) };
  const first = await inspect('snapshot', doc, { changes: true, selector: 'main' }, win);
  assert.equal(first.full_view_reason, 'no_previous_snapshot');
  const diff = await inspect('snapshot', doc, { changes: true, selector: 'main' }, win);
  assert.equal(diff.full_view_reason, undefined);
  assert.equal(diff.base, first.revision);
  const changedScope = await inspect('snapshot', doc, { changes: true }, win);
  assert.equal(changedScope.full_view_reason, 'scope_changed');
});

test('clipped pricing table search includes active heading, columns and full row in plain and table reads', () => {
  const cells = (tag, ...text) => tree('tr', {}, ...text.map(t => tree(tag, {}, t)));
  const notes = 'Includes priority support, custom audit logs and team SSO across workspaces.';
  const body = tree('body', {},
    tree('section', {},
      tree('h2', {}, 'Annual Plans'),
      tree('table', {'aria-label':'Plan comparison'},
        cells('th', 'Plan', 'Price', 'Units', 'Notes'),
        cells('td', 'Starter', '$19', 'per seat / month', notes),
        cells('td', 'Pro', '$49', 'per seat / month', notes))));
  const tableHit = runTree('read', {view:'tables', find:'$49', context:8}, body).matches[0];
  assert.equal(tableHit.cut, 'both');
  assert.equal(tableHit.heading, 'Annual Plans');
  assert.equal(tableHit.table, 'Plan comparison');
  assert.deepEqual(tableHit.columns, ['Plan', 'Price', 'Units', 'Notes']);
  assert.deepEqual(tableHit.row, ['Pro', '$49', 'per seat / month', notes]);

  // Plain read (without view="tables") also attaches the heading, columns and full row when clipped.
  const plainBody = tree('body', {},
    tree('section', {},
      tree('h2', {}, 'Annual Plans'),
      tree('table', {},
        cells('th', 'Plan', 'Price', 'Units', 'Notes'),
        cells('td', 'Pro', '$49', 'per seat / month', notes))));
  Object.defineProperty(plainBody, 'innerText', {
    get: () => `Annual Plans\nPlan\tPrice\tUnits\tNotes\nPro\t$49\tper seat / month\t${notes}`,
  });
  const plainHit = runTree('read', {find:'$49', context:6}, plainBody).matches[0];
  assert.equal(plainHit.cut, 'both');
  assert.equal(plainHit.heading, 'Annual Plans');
  assert.deepEqual(plainHit.columns, ['Plan', 'Price', 'Units', 'Notes']);
  assert.deepEqual(plainHit.row, ['Pro', '$49', 'per seat / month', notes]);
});

test('zero-width skeleton cells do not satisfy ready min_chars or hide visible empty-state text', () => {
  const panel = {
    checkVisibility: () => true, getClientRects: () => [{}],
    getAttribute: () => null, matches: () => false,
    innerText: '\u200b\n\u200b\n\u200b\n\u200b\n\u200b',
  };
  const document = {title:'Approvals', documentElement:{}, readyState:'complete', querySelector:() => panel};
  const check = runInNewContext('(' + ready + ')', {
    document, location:{href:'https://app.test/approvals'}, performance:{timeOrigin:1},
  });
  const skeleton = check({selector:'#list', min_chars:1});
  assert.equal(skeleton.matched, false);
  assert.equal(skeleton.chars, 0);
  assert.equal(skeleton.reason, 'element empty');
  panel.innerText = 'Needs your review 0\nNo approval requests found';
  const loaded = check({selector:'#list', min_chars:1});
  assert.equal(loaded.matched, true);
  assert.ok(loaded.chars > 20);

  // An empty/zero-width-space main landmark falls back to visible text elsewhere in root.
  const body = tree('body', {},
    tree('main', {}, '\u200b\u200b\u200b\u200b\u200b'),
    tree('div', {}, tree('h2', {}, 'Needs your review 0'), tree('p', {}, 'No approval requests found')));
  const article = runTree('read', {view:'article'}, body);
  assert.match(article.text, /No approval requests found/);
});

test('snapshot stops cleanly within its time budget and returns a partial view', () => {
  const items = Array.from({length: 140}, (_, i) => tree('p', {}, `Item ${i}`));
  const body = tree('body', {}, ...items);
  let now = 0;
  const result = runTree('snapshot', {}, body, {performance: {now: () => (now += 3000)}});
  assert.equal(result.partial, true);
  assert.equal(result.stopped_reason, 'time_budget');
  assert.equal(result.budget_ms, 5000);
  assert.ok(result.view.includes('Item 0'));
  assert.equal(typeof result.next, 'number');
  assert.deepEqual(result.continue_with, {offset: result.next});
});

test('a partial dialog traversal cannot remove unseen rows from a cached snapshot', () => {
  const body = tree('body', {}, tree('dialog', {}, ...Array.from({length: 100}, (_, i) =>
    tree('button', {}, 'Option ' + i))));
  let now = 0, tick = 0;
  const context = treeContext(body, {performance:{now: () => (now += tick)}});
  const take = () => plain(runInNewContext('(' + page + ')({op:"snapshot",args:{changes:true,mask:true}})', context));
  assert.ok(take().view.includes('Option 99'));
  tick = 6000;
  const partial = take();
  assert.equal(partial.partial, true);
  assert.equal(partial.remove, undefined);
  assert.equal(partial.full_view_reason, 'time_budget');
  assert.equal(partial.continue_with.mask, true);
  tick = 0;
  assert.ok(take().view.includes('Option 99'));
});

test('a price shared by identical rows cannot borrow the first table heading', () => {
  const section = name => tree('section', {}, tree('h2', {}, name), tree('table', {},
    tree('tr', {}, tree('td', {}, 'Pro'), tree('td', {}, '$49'), tree('td', {}, 'per seat'))));
  const body = tree('body', {}, section('Monthly'), section('Annual'));
  Object.defineProperty(body, 'innerText', {get: () => 'Monthly\nPro\t$49\tper seat\nAnnual\nPro\t$49\tper seat'});
  const matches = runTree('read', {find:'$49', context:0}, body).matches;
  assert.equal(matches.length, 2);
  assert.ok(matches.every(m => m.row_ambiguous && !m.heading && !m.row));
});

test('overlapping find excerpts merge instead of duplicating surrounding context', async () => {
  const res = await read('alpha word beta word gamma', {find:'word', context:20});
  assert.equal(res.matches.length, 1);
  assert.equal(res.matches[0].text, 'alpha word beta word gamma');
  assert.equal(res.matches[0].merged_matches, 2);
});

test('wait and ready skip innerText layout when textContent lacks the awaited text', () => {
  let layoutReads = 0;
  const body = {
    textContent: 'Loading spinner...',
    checkVisibility: () => true,
    getClientRects: () => [{}],
    get innerText() {
      layoutReads++;
      return 'Loading spinner...';
    },
  };
  const doc = {
    title: 'App',
    documentElement: {},
    readyState: 'complete',
    body,
    querySelector: () => null,
  };
  const ctx = {document: doc, window: {}, crypto: webcrypto, location: {href: 'https://a.test/'}, performance: {timeOrigin: 1}};
  const runWait = args => plain(runInNewContext(`(${page})(${JSON.stringify({op:'wait',args})},null,null,null,null,${address})`, ctx));
  const runReady = runInNewContext('(' + ready + ')', ctx);

  assert.deepEqual(runWait({text: 'Dashboard'}).missing, ['text']);
  assert.equal(layoutReads, 0, 'wait must not read innerText when textContent lacks the text');
  assert.equal(runReady({text: 'Dashboard'}).reason, 'text missing');
  assert.equal(layoutReads, 0, 'ready must not read innerText when textContent lacks the text');

  // Once text is present (including across collapsed whitespace or case-transform), innerText is checked.
  body.textContent = 'Welcome   to  DASHBOARD';
  Object.defineProperty(body, 'innerText', {
    get() {
      layoutReads++;
      return 'Welcome to Dashboard';
    },
  });
  assert.equal(runWait({text: 'Welcome to Dashboard'}).matched, true);
  assert.equal(layoutReads, 1);
  assert.equal(runReady({text: 'Welcome to Dashboard'}).matched, true);
  assert.equal(layoutReads, 2);
});

test('snapshot walk skips getComputedStyle for visible and box-bearing nodes while still pruning display:none', () => {
  let computedCalls = 0;
  const hiddenChild = tree('p', {}, 'Should skip');
  const hidden = tree('div', {display: 'none'}, hiddenChild);
  hidden.checkVisibility = () => false;
  hidden.lastChild = hiddenChild;
  hiddenChild.lastChild = hiddenChild.childNodes.at(-1);
  const visHidden = tree('div', {display: 'block'}, tree('p', {}, 'Child visible'));
  visHidden.checkVisibility = opts => !opts?.visibilityProperty;
  const body = tree('body', {}, tree('p', {}, 'Shown'), hidden, visHidden);
  const document = {
    body,
    createTreeWalker: root => {
      const nodes = descendants(root);
      let i = 0;
      const walker = {
        currentNode: root,
        nextNode() {
          if (walker.currentNode !== root) {
            const idx = nodes.indexOf(walker.currentNode);
            if (idx >= i) i = idx + 1;
          }
          const next = nodes[i++];
          if (next) walker.currentNode = next;
          return next;
        },
      };
      return walker;
    },
  };
  const code = `(${page})(${JSON.stringify({op:'snapshot', args:{}})},null,null)`;
  const result = plain(runInNewContext(code, {
    document,
    window: {},
    crypto: webcrypto,
    location: {href: 'https://docs.test/page'},
    getComputedStyle: el => {
      computedCalls++;
      return {display: el.display};
    },
  }));
  assert.match(result.view, /Shown/);
  assert.match(result.view, /Child visible/);
  assert.doesNotMatch(result.view, /Should skip/);
  assert.equal(computedCalls, 1, 'getComputedStyle should only run on nodes without a CSS box');
});
