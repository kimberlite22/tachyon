import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { callTimeout, catalog, classifyTransportError, connection, nativeHandler, parseTasklistRunning, translate } from './tachyon-stdio.mjs';

test('parseTasklistRunning ignores exited zero-memory zombie rows and detects live tachyon.exe', () => {
  assert.equal(parseTasklistRunning('INFO: No tasks are running which match the specified criteria.'), false);
  assert.equal(parseTasklistRunning('"tachyon.exe","1234","Console","1","0 K"\r\n'), false);
  assert.equal(parseTasklistRunning('"tachyon.exe","1234","Console","1","0 K"\r\n"tachyon.exe","5678","Console","1","84,120 K"\r\n'), true);
});

test('classifyTransportError distinguishes resets, refusals and timeouts from generic failures', () => {
  const reset = classifyTransportError(Object.assign(new Error('fetch failed'), {cause:{code:'ECONNRESET'}}));
  assert.equal(reset.state, 'connection_reset');
  assert.equal(reset.code, 'ECONNRESET');
  assert.match(reset.recovery, /restarting|new port/);
  const refused = classifyTransportError(Object.assign(new Error('fetch failed'), {cause:{code:'ECONNREFUSED'}}));
  assert.equal(refused.state, 'connection_refused');
  assert.match(refused.recovery, /stale/);
  const timedOut = classifyTransportError(Object.assign(new Error('aborted'), {name:'TimeoutError'}));
  assert.equal(timedOut.state, 'timeout');
  const generic = classifyTransportError(new Error('Tachyon MCP returned HTTP 503'));
  assert.equal(generic.state, 'unreachable');
});

