// The browser owns tab IDs, cleanup and tool execution.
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
const toolInfo = {
  name:'tool_info',
  description:'List current Tachyon tools or give a name to see its exact arguments after a browser update.',
  inputSchema:{type:'object',properties:{name:{type:'string'}},additionalProperties:false},
  annotations:{readOnlyHint:true}
};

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
  result.push(toolInfo);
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

// A restart replaces mcp-url.txt atomically. Watching the directory survives
// replacement and avoids an idle timer or periodic connections to the browser.
export function watchEndpoint(directory, readEndpoint, initial, changed) {
  let previous = initial;
  function refresh() {
    const current = readEndpoint();
    // Closing the browser does not invalidate the offline schema.
    if (!current || sameEndpoint(previous,current)) return;
    previous = current;
    changed();
  }
  const warn = e => process.stderr.write('Tachyon tool refresh unavailable: ' + e.message + '\n');
  try {
    if (!fs.existsSync(directory)) fs.mkdirSync(directory,{recursive:true});
    const watcher = fs.watch(directory, {persistent:false}, (_, name) => {
      if (!name || name.toLowerCase() === 'mcp-url.txt') refresh();
    });
    watcher.on('error', warn);
    refresh(); // Also cover a restart during initial negotiation.
    return watcher;
  } catch (e) {
    warn(e);
    return null;
  }
}

const sameEndpoint = (a,b) => a?.origin === b?.origin && a?.token === b?.token;

async function post(endpoint, message, timeout = 125000) {
  const response = await fetch(endpoint.origin + '/mcp/' + endpoint.token, {
    method:'POST', headers:{'content-type':'application/json'},
    body:JSON.stringify(message), signal:AbortSignal.timeout(timeout), redirect:'error'
  });
  if (!response.ok) throw Error('Tachyon MCP returned HTTP ' + response.status);
  return response.json();
}

// Keep only signatures for this client. The shared disk cache may have
// already been replaced by another agent when this one next calls a tool.
function signatures(tools) {
  return new Map(tools.map(tool => [tool.name,{
    hash:createHash('sha256').update(JSON.stringify(tool)).digest('hex'),
    args:Object.keys(tool.inputSchema.properties)
  }]));
}

function changes(previous, current) {
  const added = [], changed = [], removed = [];
  for (const [name, now] of current) {
    const old = previous.get(name);
    if (!old) added.push(name);
    else if (old.hash !== now.hash) {
      const extra = now.args.filter(arg => !old.args.includes(arg));
      changed.push(extra.length ? name + '(+' + extra.join(',+') + ')' : name);
    }
  }
  for (const name of previous.keys()) if (!current.has(name)) removed.push(name);
  if (added.length || changed.length || removed.length) {
    return {added,changed,removed,hint:'Use tool_info with a tool name for its current arguments.'};
  }
}

// Preserve the position of image, audio and step results. Most calls already
// have a JSON status block, but some legacy replies only contain plain text.
function reportChanges(content, notice) {
  const first = content[0];
  if (first?.type === 'text' && first.text.startsWith('{')) {
    try {
      first.text = JSON.stringify({...JSON.parse(first.text),tool_changes:notice});
      return;
    } catch { /* Plain text starting with a brace. */ }
  }
  content.push({type:'text',text:JSON.stringify({tool_changes:notice})});
}

