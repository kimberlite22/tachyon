// Stateless MCP transport. The browser owns tab IDs, cleanup and tool execution.
// Resolve the endpoint on each call so a browser restart also rotates its token.
import { createHash, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import { createInterface } from 'node:readline';

export function identity(env, name) {
  const thread = env.TACHYON_SESSION || env.T3CODE_THREAD_ID || env.CODEX_THREAD_ID ||
    env.CLAUDE_CODE_SESSION_ID || env.GEMINI_SESSION_ID || env.OPENCODE_SESSION_ID || randomUUID();
  return {
    'tachyon/session': createHash('sha256').update(thread).digest('hex').slice(0, 24),
    'tachyon/agent': env.TACHYON_AGENT || name || 'Agent'
  };
}

// Older integrations can still use the full Chrome DevTools server by selecting
// TACHYON_MCP=devtools. Keep the two common lifecycle calls for existing instructions.
const aliases = { new_page: 'open', close_all_pages: 'cleanup', list_pages: 'tabs' };
const legacy = new Set(['new_tab', 'close_agent_tabs', 'list_tabs', 'get_page_text',
  'get_page_html', 'execute_js', 'screenshot', 'navigate']);
const usesId = new Set(['close_tab','activate_tab','go_back','go_forward','reload']);

export function catalog(tools) {
  const result = tools.filter(tool => !legacy.has(tool.name));
  for (const {name,inputSchema} of result) {
    if (usesId.has(name)) {
      inputSchema.properties = {tab:{type:'integer',description:'Tab ID from open or tabs'}};
      inputSchema.required = ['tab'];
    }
    if (inputSchema.properties.session) {
      inputSchema.properties.session.description =
        'Usually omit. Supply a previous session ID from tabs to resume after reconnecting.';
    }
  }
  for (const [name,native] of Object.entries(aliases)) {
    const tool = structuredClone(result.find(t => t.name === native));
    if (!tool) continue;
    tool.name = name;
    if (name === 'new_page') {
      delete tool.inputSchema.properties.activate;
      tool.inputSchema.properties.background = {type:'boolean',default:true};
    }
    result.push(tool);
  }
  return result;
}

export function translate(message, who) {
  if (message.method !== 'tools/call') return message;
  const {name,arguments: args = {}} = message.params;
  const command = Object.hasOwn(aliases,name) ? aliases[name] : name;
  const parameters = {...args};
  if (name === 'new_page') {
    parameters.activate = args.background === false;
    delete parameters.background;
  }
  if (usesId.has(name)) {
    if (!Number.isSafeInteger(args.tab)) throw Error('Provide the tab ID');
    parameters.tab_id = args.tab;
    delete parameters.tab;
  }
  const meta = {...who};
  if (args.session) meta['tachyon/session'] = args.session;
  return {...message,params:{name:command,arguments:parameters,_meta:meta}};
}

export async function nativeServer(readEndpoint, cache) {
  let who = identity(process.env);
  const output = message => process.stdout.write(JSON.stringify(message)+'\n');
  async function handle(message) {
    if (message.id === undefined) return;
    if (message.method === 'initialize') {
      who['tachyon/agent'] = process.env.TACHYON_AGENT || message.params?.clientInfo?.name || 'Agent';
    }
    const endpoint = readEndpoint();
    if (!endpoint) {
      // Only negotiation and tool discovery work offline. A later call will
      // automatically read the new authenticated URL after a launch.
      if (message.method === 'initialize') return output({jsonrpc:'2.0',id:message.id,result:{
        protocolVersion:message.params.protocolVersion, capabilities:{tools:{}},
        serverInfo:{name:'tachyon',version:'offline'}
      }});
      if (message.method === 'tools/list') return output({jsonrpc:'2.0',id:message.id,
        result:{tools:catalog(JSON.parse(fs.readFileSync(cache,'utf8')))}});
      if (message.method === 'ping') return output({jsonrpc:'2.0',id:message.id,result:{}});
      throw Error('Tachyon is closed. Open it to reconnect.');
    }
    const response = await fetch(endpoint.origin + '/mcp/' + endpoint.token, {
      method:'POST', headers:{'content-type':'application/json'},
      body:JSON.stringify(translate(message,who)),signal:AbortSignal.timeout(125000),
      redirect:'error'
    });
    if (!response.ok) throw Error('Tachyon MCP returned HTTP ' + response.status);
    const reply = await response.json();
    if (message.method === 'tools/list' && reply.result?.tools) {
      // Only a live tools/list should pay for discovery. Cache no request data.
      const schema = JSON.stringify(reply.result.tools);
      const temp = cache + '.' + process.pid;
      try {
        if (!fs.existsSync(cache) || fs.readFileSync(cache, 'utf8') !== schema) {
          fs.writeFileSync(temp, schema, {flag:'wx'});
          fs.renameSync(temp, cache);
        }
      } catch (error) {
        process.stderr.write('Could not cache Tachyon tools: ' + error.message + '\n');
      }
      reply.result.tools = catalog(reply.result.tools);
    }
    output(reply);
  }
  // Independent requests can run in parallel. Each perform call stays ordered in Tachyon.
  for await (const line of createInterface({input:process.stdin,crlfDelay:Infinity})) {
    if (!line.trim()) continue;
    let message;
    try { message=JSON.parse(line); }
    catch { output({jsonrpc:'2.0',id:null,error:{code:-32700,message:'Invalid JSON'}}); continue; }
    handle(message).catch(error => {
      const failure = message.method === 'tools/call'
        ? {result:{isError:true,content:[{type:'text',text:error.message}]}}
        : {error:{code:-32603,message:error.message}};
      output({jsonrpc:'2.0',id:message.id,...failure});
    });
  }
}
