import assert from 'node:assert/strict';
import {webcrypto} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = name => readFileSync(new URL('../src/mcp/agent/' + name, import.meta.url), 'utf8');
const page = source('page.js');
const search = source('find.js');
const ready = source('ready.js');
const view = source('view.js');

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
  const posted = [];
  let receive;
  const radio = (label,id,checked=false,disabled=false) => {
    const node = {localName:'input',type:'radio',name:'branch',value:label,checked,disabled,dataset:{},
      labels:[{textContent:' '+label+' ',dataset:id ? {canvasId:id} : {}}],
      matches:s=>s.includes('input[type=radio]'),closest:()=>null,getAttribute:()=>null,
      click(){ for (const n of radios) n.checked = n===node; node.clicks = (node.clicks ?? 0)+1; }};
    return node;
  };
  const radios = [radio('Branch 1','b1',true),radio('Branch 2','b2'),radio('Same'),radio('Same'),
    radio('Locked',null,false,true),radio('b2','other')];
  class Channel { port1 = {postMessage:event=>posted.push(event),set onmessage(fn) { receive = fn; }}; }
  const content = runInNewContext('('+source('canvas-content.js')+')',{
    MessageChannel:Channel,addEventListener(){},
    document:{hidden:false,querySelectorAll:s=>s==='*' ? [] : radios}
  });
  content({},true,null);
  const ask = async choose => {
    posted.length = 0;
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

function playerFixture() {
  const draws = [], labels = [], steps = [];
  let handler;
  const player = {id:'sample00001',ad:false,getVideoData(){return {video_id:this.id};},
    classList:{contains:()=>player.ad}};
  class Video {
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
      if (t===3) return;
      if (t===4) player.id = 'sample00002';
      queueMicrotask(()=>{
        handler?.(0,{mediaTime:t-1});
        handler?.(0,{mediaTime:t-0.01});
      });
    }
    get currentTime() { return this.clock; }
  }
  const el = Object.assign(new Video(),{duration:20,readyState:4,isConnected:true,
    currentSrc:'https://example.org/secret?token=hidden',videoWidth:640,videoHeight:360});
  const canvas = {
    getContext:()=>({fillRect(){},drawImage:(_, ...args)=>draws.push(args),fillText:s=>labels.push(s)}),
    toDataURL:()=> 'data:image/jpeg;base64,YQ=='
  };
  const fn = runInNewContext('('+source('video.js')+')',{
    HTMLMediaElement:Video,HTMLVideoElement:Video,URL,location:{href:'https://www.youtube.com/watch?v=sample00001'},
    document:{createElement:()=>canvas,querySelector:()=>el},setTimeout,clearTimeout,
  });
  return {el,player,draws,labels,steps,canvas,read:options=>fn(el,options)};
}

test('media advertises capabilities without reflecting a signed decoder URL', async () => {
  const {el,read} = playerFixture();
  el.error = {code:4,message:el.currentSrc};
  const status = await read({});
  assert.equal(status.error_code,4);
  assert.equal(status.error,'unsupported source');
  assert.deepEqual([...status.declared_codecs],['avc1','mp4a']);
  assert.equal(status.support.avc,'unsupported');
  assert.equal(status.support.vp9,'probably');
  assert.doesNotMatch(JSON.stringify(status),/secret|token/);
});

test('video frames reject stale callbacks, retain partial results and stop at autoplay', async () => {
  const {read,el,steps,canvas,draws,labels} = playerFixture();
  const result = await read({times:[1,3,2,4,5],frame_timeout_ms:100,video_id:'sample00001',frame_width:168});
  assert.equal(el.paused,true);
  assert.deepEqual(steps,[1,3,2,4]);
  assert.equal(draws.length,2);
  assert.equal(canvas.width,504);
  assert.equal(result.frames[0].actual,0.99);
  assert.equal(result.frames[0].player_id,'sample00001');
  assert.equal(result.frames[2].rect.x,12);
  assert.equal(result.frames[1].missing,'frame timeout');
  assert.match(result.frames[3].missing,/mismatch/);
  assert.deepEqual([...result.missing],[3,4,5]);
  assert.equal(labels[0],'0.990s');
  assert.equal(result.jpeg,'YQ==');
});

