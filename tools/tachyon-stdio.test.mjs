import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const bridge = fileURLToPath(new URL('./tachyon-mcp-bridge.mjs', import.meta.url));
const tool = name => ({ name, inputSchema: { type:'object', properties:{} } });

for (const mode of ['native', 'offline', 'legacy']) {
  test('refresh from ' + mode + ' without restarting the client', { timeout:20000 }, async t => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tachyon-refresh-'));
    const file = name => path.join(dir,name);
    const sessions = [];
    let version = mode;
    const endpoint = createServer(async (req,res) => {
      res.setHeader('content-type','application/json');
      if (req.url === '/health') return res.end(JSON.stringify({
        browser:'tachyon',agent_mcp:version === 'legacy' ? 0 : 1
      }));
      let body = '';
      for await (const chunk of req) body += chunk;
      const msg = JSON.parse(body);
      if (req.url !== '/mcp/' + version) return res.writeHead(404).end();
      const result = msg.method === 'initialize' ? {capabilities:{tools:{}}} :
        msg.method === 'tools/list' ? {tools:[tool(version)]} : {content:[]};
      if (msg.method === 'tools/call') sessions.push(msg.params._meta);
      res.end(JSON.stringify({jsonrpc:'2.0',id:msg.id,result}));
    });
    await new Promise(resolve=>endpoint.listen(0,'127.0.0.1',resolve));
    function publish() {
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
    assert.equal((await request('tools/list')).tools[0].name,mode);
    if (mode === 'offline') {
      const missing = await request('tools/call',{name:'tabs',arguments:{}});
      assert.equal(missing.isError,true);
      assert.match(missing.content[0].text,/Tachyon MCP is unavailable/);
    }
    for(const name of ['version2','version3']) {
      // First launch from the offline catalog has no old endpoint. Also
      // exercise atomic replacement without an intervening delete.
      if(version!=='offline' && name==='version2') fs.unlinkSync(file('mcp-url.txt'));
      version=name;
      publish();
      assert.deepEqual(await next(),{jsonrpc:'2.0',method:'notifications/tools/list_changed'});
      assert.equal((await request('tools/list')).tools[0].name,name);
      await request('tools/call',{name,arguments:{}});
    }
    assert.equal(sessions.length,2);
    assert.equal(sessions[0]['tachyon/agent'],'Sample');
    assert.deepEqual(sessions[0],sessions[1]);
    assert.ok(!fs.readFileSync(file('mcp-tools.json'),'utf8').includes('/mcp/'));
    child.stdin.end();
    assert.equal((await lines.next()).done,true);
  });
}