export function nativeHandler(readEndpoint, cache, output, clientName) {
  const who = identity(process.env, clientName);
  let last, pending, notice;

  async function discover(endpoint) {
    let tools;
    if (endpoint) {
      const reply = await post(endpoint,{jsonrpc:'2.0',id:1,method:'tools/list'},5000);
      tools = reply.result?.tools;
      if (!Array.isArray(tools)) throw Error('Tachyon did not return a tool list');
      // An old browser's slow response must not overwrite a newer catalog.
      if (!sameEndpoint(endpoint,readEndpoint())) throw Error('Tachyon restarted during discovery');
      const schema = JSON.stringify(tools);
      const temp = cache + '.' + process.pid;
      try {
        if (!fs.existsSync(cache) || fs.readFileSync(cache, 'utf8') !== schema) {
          fs.writeFileSync(temp, schema, {flag:'wx'});
          fs.renameSync(temp, cache);
        }
      } catch (error) {
        process.stderr.write('Could not cache Tachyon tools: ' + error.message + '\n');
      }
    } else {
      tools = fs.existsSync(cache) ? JSON.parse(fs.readFileSync(cache,'utf8')) : [];
    }
    const result = catalog(tools);
    const current = signatures(result);
    if (last) notice = changes(last.signatures,current) ?? notice;
    last = {endpoint, signatures:current};
    return result;
  }

  function list(endpoint) {
    if (pending && sameEndpoint(pending.endpoint,endpoint)) return pending.promise;
    const promise = discover(endpoint).finally(() => {
      if (pending?.promise === promise) pending = undefined;
    });
    pending = {endpoint,promise};
    return promise;
  }

  async function handle(message) {
    if (message.id === undefined) return;
    if (message.method === 'initialize') {
      who['tachyon/agent'] = process.env.TACHYON_AGENT || message.params?.clientInfo?.name || 'Agent';
    }
    const endpoint = readEndpoint();
    const respond = result => output({jsonrpc:'2.0',id:message.id,result});
    if (message.method === 'tools/list') return respond({tools:await list(endpoint)});
    const call = message.method === 'tools/call';
    if (call && message.params?.name === toolInfo.name) {
      const tools = await list(endpoint);
      const name = message.params.arguments?.name;
      const tool = tools.find(t => t.name === name);
      const info = name === undefined ? {tools:tools.map(t => t.name)} :
        tool ? {tool} : {error:'Unknown tool',tools:tools.map(t => t.name)};
      return respond({isError:!!info.error,content:[{type:'text',
        text:JSON.stringify({source:endpoint?'live':'offline',...info})}]});
    }
    if (!endpoint) {
      // Only negotiation and tool discovery work offline. A later call will
      // automatically read the new authenticated URL after a launch.
      if (message.method === 'initialize') return output({jsonrpc:'2.0',id:message.id,result:{
        protocolVersion:message.params?.protocolVersion ?? '2025-06-18', capabilities:{tools:{listChanged:true}},
        serverInfo:{name:'tachyon',version:'offline'}
      }});
      if (message.method === 'ping') return output({jsonrpc:'2.0',id:message.id,result:{}});
      throw Error('Tachyon MCP is unavailable. Open Tachyon if needed. If it is already running, check that its agent server is enabled and started successfully.');
    }
    // Some clients keep the initial declarations even after list_changed.
    // Refresh on first use after rotation, never poll or replay an action.
    if (call && last && !sameEndpoint(last.endpoint,endpoint)) {
      try { await list(endpoint); }
      catch (error) { process.stderr.write('Tachyon tool refresh failed: ' + error.message + '\n'); }
    }
    const reply = await post(endpoint,translate(message,who));
    if (message.method === 'initialize' && reply.result?.capabilities?.tools) {
      reply.result.capabilities.tools.listChanged = true;
    }
    if (call && notice && sameEndpoint(last.endpoint,endpoint) && Array.isArray(reply.result?.content)) {
      reportChanges(reply.result.content,notice);
      notice = undefined;
    }
    output(reply);
  }
  return message => handle(message).catch(error => {
    const failure = message.method === 'tools/call'
      ? {result:{isError:true,content:[{type:'text',text:error.message}]}}
      : {error:{code:-32603,message:error.message}};
    output({jsonrpc:'2.0',id:message.id,...failure});
  });
}

export const toolsChanged = {jsonrpc:'2.0',method:'notifications/tools/list_changed'};

export async function nativeServer(readEndpoint, cache, directory, initial) {
  const output = message => process.stdout.write(JSON.stringify(message)+'\n');
  const handle = nativeHandler(readEndpoint, cache, output);
  let watcher;
  try {
    for await (const line of createInterface({input:process.stdin,crlfDelay:Infinity})) {
      if (!line.trim()) continue;
      let message;
      try { message=JSON.parse(line); }
      catch { output({jsonrpc:'2.0',id:null,error:{code:-32700,message:'Invalid JSON'}}); continue; }
      // Start after negotiation. Some clients omit notifications/initialized.
      if (message.method === 'tools/list' && !watcher) {
        watcher = watchEndpoint(directory,readEndpoint,initial,()=>output(toolsChanged));
      }
      // Independent requests run in parallel. Each perform stays ordered in Tachyon.
      void handle(message);
    }
  } finally { watcher?.close(); }
}