test('video frames refuse ads and mismatched players before seeking and honor blocked exports', async () => {
  const {read,player,steps,canvas} = playerFixture();
  await assert.rejects(read({times:[1],video_id:'sample00002'}),/mismatch/);
  player.ad = true;
  await assert.rejects(read({times:[1]}),/ad playing/);
  assert.deepEqual(steps,[]);
  player.ad = false;
  canvas.toDataURL = ()=>{throw Error('private URL');};
  const result = await read({times:[1,20]});
  assert.equal(result.jpeg,undefined);
  assert.deepEqual([...result.missing],[1,20]);
  assert.doesNotMatch(JSON.stringify(result),/private URL/);
});

function control(attrs = {}, fields = {}) {
  return {
    localName:'button', getAttribute:key=>attrs[key] ?? null, querySelector:()=>null,
    matches:name=>name.startsWith('a,'), closest:()=>null,
    checkVisibility:()=>true, getClientRects:()=>[{}], isConnected:true,
    ...fields,
  };
}

function inspect(op, document, args = {}) {
  return runInNewContext('(' + page + ')(' + JSON.stringify({op,args,session:'test'}) + ')',
    {document,window:{devicePixelRatio:2},crypto:webcrypto,innerWidth:100,innerHeight:100,scrollX:0,scrollY:0,CSS:{escape:id=>id}});
}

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

test('focus errors show hidden duplicate IDs without echoing field values', async () => {
  const input = control({}, {id:'find',value:'private text',focus:()=>{}});
  const doc = {querySelector:()=>input,querySelectorAll:()=>[control({}, {checkVisibility:()=>false}),input]};
  await assert.rejects(inspect('fill',doc,{selector:'#find'}), error =>
    error.message.includes('visible=true') && error.message.includes('hidden=1') && !error.message.includes(input.value));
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
  panel.innerText = '43 visits';
  assert.notDeepEqual(first.marker, check(args).marker);
  assert.equal(check({...args,selector:'#missing'}).reason, 'element missing');
  assert.equal(check({...args,url:'/other'}).matched, false);
});

async function read(text, args, section, root) {
  const document = {
    body: root ?? {innerText:text},
    querySelector: name => name === 'main' && {innerText:section, isConnected:true},
  };
  const input = JSON.stringify({op:'read', args, session:'test'});
  const code = '(' + page + ')(' + input + ',' + (args.find == null ? 'null' : search) + ',' +
    (args.view ? view : 'null') + ',' + (args.report ? source('report.js') : 'null') + ')';
  return structuredClone(await runInNewContext(code, {window:{}, document, crypto:webcrypto,location:{href:'https://example.com/doc'}}));
}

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
  assert.deepEqual(result.report,{filters:['Shorts','[email]'],date_range:['Last 28 days'],
    region:['Germany'],currency:[],currency_markers:['€','EUR','$']});
});

test('pricing context stays bounded even during search and never infers region', async () => {
  const root = control({}, {innerText:'$8 per month', querySelectorAll:()=>
    Array.from({length:20},()=>control({}, {innerText:'item'}))});
  const result = await read('',{find:'month',report:{filters:'.chip'}},null,root);
  assert.equal(result.matches.length,1);
  assert.deepEqual(result.report.currency_markers,['$']);
  assert.equal(result.report.region,undefined);
  assert.equal(result.report.filters.length,16);
  assert.equal(result.report.truncated,true);
});

test('sections retain headings and article reads can mask emails before filtering', async () => {
  const main = control({}, {matches:()=>true,innerText:'Owner user@example.com',querySelectorAll:()=>[
    control({}, {matches:()=>true,id:'billing',innerText:'Billing'}),
    control({}, {matches:()=>false,innerText:'Next payment'})
  ]});
  assert.equal((await read('',{view:'article',mask:true},null,main)).text,'Owner [email]');
  const result = await read('',{view:'sections',find:'payment'},null,main);
  assert.equal(result.matches[0].text,'Billing\thttps://example.com/doc#billing\tNext payment');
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
  assert.deepEqual(await read(text, {find:'.*'}), {matches:[], total:text.length, next:null});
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
  });
  assert.deepEqual({...check(null)}, {url: 'https://shop.test/item#saved', hash: '#saved', title: 'Item', status: 200});
  assert.deepEqual({...check('#price').element},
    {count: 2, exists: true, visible: true, text: '12 EUR', disabled: false});
  const pass = check('#pass').element;
  assert.equal(pass.value_hidden, true);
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
