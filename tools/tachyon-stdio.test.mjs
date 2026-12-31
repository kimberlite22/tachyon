import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { callTimeout, catalog, classifyTransportError, connection, identity, nativeHandler, parseTasklistRunning, translate } from './tachyon-stdio.mjs';

// A fake Tachyon MCP server and one bridge connected to it, both closed after the test.
// reply gets each parsed request and returns its result, or ends the response itself.
// Set endpoint on the returned object to rotate, drop or publish the browser.
async function fakeTachyon(t, reply, {token = 'first', published = true, onMessage, running, caller} = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-test-'));
  const server = createServer(async (req,res) => {
    let input = '';
    for await (const chunk of req) input += chunk;
    const request = JSON.parse(input);
    const result = await reply(request,res);
    if (!res.writableEnded) res.end(JSON.stringify({id:request.id,result}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const fake = {dir, messages:[], origin:'http://127.0.0.1:'+server.address().port};
  fake.endpoint = published ? {origin:fake.origin,token} : null;
  const output = message => { fake.messages.push(message); onMessage?.(message); };
  const link = connection(dir,()=>fake.endpoint,fake.endpoint,output);
  fake.handle = nativeHandler(link,path.join(dir,'cache'),output,caller,running);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
  return fake;
}

test('parseTasklistRunning ignores exited zero-memory zombie rows and detects live tachyon.exe', () => {
  assert.equal(parseTasklistRunning('INFO: No tasks are running which match the specified criteria.'), false);
  assert.equal(parseTasklistRunning('"tachyon.exe","1234","Console","1","0 K"\r\n'), false);
  assert.equal(parseTasklistRunning('"tachyon.exe","1234","Console","1","0 K"\r\n"tachyon.exe","5678","Console","1","84,120 K"\r\n'), true);
});

test('classifyTransportError distinguishes resets, refusals and timeouts from generic failures', () => {
  const reset = classifyTransportError(Object.assign(new Error('fetch failed'), {cause:{code:'ECONNRESET'}}));
  assert.equal(reset.state, 'connection_reset');
  assert.equal(reset.code, 'ECONNRESET');
  const refused = classifyTransportError(Object.assign(new Error('fetch failed'), {cause:{code:'ECONNREFUSED'}}));
  assert.equal(refused.state, 'connection_refused');
  const timedOut = classifyTransportError(Object.assign(new Error('aborted'), {name:'TimeoutError'}));
  assert.equal(timedOut.state, 'timeout');
  const generic = classifyTransportError(new Error('Tachyon MCP returned HTTP 503'));
  assert.equal(generic.state, 'unreachable');
});

test('a fresh session that never used the previous browser gets no stale browser_restart notice', async t => {
  const fake = await fakeTachyon(t, request => request.method === 'tools/list'
    ? {tools:[tool('open')], _meta:{'tachyon/version':'0.1.0.400','tachyon/commit':'a'.repeat(40),'tachyon/cef':'158.1.1','tachyon/catalogHash':'deadbeef01234567','tachyon/catalogCount':48}}
    : {content:[{type:'text',text:'{"tab":1}'}]}, {running:()=>true});
  const {handle,messages} = fake;
  // Session initializes and lists tools, then Tachyon restarts before its first tab call.
  await handle({id:1,method:'tools/list'});
  fake.endpoint = {...fake.endpoint,token:'second'};
  await handle({id:2,method:'tools/call',params:{name:'new_page',arguments:{url:'https://example.com'}}});
  const firstOpen = JSON.parse(messages.at(-1).result.content[0].text);
  assert.equal(firstOpen.browser_restart, undefined);
  // After this session has used the browser, a subsequent restart IS reported.
  fake.endpoint = {...fake.endpoint,token:'third'};
  await handle({id:3,method:'tools/call',params:{name:'new_page',arguments:{url:'https://example.org'}}});
  const afterUse = JSON.parse(messages.at(-1).result.content[0].text);
  assert.match(afterUse.browser_restart, /Tachyon restarted/);
  // connection_status surfaces bridge, catalog and browser metadata.
  await handle({id:4,method:'tools/call',params:{name:'connection_status',arguments:{}}});
  const status = JSON.parse(messages.at(-1).result.content[0].text);
  assert.equal(status.integration, 'native');
  assert.equal(status.bridge, 'tachyon-stdio');
  assert.equal(status.catalog.source, 'live');
  assert.equal(status.catalog.server_hash, 'deadbeef01234567');
  assert.equal(status.browser.version, '0.1.0.400');
  assert.equal(status.browser.commit, 'a'.repeat(40));
  assert.equal(status.browser.cef, '158.1.1');
});

// The packaged smoke test checks the real browser against the same names.
const names = JSON.parse(fs.readFileSync(new URL('./catalog-names.json', import.meta.url), 'utf8'));

test('download replies distinguish old receipts from reused IDs after a restart', async t => {
  let records = [
    {id:1,tab:2,state:'Completed',path:'finished.zip',url:'private',received:20,total:20},
    {id:2,tab:2,state:'InProgress',path:'partial.zip',received:5,total:20}
  ];
  const fake = await fakeTachyon(t, request => request.method === 'tools/list'
    ? {tools:[tool('downloads')]}
    : {content:[{type:'text',text:JSON.stringify(records)}]});
  const list = async id => {
    await fake.handle({id,method:'tools/call',params:{name:'downloads',arguments:{}}});
    return fake.messages.at(-1).result.content.map(b=>JSON.parse(b.text));
  };
  await list(1);
  fake.endpoint = {...fake.endpoint,token:'second'};
  records = [{id:1,tab:3,state:'InProgress',path:'new.zip'}];
  const [live,history] = await list(2);
  assert.deepEqual(live,records);
  assert.deepEqual(history.previous_browser_downloads.map(d=>[d.path,d.outcome]),
    [['finished.zip','Completed'],['partial.zip','unknown']]);
  assert.equal(JSON.stringify(history).includes('private'),false);
  assert.equal((await list(3)).some(b=>b.previous_browser_downloads),false);
});

test('long waits extend only the relevant calls and keep the original page timeout', () => {
  const request = (name,args) => ({method:'tools/call',params:{name,arguments:args}});
  assert.equal(callTimeout(request('request_approval',{timeout_seconds:180})),305000);
  const open = translate(request('new_page',{timeout:1400,queue_timeout_ms:180000}),{});
  assert.equal(open.params.arguments.timeout,1400);
  assert.equal(callTimeout(open),305000);
  assert.equal(callTimeout(request('open',{queue_timeout_ms:0})),125000);
  assert.equal(callTimeout(request('watch',{seconds:240})),365000);
  assert.equal(callTimeout(request('listen',{seconds:120})),245000);
  assert.equal(callTimeout(request('downloads',{timeout:240000})),365000);
  assert.equal(callTimeout(request('read',{timeout_seconds:180})),125000);
});

const bridge = fileURLToPath(new URL('./tachyon-mcp-bridge.mjs', import.meta.url));
const tool = name => ({ name, inputSchema: { type:'object', properties:{} } });

test('tab ID translation keeps history and reload arguments',()=>{
  for(const [name,field,value] of [['go_back','steps',3],['go_forward','steps',2],['reload','bypass_cache',true]]){
    const raw=tool(name);
    raw.inputSchema.properties={tab_id:{},[field]:{default:1}};
    const {properties}=catalog([raw])[0].inputSchema;
    assert.ok(properties.tab && properties[field] && !properties.tab_id);
    const request=translate({method:'tools/call',params:{name,arguments:{tab:9,[field]:value}}},{});
    assert.deepEqual(request.params.arguments,{tab_id:9,[field]:value});
  }
});

test('only the bridge can supply session metadata, including for aliases and old catalogs', () => {
  const who = {'tachyon/session':'mine','tachyon/sessionProof':'issued'};
  const stale = tool('tabs');
  stale.inputSchema.properties.session = {type:'string'};
  const closer = tool('close_page');
  closer.inputSchema.properties.session = {type:'string'};
  const listed = catalog([stale,closer]);
  assert.deepEqual(listed.map(t=>t.name),['list_pages','close_page','tool_info','tool_call','connection_status']);
  assert.ok(listed.every(t=>!t.inputSchema.properties.session));
  for (const name of ['tabs','read','close_tab','close_page','close_all_pages','new_page']) {
    const message = {method:'tools/call',params:{name,arguments:{tab:5,session:'other'},
      _meta:{'tachyon/session':'other','tachyon/sessionProof':'fake'}}};
    assert.throws(()=>translate(message,who),/Cannot change session/);
    message.params.arguments.session='mine';
    const {params} = translate(message,who);
    assert.deepEqual(params._meta,who);
    assert.ok(!Object.hasOwn(params.arguments,'session'));
  }
});

test('one visible name per tab action, with background and activation flags kept distinct', () => {
  const raw = ['open','tabs','cleanup','close_page','close_tab','perform'].map(tool);
  raw[0].inputSchema.properties = {activate:{type:'boolean'},session:{type:'string'}};
  const shown = catalog(raw);
  const listed = shown.map(t=>t.name);
  assert.ok(names.listed.every(name=>listed.includes(name)), listed.join());
  assert.ok(names.hidden.every(name=>!listed.includes(name)), listed.join());
  assert.deepEqual(listed,['new_page','list_pages','cleanup','close_page','perform','tool_info','tool_call','connection_status']);
  assert.deepEqual(shown[0].inputSchema.properties,{background:{type:'boolean',default:true}});
  assert.ok(raw[0].inputSchema.properties.activate && raw[0].inputSchema.properties.session);
  const call = (name,args={})=>translate({method:'tools/call',params:{name,arguments:args}},{}).params;
  assert.equal(call('new_page').arguments.activate,false);
  assert.equal(call('new_page',{background:false}).arguments.activate,true);
  assert.equal(call('open',{activate:true}).arguments.activate,true);
  assert.equal(call('list_pages').name,'tabs');
  assert.equal(call('close_all_pages').name,'cleanup');
});

test('only a browser with close_page advertises a single close action', () => {
  // Before close_page, a browser's close_tab could close any tab, even the user's.
  const old = catalog(['tabs','cleanup','close_tab'].map(tool)).map(t => t.name);
  assert.ok(!old.includes('close_page') && !old.includes('close_tab') && old.includes('cleanup'));
  const raw = ['close_page','close_tab'].map(tool);
  const force = {type:'boolean',default:false};
  for (const t of raw) t.inputSchema.properties.force = force;
  const tools = catalog(raw);
  assert.deepEqual(tools.find(t=>t.name==='close_page').inputSchema.properties.force, force);
  assert.deepEqual(tools.find(t=>t.name==='close_page').inputSchema.required,['tab']);
  assert.ok(!tools.some(t=>t.name==='close_tab'));
  for (const name of ['close_page','close_tab']) {
    const send = tab => translate({method:'tools/call', params:{name,arguments:{tab}}}, {}).params;
    assert.equal(send(19).name, name);
    assert.deepEqual(send(19).arguments, {tab_id:19});
    const forced = translate({method:'tools/call', params:{name,arguments:{tab:19,force:true}}}, {});
    assert.deepEqual(forced.params.arguments, {tab_id:19,force:true});
    assert.throws(() => send(undefined));
  }
});

test('a new bridge refuses both closes on an older browser and sends them to a current one', async t => {
  let tools = ['tabs','cleanup','close_tab'];
  const calls = [];
  const fake = await fakeTachyon(t, request => {
    if (request.method === 'tools/call') calls.push(request.params);
    return request.method === 'tools/list' ? {tools:tools.map(tool)} :
      {content:[{type:'text',text:'{"closed":3}'}]};
  }, {token:'old-browser', running:()=>true});
  const {handle,messages} = fake;
  const listed = async () => {
    await handle({id:1,method:'tools/list'});
    return messages.at(-1).result.tools.map(t => t.name);
  };
  const close = async name => {
    await handle({id:2,method:'tools/call',params:{name,arguments:{tab:3}}});
    return messages.at(-1).result;
  };
  // Also before the client ever listed tools.
  for (const name of ['close_page','close_tab']) {
    const refused = await close(name);
    assert.ok(refused.isError);
  }
  const old = await listed();
  assert.ok(!old.includes('close_page') && !old.includes('close_tab') && old.includes('cleanup'));
  assert.ok((await close('close_tab')).isError);
  assert.deepEqual(calls,[]);

  tools = ['open','tabs','cleanup','close_page','close_tab','plugins','canvas'];
  fake.endpoint = {...fake.endpoint,token:'current-browser'};
  const current = await listed();
  assert.ok(current.includes('close_page') && !current.includes('close_tab'));
  assert.ok(!current.includes('canvas'));
  await handle({id:3,method:'tools/call',params:{name:'tool_info',arguments:{name:'canvas'}}});
  assert.ok((await listed()).includes('canvas'));
  for (const name of ['open','tabs','close_tab','close_all_pages']) {
    assert.ok(!current.includes(name));
    await handle({id:4,method:'tools/call',params:{name:'tool_info',arguments:{name}}});
    const info = JSON.parse(messages.at(-1).result.content[0].text);
    assert.equal(info.tool.name,name);
    if (name==='open') assert.ok(!info.tool.inputSchema.properties.background);
  }
  assert.deepEqual(calls,[]);
  for (const name of ['close_page','close_tab']) assert.ok(!(await close(name)).isError);
  assert.deepEqual(calls.map(c => [c.name,c.arguments]),
    [['close_page',{tab_id:3}],['close_tab',{tab_id:3}]]);
});

test('an agent hears about a restart once, from Tachyon itself when it names the tabs that came back', async t => {
  let notice = null, plain = false;
  const fake = await fakeTachyon(t, request => {
    const status = notice ? {tab:7,browser_restarted:notice} : {tab:7};
    const content = plain ? [{type:'text',text:'page'},{type:'text',text:JSON.stringify({browser_restarted:notice})}] :
      [{type:'text',text:JSON.stringify(status)}];
    return request.method === 'tools/list' ? {tools:[tool('read')]} : {content};
  }, {running:()=>true});
  const {handle,messages} = fake;
  const read = async () => {
    await handle({id:1,method:'tools/call',params:{name:'read',arguments:{tab:7}}});
    return messages.at(-1).result.content;
  };
  assert.equal(JSON.parse((await read())[0].text).browser_restart,undefined);
  fake.endpoint = {...fake.endpoint,token:'second'};
  notice = {message:'Tachyon restarted just now.',tabs:[{previous_tab:3,tab:7}]};
  const named = JSON.parse((await read())[0].text);
  assert.deepEqual(named.browser_restarted,notice);
  assert.equal(named.browser_restart,undefined,'one notice, not two');
  notice = null;
  assert.equal(JSON.parse((await read())[0].text).browser_restart,undefined,'the restart was told');
  // The notice can follow plain page text in a block of its own.
  fake.endpoint = {...fake.endpoint,token:'third'};
  notice = {message:'Tachyon restarted just now.',tabs:[]};
  plain = true;
  const blocks = await read();
  assert.equal(blocks.length,2);
  assert.ok(blocks.every(block => !block.text.includes('"browser_restart"')));
  // An agent with no tabs that came back still hears it from its bridge.
  notice = null;
  plain = false;
  fake.endpoint = {...fake.endpoint,token:'fourth'};
  assert.match(JSON.parse((await read())[0].text).browser_restart,/Tachyon restarted/);
});

test('connection diagnostics handle absent, stale and rotated endpoints without replaying calls', async t => {
  let reachable = false, running = true;
  let checksProof = false;
  const actions = [];
  const fake = await fakeTachyon(t, (request,res) => {
    if (!reachable) return void res.writeHead(503).end();
    if (request.method === 'tools/call') actions.push(request.params.name);
    const result = request.method === 'tools/list' ? {tools:[tool('tabs')]} :
      {content:[{type:'text',text:'{"tabs":[]}'}]};
    if (checksProof) {
      const verified = !!request.params._meta?.['tachyon/sessionProof'];
      result._meta = {'tachyon/sessionVerified':verified};
      if (!verified && request.method === 'tools/call') {
        result.isError = true;
        result.content[0].text = 'This Tachyon MCP bridge is outdated.';
      }
    }
    return result;
  }, {published:false, running:()=>running});
  const {handle,messages,dir,origin} = fake;
  const call = async (name='connection_status') => {
    await handle({id:1,method:'tools/call',params:{name,arguments:{}}});
    const text = messages.at(-1).result.content[0].text;
    assert.doesNotMatch(text,/127\.0\.0\.1|test-token|\/mcp\//);
    return JSON.parse(text);
  };
  const missing = await call();
  assert.equal(missing.state,'missing_endpoint');
  assert.equal(missing.generation,0);
  assert.equal(missing.last_success,null);
  assert.equal(missing.process_running,true);
  running = false;
  assert.equal((await call()).process_running,false);
  fake.endpoint = {origin,token:'test-token'};
  await handle({id:2,method:'initialize',params:{clientInfo:{name:'Fixture'}}});
  assert.equal(messages.at(-1).result.serverInfo.version,'offline');
  await handle({id:3,method:'tools/list'});
  assert.equal(messages.at(-1).result.tools[0].name,'connection_status');
  assert.equal((await call()).state,'unreachable');
  reachable = true;
  const online = await call();
  assert.equal(online.state,'connected');
  assert.equal(online.isolation,'unavailable, update Tachyon');
  assert.ok(Date.parse(online.last_success));
  assert.equal(online.generation,1);
  assert.match(online.session,/^[a-f0-9]{24}$/);
  assert.equal(online.client,process.env.TACHYON_AGENT || 'Fixture');
  const empty = await call('list_pages');
  assert.deepEqual(empty.tabs,[]);
  assert.equal(empty.connection.session,online.session);
  assert.equal(empty.connection.generation,1);
  fake.endpoint = null;
  assert.equal((await call()).last_success,empty.connection.last_success);
  fake.endpoint = {origin,token:'test-token2'};
  const second = await call('tabs');
  assert.equal(second.connection.generation,2);
  assert.equal(second.connection.isolation,'unavailable, update Tachyon');
  assert.equal((await call('tabs')).connection.isolation,undefined);
  // Agents that never call tabs still learn once per browser that isolation is off.
  fake.endpoint = {...fake.endpoint,token:'test-token2b'};
  assert.equal((await call('cleanup')).isolation,'unavailable, update Tachyon');
  assert.equal((await call('cleanup')).isolation,undefined);
  checksProof = true;
  fake.endpoint = {...fake.endpoint,token:'test-token3'};
  await handle({id:4,method:'tools/call',params:{name:'tabs',arguments:{}}});
  const refused = messages.at(-1).result;
  assert.ok(refused.isError);
  const failure = JSON.parse(refused.content[1].text);
  assert.equal(failure.connection.state,'session_error');
  assert.equal(failure.browser_restart,undefined);
  assert.equal((await call()).state,'session_error');
  fs.writeFileSync(path.join(dir,'mcp-session.key'),Buffer.alloc(32,7));
  fake.endpoint = {...fake.endpoint,token:'test-token4'};
  const recovered = await call();
  assert.equal(recovered.state,'connected');
  assert.equal(recovered.isolation,undefined);
  assert.equal((await call('tabs')).connection.isolation,undefined);
  assert.deepEqual(actions,['tabs','tabs','tabs','cleanup','cleanup','tabs','tabs']);
});

test('connection status shows the agent name as the browser records it', async t => {
  // Identity::new collapses whitespace, drops control characters and keeps 64 characters.
  const name = ' two\twords\n\u0007' + '\u{1F600}'.repeat(70);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-name-'));
  t.after(()=>fs.rmSync(dir,{recursive:true,force:true,maxRetries:3}));
  const {handle,messages} = await fakeTachyon(t, () => ({}),
    {published:false, running:()=>false, caller:identity({},name,dir)});
  await handle({id:1,method:'tools/call',params:{name:'connection_status',arguments:{}}});
  assert.equal(JSON.parse(messages.at(-1).result.content[0].text).client,
    'two words ' + '\u{1F600}'.repeat(54));
});

test('each live bridge waits through the gap and recognizes a changed port only once', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-reconnect-'));
  const old = {origin:'http://127.0.0.1:1234',token:'old'};
  let endpoint = old;
  const clients = [[],[]].map(messages => {
    const link = connection(dir,()=>endpoint,old,m=>messages.push(m));
    link.watch();
    return {link,messages};
  });
  t.after(()=>{
    for (const {link} of clients) link.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
  endpoint = null;
  const waiting = clients.map(({link})=>link.ready(1));
  const cancelled = clients[0].link.ready(2);
  clients[0].link.cancel(2);
  endpoint = {...old,origin:'http://127.0.0.1:5678'};
  for (const {link,messages} of clients) {
    link.read();
    link.read();
    assert.deepEqual(messages.map(m=>m.method),['notifications/message','notifications/tools/list_changed']);
    assert.equal(link.notice(old),undefined,'a late reply cannot consume the notice');
    assert.match(link.notice(endpoint),/Tachyon restarted/);
    assert.equal(link.notice(endpoint),undefined);
  }
  assert.deepEqual(await Promise.all(waiting),[endpoint,endpoint]);
  assert.equal(await cancelled,undefined);
});

test('Canvas wakes once per unread gesture without replaying writes or publishing page data',
  {timeout:10000}, async t => {
  const reads = [], writes = [];
  let release, ready, notify;
  const waiting = new Promise(resolve=>ready=resolve);
  const notified = new Promise(resolve=>notify=resolve);
  const content = state => ({content:[{type:'text',text:JSON.stringify(state)}]});
  const {handle,messages} = await fakeTachyon(t, ({params}) => {
    if (params.arguments.wait_ms) {
      reads.push(params);
      return new Promise(resolve => {
        release = () => resolve(content({tab:5,cursor:4,events:[{name:'pick',value:'private value'}]}));
        ready();
      });
    }
    writes.push(params);
    return content(params.name==='canvas' ? {tab:5,viewport:[800,600],cursor:3} : {tab:9});
  }, {onMessage: message => { if (message.method) notify(message); }});
  const call = (id,name,args)=>handle({id,method:'tools/call',params:{name,arguments:args}});
  await call(1,'canvas',{title:'Idea'});
  await waiting;
  await call(2,'canvas',{tab:5,marks:[]});
  assert.equal(reads.length,1);
  assert.deepEqual(reads[0]._meta,writes[0]._meta);
  assert.deepEqual(Object.keys(reads[0].arguments).sort(),['after','tab','wait_ms']);
  assert.equal(reads[0].arguments.after,3);
  assert.equal(reads[0].arguments.tab,5);
  release();
  const hint = {tab:5,after:3,cursor:4};
  assert.deepEqual((await notified).params.data,hint);
  await call(3,'read',{tab:9});
  assert.deepEqual(JSON.parse(messages.at(-1).result.content[0].text).canvas_feedback,[hint]);
  await call(4,'read',{tab:9});
  assert.equal(JSON.parse(messages.at(-1).result.content[0].text).canvas_feedback,undefined);
  assert.equal(writes.length,4);
  assert.equal(reads.length,1);
  assert.ok(!JSON.stringify(messages).includes('private value'));
});


test('overlapping Canvas waits recover independently and retain pending clicks on closure',
  {timeout:10000}, async t=>{
  const waits=new Map(), stopped=[];
  let finish;
  const closed=new Promise(resolve=>finish=resolve);
  const {handle,messages}=await fakeTachyon(t, ({params},res)=>{
    const {tab,wait_ms,after}=params.arguments;
    const state={tab,viewport:[720,400],cursor:tab,health:{ready:true},revision:1};
    if (wait_ms) {
      const reads=waits.get(tab) ?? [];
      reads.push(after);
      waits.set(tab,reads);
      if (reads.length===1) {
        if (tab===1) return {isError:true,content:[{type:'text',text:'Browser did not respond within 70s'}]};
        res.destroy();
        return;
      }
      if (reads.length===2) {
        const count=tab===1 ? 1 : 10;
        state.cursor+=count;
        state.events=Array.from({length:count},(_,i)=>({id:tab+i+1,name:'selection'}));
      } else {
        return {isError:true,content:[{type:'text',text:'Tab '+tab+' not found'}]};
      }
    }
    return {content:[{type:'text',text:JSON.stringify(state)}]};
  },{onMessage:message=>{
    if (message.params?.data?.listening===false) {
      stopped.push(message.params.data);
      if (stopped.length===2) finish();
    }
  }});
  await Promise.all([1,2].map(tab=>handle({id:tab,method:'tools/call',
    params:{name:'canvas',arguments:{tab,follow:true}}})));
  await closed;
  assert.deepEqual(waits.get(1),[1,1,2]);
  assert.deepEqual(waits.get(2),[2,2,12]);
  const read=async id=>{
    await handle({id,method:'tools/call',params:{name:'read',arguments:{tab:11}}});
    return JSON.parse(messages.at(-1).result.content[0].text).canvas_feedback;
  };
  const notices=await read(3);
  assert.equal(notices.length,2);
  for (const {tab,events,listening,reason,missed,after} of notices) {
    assert.equal(listening,false);
    assert.equal(reason,'tab_closed');
    assert.equal(after,tab);
    assert.equal(missed,tab===1 ? undefined : 2);
    assert.deepEqual(events.map(e=>e.id),tab===1 ? [2] : [5,6,7,8,9,10,11,12]);
  }
  assert.equal(await read(4),undefined);
});

test('successive canvas selections reach only the originating session, even with no log output',
  {timeout:10000}, async t=>{
  const waits=[];
  let finish;
  const received=new Promise(resolve=>finish=resolve);
  const {handle,messages}=await fakeTachyon(t, ({params}) => {
    const args=params.arguments;
    assert.equal(args.follow,undefined);
    let state={tab:7};
    if (params.name==='canvas') {
      state={tab:7,viewport:[720,400],cursor:0,health:{ready:true},revision:3};
      if (args.wait_ms) {
        waits.push(args.after);
        if (waits.length===3) {
          finish();
          return {isError:true};
        }
        const cursor=args.after+1;
        state={...state,cursor,selection:{revision:3,target:{id:'draft'+cursor}},
          events:[{id:cursor,name:'selection',revision:3}]};
      }
    }
    return {content:[{type:'text',text:JSON.stringify(state)}]};
  });
  await handle({id:1,method:'logging/setLevel',params:{level:'error'}});
  await handle({id:2,method:'tools/call',params:{name:'canvas',arguments:{title:'Review',follow:true}}});
  await received;
  assert.deepEqual(waits,[0,1,2]);
  assert.ok(messages.every(m=>m.id));
  await handle({id:3,method:'tools/call',params:{name:'read',arguments:{tab:11,session:'two'}}});
  assert.equal(messages.at(-1).result.isError,true);
  assert.doesNotMatch(JSON.stringify(messages.at(-1)),/draft2|canvas_feedback/);
  const read=async id=>{
    await handle({id,method:'tools/call',params:{name:'read',arguments:{tab:11}}});
    return JSON.parse(messages.at(-1).result.content[0].text).canvas_feedback;
  };
  const [detail]=await read(4);
  assert.equal(detail.selection.target.id,'draft2');
  assert.deepEqual(detail.events.map(e=>e.id),[1,2]);
  assert.equal(detail.untrusted,true);
  assert.equal(await read(5),undefined);
});

for (const [title, exe, reached] of [
  ['a portable Tachyon named by TACHYON_EXE is reached through its own data folder',
    app => path.join(app,'tachyon.exe'), true],
  ['a bare TACHYON_EXE name never takes a data folder from the working directory',
    () => 'tachyon.exe', false],
]) test(title, {timeout:20000}, async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-portable-'));
  const data = path.join(root,'app','data');
  fs.mkdirSync(data,{recursive:true});
  const server = createServer(async (req,res) => {
    if (req.url === '/health') return res.end('{"browser":"tachyon","agent_mcp":1}');
    let input = '';
    for await (const chunk of req) input += chunk;
    res.end(JSON.stringify({jsonrpc:'2.0',id:JSON.parse(input).id,result:{tools:[tool('portable')]}}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  fs.writeFileSync(path.join(data,'mcp-url.txt'),'http://127.0.0.1:'+server.address().port+'/mcp/portable');
  // Every installed data folder points into the empty test folder too.
  const app = path.join(root,'app');
  const env = {...process.env, TACHYON_EXE:exe(app), TACHYON_MCP:'native',
    LOCALAPPDATA:root, XDG_DATA_HOME:root, HOME:root, USERPROFILE:root};
  delete env.TACHYON_DATA;
  const child = spawn(process.execPath,[bridge],{cwd:app,windowsHide:true,stdio:['pipe','pipe','inherit'],env});
  t.after(async ()=>{
    // The folder cannot be removed while it is the child's working directory.
    if (child.exitCode === null && child.kill()) await new Promise(resolve=>child.once('exit',resolve));
    server.closeAllConnections();
    server.close();
    fs.rmSync(root,{recursive:true,force:true,maxRetries:3});
  });
  const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]();
  child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/list'})+'\n');
  const {tools} = JSON.parse((await lines.next()).value).result;
  assert.equal(tools.some(t=>t.name==='portable'),reached);
});

for (const mode of ['native', 'offline', 'legacy']) {
  test('refresh from ' + mode + ' without restarting the client', { timeout:20000 }, async t => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-refresh-'));
    const file = name => path.join(dir,name);
    const sessions = [];
    let legacyOwner;
    let lists = 0;
    let version = mode;
    const endpoint = createServer(async (req,res) => {
      res.setHeader('content-type','application/json');
      if (req.url === '/health') return res.end(JSON.stringify({
        browser:'tachyon',agent_mcp:version === 'legacy' ? 0 : 1
      }));
      if (req.url === '/api/legacy/cdp') return res.end(JSON.stringify({cdp_port:endpoint.address().port}));
      if (req.url === '/json/version') return res.end('{}');
      if (req.url === '/json/list') return res.end('[{"type":"page","url":"about:blank"}]');
      let body = '';
      for await (const chunk of req) body += chunk;
      const msg = JSON.parse(body);
      if (req.url === '/api/legacy/open') {
        legacyOwner = msg._meta;
        return res.end('{"tab_id":12}');
      }
      if (req.url !== '/mcp/' + version) return res.writeHead(404).end();
      if (msg.params?.name === 'interrupted') {
        sessions.push(msg.params._meta);
        fs.unlinkSync(file('mcp-url.txt'));
        return res.destroy();
      }
      const read = tool('read');
      if (version.startsWith('updated')) read.inputSchema.properties.verbose = {type:'boolean'};
      if (msg.method === 'tools/list') lists++;
      const result = msg.method === 'initialize' ? {capabilities:{tools:{}}} :
        msg.method === 'tools/list' ? {tools:[tool(version.startsWith('updated')?'extra':version),read],
          _meta:{'tachyon/sessionVerified':true}} :
        {content:[{type:'text',text:'{"tab":12}'},{type:'text',text:'page'}]};
      if (msg.method === 'tools/call') sessions.push(msg.params._meta);
      res.end(JSON.stringify({jsonrpc:'2.0',id:msg.id,result}));
    });
    await new Promise(resolve=>endpoint.listen(0,'127.0.0.1',resolve));
    function publish() {
      fs.writeFileSync(file('mcp-session.key'),Buffer.alloc(32,version));
      fs.writeFileSync(file('endpoint.tmp'),'http://127.0.0.1:'+endpoint.address().port+'/mcp/'+version);
      fs.renameSync(file('endpoint.tmp'),file('mcp-url.txt'));
    }
    if (mode === 'offline') fs.writeFileSync(file('mcp-tools.json'),JSON.stringify([tool('offline')]));
    else publish();
    fs.writeFileSync(file('old.mjs'),`
      import {createInterface} from 'node:readline';
      for await (const line of createInterface({input:process.stdin})) {
        const {id,method}=JSON.parse(line);
        if(id!=null) console.log(JSON.stringify({id,jsonrpc:'2.0',result:
          method==='initialize'?{capabilities:{tools:{}}}:{tools:[{name:'legacy'}]}}));
      }`);
    const child=spawn(process.execPath,[bridge],{windowsHide:true,stdio:['pipe','pipe','inherit'],
      env:{...process.env,TACHYON_DATA:dir,TACHYON_MCP:'auto',CHROME_DEVTOOLS_MCP:file('old.mjs')}});
    t.after(()=>{
      child.stdin.end();
      if(child.exitCode===null) child.kill();
      endpoint.closeAllConnections();
      endpoint.close();
      fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
    });
    const lines=createInterface({input:child.stdout})[Symbol.asyncIterator]();
    const next=async()=>JSON.parse((await lines.next()).value);
    async function rotation(restart = true) {
      if (restart) {
        const event = await next();
        assert.equal(event.method,'notifications/message');
        assert.equal(event.params.level,'notice');
        assert.ok(!JSON.stringify(event).includes(version));
      }
      assert.deepEqual(await next(),{jsonrpc:'2.0',method:'notifications/tools/list_changed'});
    }
    let id=0;
    async function request(method,params={}) {
      child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:++id,method,params})+'\n');
      const reply=await next();
      assert.equal(reply.id,id, 'unexpected duplicate or early notification');
      assert.ok(reply.result);
      return reply.result;
    }
    const init=await request('initialize',{clientInfo:{name:'Sample'}});
    assert.equal(init.capabilities.tools.listChanged,true);
    assert.deepEqual(init.capabilities.logging,{});
    assert.equal((await request('tools/list')).tools[0].name,mode);
    if (mode === 'legacy') {
      const spoof = {'tachyon/session':'other','tachyon/sessionProof':'fake'};
      const opened = await request('tools/call',{name:'new_page',arguments:{url:'about:blank'},_meta:spoof});
      assert.ok(!opened.isError);
      assert.equal(legacyOwner['tachyon/agent'],'Sample');
      assert.match(legacyOwner['tachyon/sessionProof'],/^[A-Za-z0-9+/]{43}=$/);
      const closed = await request('tools/call',{name:'close_all_pages',arguments:{},_meta:spoof});
      assert.ok(!closed.isError);
      assert.deepEqual(sessions.pop(),legacyOwner);
    }
    if (mode === 'offline') {
      const missing = await request('tools/call',{name:'tabs',arguments:{}});
      assert.equal(missing.isError,true);
    }
    for(const name of ['version2','version3']) {
      // First launch from the offline catalog has no old endpoint. Also
      // exercise atomic replacement without an intervening delete.
      if(version!=='offline' && name==='version2') fs.unlinkSync(file('mcp-url.txt'));
      const restart = version !== 'offline';
      const expectNotice = name === 'version3' || mode === 'legacy';
      version=name;
      publish();
      await rotation(restart);
      const advertised = (await request('tools/list')).tools;
      assert.equal(advertised[0].name,name);
      assert.ok(advertised.some(t=>t.name==='tool_info'));
      const normal = await request('tools/call',{name,arguments:{}});
      assert.equal(!!JSON.parse(normal.content[0].text).browser_restart,expectNotice);
      if (name==='version3') assert.deepEqual(JSON.parse(normal.content[0].text).tool_changes.added,[name]);
    }
    assert.equal(sessions.length,2);
    if (mode === 'legacy') {
      assert.equal(sessions[0]['tachyon/session'],legacyOwner['tachyon/session']);
      assert.notEqual(sessions[0]['tachyon/sessionProof'],legacyOwner['tachyon/sessionProof']);
    }
    assert.equal(sessions[0]['tachyon/agent'],'Sample');
    assert.equal(sessions[0]['tachyon/session'],sessions[1]['tachyon/session']);
    assert.ok(sessions[0]['tachyon/sessionProof']);
    assert.notEqual(sessions[0]['tachyon/sessionProof'],sessions[1]['tachyon/sessionProof']);
    if (mode === 'native') {
      // A client that ignores notifications must learn about changed arguments
      // even if another client has already updated the shared cache.
      const calls = lists;
      version='updated1';
      const updated = tool('read');
      updated.inputSchema.properties.verbose = {type:'boolean'};
      fs.writeFileSync(file('mcp-tools.json'),JSON.stringify([tool('extra'),updated]));
      publish();
      await rotation();
      const read = () => request('tools/call',{name:'read',arguments:{tab:12}});
      const changed = await read();
      assert.equal(changed.content.length,2);
      assert.equal(changed.content[1].text,'page');
      const status = JSON.parse(changed.content[0].text);
      assert.equal(status.tab,12);
      assert.ok(status.browser_restart);
      assert.deepEqual(status.tool_changes.added,['extra']);
      assert.deepEqual(status.tool_changes.changed,['read(+verbose)']);
      assert.deepEqual(status.tool_changes.removed,['version3']);
      assert.equal((await read()).content[0].text,'{"tab":12}');
      assert.equal(lists,calls+1);
      assert.equal(sessions.length,4,'no replay of tool calls');
      const info=await request('tools/call',{name:'tool_info',arguments:{name:'read'}});
      const detail=JSON.parse(info.content[0].text);
      assert.equal(detail.source,'live');
      assert.equal(detail.tool.inputSchema.properties.verbose.type,'boolean');
      assert.equal(sessions.length,4,'tool_info must not execute a browser command');
      version='updated2';
      publish();
      await rotation();
      const same = JSON.parse((await read()).content[0].text);
      assert.ok(same.browser_restart);
      assert.equal(same.tool_changes,undefined);
      assert.equal(sessions.length,5);
      assert.equal(sessions.at(-1)['tachyon/session'],sessions[0]['tachyon/session']);
      assert.deepEqual(sessions.at(-2),sessions.at(-3));
      const lost = await request('tools/call',{name:'interrupted'});
      assert.equal(lost.isError,true);
      const cached=await request('tools/call',{name:'tool_info',arguments:{name:'read'}});
      assert.equal(JSON.parse(cached.content[0].text).source,'offline');
      assert.deepEqual(JSON.parse(cached.content[0].text).tool,detail.tool);
      await request('logging/setLevel',{level:'warning'});
      version='updated3';
      publish();
      await rotation(false);
      const resumed = await request('tools/call',{name:'tool_info'});
      assert.ok(JSON.parse(resumed.content[0].text).browser_restart);
      assert.equal((await read()).content[0].text,'{"tab":12}');
      assert.equal(sessions.length,7,'the interrupted action was never repeated');
      assert.equal(sessions.at(-1)['tachyon/session'],sessions[0]['tachyon/session']);
      assert.notEqual(sessions.at(-1)['tachyon/sessionProof'],sessions.at(-2)['tachyon/sessionProof']);
    }
    assert.ok(!fs.readFileSync(file('mcp-tools.json'),'utf8').includes('/mcp/'));
    child.stdin.end();
    assert.equal((await lines.next()).done,true);
  });
}

test('large catalogs compact tools/list to the 5 core tools while tool_info and tool_call reach every tool', async t => {
  const calls = [];
  const rawTools = [
    {name:'open',description:'Open a tab in the signed-in profile.',inputSchema:{type:'object',properties:{url:{type:'string'},activate:{type:'boolean'}}}},
    {name:'tabs',description:'List open tabs.',inputSchema:{type:'object',properties:{mine:{type:'boolean'}}}},
    {name:'close_page',description:'Close a tab.',inputSchema:{type:'object',properties:{tab_id:{type:'integer'}}}},
    {name:'read',description:'Read page text.',inputSchema:{type:'object',properties:{tab:{type:'integer'}}}},
    {name:'snapshot',description:'Inspect page controls.',inputSchema:{type:'object',properties:{tab:{type:'integer'}}}},
    {name:'video_frames',description:'Capture timestamped frames from a playing video.',inputSchema:{type:'object',properties:{tab:{type:'integer'},times:{type:'array'}}}},
    {name:'cleanup',description:'Close idle tabs.',inputSchema:{type:'object',properties:{}}},
    {name:'guardrails',description:'Manage session limits.',inputSchema:{type:'object',properties:{}}},
  ];
  const fake = await fakeTachyon(t, request => {
    if (request.method === 'tools/call') calls.push(request.params);
    return request.method === 'tools/list' ? {tools:rawTools} : {content:[{type:'text',text:'{"ok":true}'}]};
  }, {running:()=>true});
  const {handle,messages} = fake;

  const prevAll = process.env.TACHYON_MCP_ALL_TOOLS;
  delete process.env.TACHYON_MCP_ALL_TOOLS;
  t.after(() => {
    if (prevAll === undefined) delete process.env.TACHYON_MCP_ALL_TOOLS;
    else process.env.TACHYON_MCP_ALL_TOOLS = prevAll;
  });

  await handle({id:1,method:'tools/list'});
  assert.deepEqual(
    messages.at(-1).result.tools.map(entry => entry.name),
    ['new_page','list_pages','close_page','tool_info','tool_call']
  );

  // Opt-out restores the full catalog.
  process.env.TACHYON_MCP_ALL_TOOLS = '1';
  await handle({id:2,method:'tools/list'});
  assert.ok(messages.at(-1).result.tools.some(entry => entry.name === 'video_frames'));
  delete process.env.TACHYON_MCP_ALL_TOOLS;

  // tool_info search returns full schema and help for matching tools.
  await handle({id:3,method:'tools/call',params:{name:'tool_info',arguments:{query:'video frames'}}});
  const searched = JSON.parse(messages.at(-1).result.content[0].text);
  assert.equal(searched.total_matches, 1);
  assert.equal(searched.tools[0].name, 'video_frames');
  assert.ok(searched.tools[0].inputSchema.properties.times);
  assert.ok(searched.tools[0].help);

  // tool_call routes deferred tools, aliased tools, and local connection_status cleanly.
  await handle({id:4,method:'tools/call',params:{name:'tool_call',arguments:{name:'video_frames',arguments:{tab:7,times:[1,5]}}}});
  assert.equal(messages.at(-1).result.isError, undefined);
  await handle({id:5,method:'tools/call',params:{name:'tool_call',arguments:{name:'close_page',arguments:{tab:7}}}});
  assert.equal(messages.at(-1).result.isError, undefined);
  await handle({id:6,method:'tools/call',params:{name:'tool_call',arguments:{name:'connection_status'}}});
  assert.equal(JSON.parse(messages.at(-1).result.content[0].text).state, 'connected');
  assert.deepEqual(calls.map(c => [c.name, c.arguments]), [
    ['video_frames', {tab:7,times:[1,5]}],
    ['close_page', {tab_id:7}],
  ]);

  // Direct calls to deferred tools stay allowed.
  await handle({id:7,method:'tools/call',params:{name:'read',arguments:{tab:7}}});
  assert.equal(calls.at(-1).name, 'read');

  // Recursive or malformed tool_call fails cleanly without touching the browser.
  const sentBefore = calls.length;
  for (const args of [{name:'tool_call'}, {name:'tool_info'}, {name:''}, {name:'read',arguments:['bad']}]) {
    await handle({id:8,method:'tools/call',params:{name:'tool_call',arguments:args}});
    assert.equal(messages.at(-1).result.isError, true);
  }
  assert.equal(calls.length, sentBefore);
});

test('tool_info query caps oversized schema results at 8000 bytes and flags truncation', async t => {
  const bigDesc = 'x'.repeat(2500);
  const rawTools = Array.from({length:8}, (_, i) => ({
    name:`alpha_${i}`,
    description:'match keyword',
    inputSchema:{type:'object',properties:{payload:{type:'string',description:bigDesc}}}
  }));
  const fake = await fakeTachyon(t, request =>
    request.method === 'tools/list' ? {tools:rawTools} : {content:[{type:'text',text:'{}'}]},
    {running:()=>true}
  );
  const {handle,messages} = fake;
  await handle({id:1,method:'tools/call',params:{name:'tool_info',arguments:{query:'match'}}});
  const body = messages.at(-1).result.content[0].text;
  const parsed = JSON.parse(body);
  assert.equal(parsed.total_matches, 8);
  assert.equal(parsed.truncated, true);
  assert.ok(Buffer.byteLength(body, 'utf8') <= 8500);
  assert.ok(parsed.tools.some(entry => entry.inputSchema));
  assert.ok(parsed.tools.some(entry => !entry.inputSchema));
});