test('a fresh session that never used the previous browser gets no stale browser_restart notice', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-fresh-restart-'));
  const messages = [];
  const server = createServer(async (req,res) => {
    let input = '';
    for await (const chunk of req) input += chunk;
    const request = JSON.parse(input);
    const result = request.method === 'tools/list'
      ? {tools:[tool('open')], _meta:{'tachyon/version':'0.1.0.400','tachyon/commit':'a'.repeat(40),'tachyon/cef':'158.1.1','tachyon/catalogHash':'deadbeef01234567','tachyon/catalogCount':48}}
      : {content:[{type:'text',text:'{"tab":1}'}]};
    res.end(JSON.stringify({id:request.id,result}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  let endpoint = {origin:'http://127.0.0.1:'+server.address().port,token:'first'};
  const output = message=>messages.push(message);
  const link = connection(dir,()=>endpoint,endpoint,output);
  const handle = nativeHandler(link,path.join(dir,'cache'),output,undefined,()=>true);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
  // Session initializes and lists tools, then Tachyon restarts before its first tab call.
  await handle({id:1,method:'tools/list'});
  endpoint = {...endpoint,token:'second'};
  await handle({id:2,method:'tools/call',params:{name:'new_page',arguments:{url:'https://example.com'}}});
  const firstOpen = JSON.parse(messages.at(-1).result.content[0].text);
  assert.equal(firstOpen.browser_restart, undefined);
  // After this session has used the browser, a subsequent restart IS reported.
  endpoint = {...endpoint,token:'third'};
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

test('long waits extend only the relevant calls and keep the original page timeout', () => {
  const request = (name,args) => ({method:'tools/call',params:{name,arguments:args}});
  assert.equal(callTimeout(request('request_approval',{timeout_seconds:180})),305000);
  const open = translate(request('new_page',{timeout:1400,queue_timeout_ms:180000}),{});
  assert.equal(open.params.arguments.timeout,1400);
  assert.equal(callTimeout(open),305000);
  assert.equal(callTimeout(request('open',{queue_timeout_ms:0})),125000);
  assert.equal(callTimeout(request('watch',{seconds:240})),365000);
  assert.equal(callTimeout(request('listen',{seconds:120})),245000);
  assert.equal(callTimeout(request('read',{timeout_seconds:180})),125000);
});

const bridge = fileURLToPath(new URL('./tachyon-mcp-bridge.mjs', import.meta.url));
const tool = name => ({ name, inputSchema: { type:'object', properties:{} } });

test('only consolidate site clearing when guardrails supports it',()=>{
  const set=[tool('guardrails'),tool('clear_site_block')];
  assert.ok(catalog(set).some(t=>t.name==='clear_site_block'));
  set[0].inputSchema.properties.clear_site={type:'string'};
  assert.ok(!catalog(set).some(t=>t.name==='clear_site_block'));
  assert.equal(translate({method:'tools/call',params:{name:'clear_site_block',arguments:{host:'test'}}},{}).params.name,'clear_site_block');
});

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
  const closer = tool('close_tab');
  closer.inputSchema.properties.session = {type:'string'};
  assert.ok(catalog([stale,closer]).every(t=>!t.inputSchema.properties.session));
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
  assert.deepEqual(listed,['new_page','list_pages','cleanup','close_page','perform','tool_info','connection_status']);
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
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-close-'));
  let tools = ['tabs','cleanup','close_tab'];
  const calls = [], messages = [];
  const server = createServer(async (req,res) => {
    let input = '';
    for await (const chunk of req) input += chunk;
    const request = JSON.parse(input);
    if (request.method === 'tools/call') calls.push(request.params);
    const result = request.method === 'tools/list' ? {tools:tools.map(tool)} :
      {content:[{type:'text',text:'{"closed":3}'}]};
    res.end(JSON.stringify({id:request.id,result}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  let endpoint = {origin:'http://127.0.0.1:'+server.address().port,token:'old-browser'};
  const output = message=>messages.push(message);
  const link = connection(dir,()=>endpoint,endpoint,output);
  const handle = nativeHandler(link,path.join(dir,'cache'),output,undefined,()=>true);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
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
    assert.match(refused.content[0].text,/^Update Tachyon/);
  }
  const old = await listed();
  assert.ok(!old.includes('close_page') && !old.includes('close_tab') && old.includes('cleanup'));
  assert.ok((await close('close_tab')).isError);
  assert.deepEqual(calls,[]);

  tools = ['open','tabs','cleanup','close_page','close_tab','plugins','canvas'];
  endpoint = {...endpoint,token:'current-browser'};
  const current = await listed();
  assert.ok(current.includes('close_page') && !current.includes('close_tab'));
  assert.ok(!current.includes('canvas'));
  for (const [name,marker] of [['plugins','plugin.toml'],['canvas','data-canvas-id'],['list_pages','cdp_target']]) {
    await handle({id:3,method:'tools/call',params:{name:'tool_info',arguments:{name}}});
    const info = JSON.parse(messages.at(-1).result.content[0].text);
    assert.ok(info.help.includes(marker));
  }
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
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-restored-'));
  let notice = null, plain = false;
  const messages = [];
  const server = createServer(async (req,res) => {
    let input = '';
    for await (const chunk of req) input += chunk;
    const request = JSON.parse(input);
    const status = notice ? {tab:7,browser_restarted:notice} : {tab:7};
    const content = plain ? [{type:'text',text:'page'},{type:'text',text:JSON.stringify({browser_restarted:notice})}] :
      [{type:'text',text:JSON.stringify(status)}];
    const result = request.method === 'tools/list' ? {tools:[tool('read')]} : {content};
    res.end(JSON.stringify({id:request.id,result}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  let endpoint = {origin:'http://127.0.0.1:'+server.address().port,token:'first'};
  const output = message=>messages.push(message);
  const link = connection(dir,()=>endpoint,endpoint,output);
  const handle = nativeHandler(link,path.join(dir,'cache'),output,undefined,()=>true);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
  const read = async () => {
    await handle({id:1,method:'tools/call',params:{name:'read',arguments:{tab:7}}});
    return messages.at(-1).result.content;
  };
  assert.equal(JSON.parse((await read())[0].text).browser_restart,undefined);
  endpoint = {...endpoint,token:'second'};
  notice = {message:'Tachyon restarted just now.',tabs:[{previous_tab:3,tab:7}]};
  const named = JSON.parse((await read())[0].text);
  assert.deepEqual(named.browser_restarted,notice);
  assert.equal(named.browser_restart,undefined,'one notice, not two');
  notice = null;
  assert.equal(JSON.parse((await read())[0].text).browser_restart,undefined,'the restart was told');
  // The notice can follow plain page text in a block of its own.
  endpoint = {...endpoint,token:'third'};
  notice = {message:'Tachyon restarted just now.',tabs:[]};
  plain = true;
  const blocks = await read();
  assert.equal(blocks.length,2);
  assert.ok(blocks.every(block => !block.text.includes('"browser_restart"')));
  // An agent with no tabs that came back still hears it from its bridge.
  notice = null;
  plain = false;
  endpoint = {...endpoint,token:'fourth'};
  assert.match(JSON.parse((await read())[0].text).browser_restart,/Tachyon restarted/);
});

test('connection diagnostics handle absent, stale and rotated endpoints without replaying calls', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-status-'));
  let endpoint = null, reachable = false, running = true;
  let checksProof = false;
  const messages = [], actions = [];
  const server = createServer(async (req,res) => {
    if (!reachable) return res.writeHead(503).end();
    let input = '';
    for await (const chunk of req) input += chunk;
    const request = JSON.parse(input);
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
    res.end(JSON.stringify({id:request.id,result}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const output = message=>messages.push(message);
  const link = connection(dir,()=>endpoint,endpoint,output);
  const handle = nativeHandler(link,path.join(dir,'cache'),output,undefined,()=>running);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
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
  assert.match(missing.message,/is running/);
  running = false;
  assert.equal((await call()).process_running,false);
  endpoint = {origin:'http://127.0.0.1:'+server.address().port,token:'test-token'};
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
  endpoint = null;
  assert.equal((await call()).last_success,empty.connection.last_success);
  endpoint = {origin:'http://127.0.0.1:'+server.address().port,token:'test-token2'};
  const second = await call('tabs');
  assert.equal(second.connection.generation,2);
  assert.equal(second.connection.isolation,'unavailable, update Tachyon');
  assert.equal((await call('tabs')).connection.isolation,undefined);
  // Agents that never call tabs still learn once per browser that isolation is off.
  endpoint = {...endpoint,token:'test-token2b'};
  assert.equal((await call('cleanup')).isolation,'unavailable, update Tachyon');
  assert.equal((await call('cleanup')).isolation,undefined);
  checksProof = true;
  endpoint = {...endpoint,token:'test-token3'};
  await handle({id:4,method:'tools/call',params:{name:'tabs',arguments:{}}});
  const refused = messages.at(-1).result;
  assert.ok(refused.isError);
  assert.match(refused.content[0].text,/outdated/);
  const failure = JSON.parse(refused.content[1].text);
  assert.equal(failure.connection.state,'session_error');
  assert.equal(failure.browser_restart,undefined);
  assert.match((await call()).message,/restart this session's browser MCP server/);
  fs.writeFileSync(path.join(dir,'mcp-session.key'),Buffer.alloc(32,7));
  endpoint = {...endpoint,token:'test-token4'};
  const recovered = await call();
  assert.equal(recovered.state,'connected');
  assert.equal(recovered.isolation,undefined);
  assert.equal((await call('tabs')).connection.isolation,undefined);
  assert.deepEqual(actions,['tabs','tabs','tabs','cleanup','cleanup','tabs','tabs']);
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
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-ink-'));
  const messages = [], reads = [], writes = [];
  let release, ready, notify;
  const waiting = new Promise(resolve=>ready=resolve);
  const notified = new Promise(resolve=>notify=resolve);
  const server = createServer(async (req,res)=>{
    let body = '';
    for await (const chunk of req) body+=chunk;
    const {id,params} = JSON.parse(body);
    const args = params.arguments;
    const send = state => res.end(JSON.stringify({id,jsonrpc:'2.0',
      result:{content:[{type:'text',text:JSON.stringify(state)}]}}));
    if (args.wait_ms) {
      reads.push(params);
      release = () => send({tab:5,cursor:4,events:[{name:'pick',value:'private value'}]});
      ready();
    } else {
      writes.push(params);
      send(params.name==='canvas' ? {tab:5,viewport:[800,600],cursor:3} : {tab:9});
    }
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const endpoint = {origin:'http://127.0.0.1:'+server.address().port,token:'one'};
  const output = message=>{ messages.push(message); if (message.method) notify(message); };
  const link = connection(dir,()=>endpoint,endpoint,output);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
  const handle = nativeHandler(link,path.join(dir,'cache'),output);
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

test('successive canvas selections reach only the originating session, even with no log output',
  {timeout:10000}, async t=>{
  const dir=fs.mkdtempSync(path.join(os.tmpdir(),'tachyon-selection-'));
  const messages=[], waits=[];
  let finish;
  const received=new Promise(resolve=>finish=resolve);
  const server=createServer(async (req,res)=>{
    let body='';
    for await (const chunk of req) body+=chunk;
    const {params,id}=JSON.parse(body);
    const args=params.arguments;
    assert.equal(args.follow,undefined);
    let state={tab:7};
    if (params.name==='canvas') {
      state={tab:7,viewport:[720,400],cursor:0,health:{ready:true},revision:3};
      if (args.wait_ms) {
        waits.push(args.after);
        if (waits.length===3) {
          finish();
          return res.end(JSON.stringify({id,result:{isError:true}}));
        }
        const cursor=args.after+1;
        state={...state,cursor,selection:{revision:3,target:{id:'draft'+cursor}},
          events:[{id:cursor,name:'selection',revision:3}]};
      }
    }
    res.end(JSON.stringify({id,result:{content:[{type:'text',text:JSON.stringify(state)}]}}));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const endpoint={origin:'http://127.0.0.1:'+server.address().port,token:'one'};
  const output=m=>messages.push(m);
  const link=connection(dir,()=>endpoint,endpoint,output);
  t.after(()=>{
    link.close();
    server.closeAllConnections();
    server.close();
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
  });
  const handle=nativeHandler(link,path.join(dir,'cache'),output);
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
        assert.match(event.params.data,/Tachyon restarted.*tabs.*snapshot/);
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
      assert.match(opened.content[0].text,/tab_id=12/);
      assert.equal(legacyOwner['tachyon/agent'],'Sample');
      assert.match(legacyOwner['tachyon/sessionProof'],/^[A-Za-z0-9+/]{43}=$/);
      const closed = await request('tools/call',{name:'close_all_pages',arguments:{},_meta:spoof});
      assert.match(closed.content[0].text,/Closed 1 Tachyon tab/);
      assert.deepEqual(sessions.pop(),legacyOwner);
    }
    if (mode === 'offline') {
      const missing = await request('tools/call',{name:'tabs',arguments:{}});
      assert.equal(missing.isError,true);
      assert.match(missing.content[0].text,/Tachyon MCP is unavailable/);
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
    assert.match(status.browser_restart,/Tachyon restarted/);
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
    assert.match(same.browser_restart,/Tachyon restarted/);
    assert.equal(same.tool_changes,undefined);
    assert.equal(sessions.length,5);
    assert.equal(sessions.at(-1)['tachyon/session'],sessions[0]['tachyon/session']);
    assert.deepEqual(sessions.at(-2),sessions.at(-3));
    const lost = await request('tools/call',{name:'interrupted'});
    assert.equal(lost.isError,true);
    assert.match(lost.content[0].text,/outcome is unknown/);
    const cached=await request('tools/call',{name:'tool_info',arguments:{name:'read'}});
    assert.equal(JSON.parse(cached.content[0].text).source,'offline');
    assert.deepEqual(JSON.parse(cached.content[0].text).tool,detail.tool);
    await request('logging/setLevel',{level:'warning'});
    version='updated3';
    publish();
    await rotation(false);
    const resumed = await request('tools/call',{name:'tool_info'});
    assert.match(JSON.parse(resumed.content[0].text).browser_restart,/Tachyon restarted/);
    assert.equal((await read()).content[0].text,'{"tab":12}');
    assert.equal(sessions.length,7,'the interrupted action was never repeated');
    assert.equal(sessions.at(-1)['tachyon/session'],sessions[0]['tachyon/session']);
    assert.notEqual(sessions.at(-1)['tachyon/sessionProof'],sessions.at(-2)['tachyon/sessionProof']);
    assert.ok(!fs.readFileSync(file('mcp-tools.json'),'utf8').includes('/mcp/'));
    child.stdin.end();
    assert.equal((await lines.next()).done,true);
  });
}
