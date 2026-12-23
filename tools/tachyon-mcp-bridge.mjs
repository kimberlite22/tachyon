// MCP stdio launcher for Tachyon: bridges chrome-devtools-mcp to Tachyon's native CEF CDP
// port while routing new_page and close_all_pages through Tachyon's local HTTP API so every
// agent-opened tab appears visibly in the background. Each bridge is one agent session: its tabs
// share one purple tab group in Tachyon, named by the label the agent gives new_page.
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { connection, identity, nativeHandler, nativeServer } from './tachyon-stdio.mjs';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const defaultData = process.platform === 'win32'
  ? path.join(process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local'), 'Tachyon')
  : process.platform === 'darwin'
    ? path.join(os.homedir(), 'Library', 'Application Support', 'Tachyon')
    : path.join(process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local', 'share'), 'tachyon');
const TACHYON_DATA = process.env.TACHYON_DATA || defaultData;
const TACHYON_EXE = process.env.TACHYON_EXE || (process.platform === 'win32'
  ? path.join(TACHYON_DATA, 'bin', 'tachyon.exe')
  : process.platform === 'darwin' ? '/Applications/Tachyon.app/Contents/MacOS/Tachyon' : 'tachyon');
const MCP_BIN =
  process.env.CHROME_DEVTOOLS_MCP ||
  path.join(process.env.APPDATA || '', 'npm', 'node_modules', 'chrome-devtools-mcp', 'out', 'Default', 'gen', 'src', 'bin', 'chrome-devtools-mcp.js');

const CLOSE_TOOL = {
  name: 'close_all_pages',
  description: "Close tabs opened by this bridge. Tabs the user interacted with stay open unless force=true.",
  inputSchema: { type: 'object', properties: {
    force: { type: 'boolean', default: false, description: 'Also close tabs the user interacted with or kept. Unsaved changes may be lost.' },
  }, additionalProperties: false },
  annotations: { readOnlyHint: false, destructiveHint: true },
};

/** Tachyon tab ids this bridge opened with new_page. */
const ownTabs = new Set();
// This session's tab group, and the label the user sees on it.
const GROUP = randomUUID();
let groupLabel = '';
const LABEL = {
  type: 'string',
  description:
    'One or two words saying what you are working on, such as "Site deploy" or "Price check". ' +
    'Tachyon shows it on your tab group so the user can tell which agent the tabs belong to. Use the same label for all your pages.',
};

// Asks for the label on new_page, which this bridge answers itself.
function withLabel(tool) {
  if (tool?.name !== 'new_page') return;
  const schema = tool.inputSchema || { type: 'object' };
  schema.properties = { ...(schema.properties || {}), label: LABEL };
  schema.required = [...new Set([...(schema.required || []), 'label'])];
  tool.inputSchema = schema;
}

function warn(msg) {
  process.stderr.write(`[tachyon-mcp] ${msg}\n`);
}

function readTachyonEndpoint() {
  try {
    const raw = fs.readFileSync(path.join(TACHYON_DATA, 'mcp-url.txt'), 'utf8').trim();
    const u = new URL(raw);
    const m = u.pathname.match(/^\/mcp\/([^/]+)$/);
    if (!m) return null;
    return { origin: u.origin, token: m[1] };
  } catch {
    return null;
  }
}

function readCdpPort() {
  try {
    const txt = fs.readFileSync(path.join(TACHYON_DATA, 'cdp-port.txt'), 'utf8').trim();
    const port = Number(txt);
    if (port > 0 && port <= 65535) return port;
  } catch {}
  return 9222;
}

async function tachyonHealth(origin) {
  try {
    const r = await fetch(`${origin}/health`, { signal: AbortSignal.timeout(1000) });
    return r.ok && (await r.json()).browser === 'tachyon';
  } catch {
    return false;
  }
}

async function cdpReady(port) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/json/version`, { signal: AbortSignal.timeout(1000) });
    return r.ok;
  } catch {
    return false;
  }
}

// Asks the running desktop shell to start Tachyon, as if the user clicked it: unelevated, and outside
// the agent's process tree and app package. A child of the agent, even one started through
// explorer.exe, keeps the package of a host that runs its agents inside one (T3 Code does), so
// Windows showed Tachyon under the host's icon in the taskbar and Task Manager.
const DESKTOP_LAUNCH = "$ErrorActionPreference = 'Stop'; $hwnd = 0; " +
  '$desktop = (New-Object -ComObject Shell.Application).Windows().FindWindowSW(0, $null, 8, [ref]$hwnd, 1); ' +
  "$desktop.Document.Application.ShellExecute($env:TACHYON_LAUNCH_EXE, '', (Split-Path $env:TACHYON_LAUNCH_EXE), 'open', 1)";

function spawnTachyonDetached(file, args) {
  const browser = spawn(file, args, { windowsHide: true, detached: true, stdio: 'ignore' });
  browser.on('error', (err) => warn('Could not launch Tachyon: ' + err.message));
  browser.unref();
}

function launchTachyon() {
  if (process.platform !== 'win32') {
    spawnTachyonDetached(TACHYON_EXE, []);
    return;
  }
  const powershell = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
  const shell = spawn(powershell, ['-NoProfile', '-NonInteractive', '-Command', DESKTOP_LAUNCH], {
    windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
    env: { ...process.env, TACHYON_LAUNCH_EXE: TACHYON_EXE },
  });
  let stderr = '';
  let done = false;
  shell.stderr.on('data', (chunk) => { stderr += chunk; });
  const finish = (failure) => {
    if (done) return;
    done = true;
    if (!failure) return;
    // Without a desktop shell to ask (Explorer not running), start it the old way: still
    // unelevated, but it may count as part of the agent's host app.
    warn('Could not start Tachyon through the desktop shell (' + failure + '); starting it through explorer.exe.');
    spawnTachyonDetached('explorer.exe', [TACHYON_EXE]);
  };
  shell.on('error', (err) => finish(err.message));
  shell.on('close', (code) => finish(code === 0 ? null : (stderr.trim().split(/\r?\n/)[0] || 'exit code ' + code)));
}

async function ensureTachyon() {
  let ep = readTachyonEndpoint();
  if (!ep || !(await tachyonHealth(ep.origin))) {
    if (path.isAbsolute(TACHYON_EXE) && !fs.existsSync(TACHYON_EXE)) {
      throw new Error("Tachyon executable not found at " + TACHYON_EXE);
    }
    launchTachyon();
  }

  // An empty Tachyon window runs without Chromium. Ask the authenticated API
  // to start it before connecting, including when a different port was selected.
  const until = Date.now() + 20_000;
  while (Date.now() < until) {
    ep = readTachyonEndpoint();
    if (ep) {
      try {
        const response = await fetch(ep.origin + '/api/' + ep.token + '/cdp', {
          signal: AbortSignal.timeout(3000),
        });
        const { cdp_port: port } = await response.json();
        if (Number.isInteger(port) && port > 0 && await cdpReady(port)) {
          return { ...ep, cdpPort: port };
        }
      } catch { /* The process may still be starting. */ }
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  throw new Error('Timed out waiting for Tachyon MCP/CDP to become ready.');
}

async function openAgentTab(url, background, sign) {
  const ep = await ensureTachyon();
  const { origin, token, cdpPort } = ep;
  const r = await fetch(`${origin}/api/${token}/open`, {
    method: 'POST', redirect: 'error',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ url: url || 'about:blank', activate: background === false,
      group: GROUP, label: groupLabel, _meta: sign(ep) }),
    signal: AbortSignal.timeout(15_000),
  });
  const body = await r.json();
  if (!r.ok || body.error) {
    throw new Error(body.error || `status ${r.status}`);
  }
  if (body.tab_id != null) ownTabs.add(body.tab_id);
  // Wait briefly for CEF to expose the new page target over CDP.
  const until = Date.now() + 4000;
  while (Date.now() < until) {
    try {
      const lr = await fetch(`http://127.0.0.1:${cdpPort}/json/list`, { signal: AbortSignal.timeout(1000) });
      if (lr.ok) {
        const targets = await lr.json();
        const pages = targets.filter((t) => t.type === 'page');
        if (pages.some((p) => !url || p.url === url || p.url.startsWith(url.replace(/\/$/, '')))) {
          break;
        }
      }
    } catch {}
    await new Promise((res) => setTimeout(res, 100));
  }
  return body;
}

// Several agents can share Tachyon at once, so each bridge closes only the tabs it opened. It
// never starts Tachyon just to close tabs: if Tachyon is not running, they are already gone.
async function closeAgentTabs(sign, force) {
  const ep = readTachyonEndpoint();
  if (!ownTabs.size || !ep || !(await tachyonHealth(ep.origin))) {
    ownTabs.clear();
    return { content: [{ type: 'text', text: 'You had no open tabs in Tachyon.' }] };
  }
  let closed = 0;
  const kept = [];
  for (const tab_id of [...ownTabs]) {
    const r = await fetch(`${ep.origin}/mcp/${ep.token}`, {
      method: 'POST', redirect: 'error',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call',
        params: { name: 'close_tab', arguments: { tab_id, force }, _meta: sign(ep) } }),
      signal: AbortSignal.timeout(15_000),
    });
    const body = await r.json();
    if (!r.ok || body.error) {
      throw new Error(body.error?.message || `status ${r.status}`);
    }
    // Keep skipped IDs available for a retry with force=true.
    // Never report any other refusal as success.
    const text = body.result?.content?.[0]?.text ?? '';
    if (!body.result?.isError) closed += 1;
    else if (!force && text.startsWith('User tab kept open.')) {
      kept.push(tab_id);
      continue;
    }
    else if (!/^Tab \d+ not found\b/.test(text)) throw new Error(text || 'Could not close the tab');
    ownTabs.delete(tab_id);
  }
  const tabs = n => `${n} Tachyon tab${n === 1 ? '' : 's'}`;
  const text = kept.length ? "Closed " + tabs(closed) + ". User tabs kept open: " + kept.join(', ') + ". Retry with force=true to close them." :
    closed ? `Closed ${tabs(closed)}.` : 'Your tabs were already closed.';
  return { content: [{ type: 'text', text }] };
}

// Discovery must never open a window. A native install leaves a token-free
// catalog for agents that connect before the user launches the browser.
const endpoint = readTachyonEndpoint();
const cache = path.join(TACHYON_DATA, 'mcp-tools.json');
const automatic = process.env.TACHYON_MCP !== 'devtools';
async function healthOf(ep) {
  if (!ep) return null;
  return fetch(ep.origin + '/health', {
    signal: AbortSignal.timeout(1500), redirect: 'error'
  }).then(r => r.json()).catch(() => null);
}
const health = automatic && await healthOf(endpoint);
if (automatic && (health?.agent_mcp >= 1 ||
    (!health && (fs.existsSync(cache) || process.env.TACHYON_MCP === 'native' || !fs.existsSync(MCP_BIN))))) {
  await nativeServer(readTachyonEndpoint, cache, TACHYON_DATA, endpoint);
} else if (process.env.TACHYON_MCP === 'native') {
  throw Error('This Tachyon version does not expose native agent tools.');
} else {
  startLegacy();
}

function startLegacy() {
if (!fs.existsSync(MCP_BIN)) {
  warn(`chrome-devtools-mcp not found at ${MCP_BIN}`);
  process.exit(1);
}

let child = null;
let upgraded = null, usedLegacyEndpoint = null;
const caller = identity(process.env, 'Agent', TACHYON_DATA);
const {who, sign} = caller;
const link = automatic && connection(TACHYON_DATA,readTachyonEndpoint,endpoint,toClient);
const listIds = new Set();

function toClient(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

function lines(stream, onLine) {
  let buf = '';
  stream.setEncoding('utf8');
  stream.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i).replace(/\r$/, '');
      buf = buf.slice(i + 1);
      if (line.trim()) onLine(line);
    }
  });
}

let childPort;
let initialize;
let initialized;

// Initialize the protocol immediately, then switch to the actual debug port if
// a later browser launch selected a different one. Handshakes never start CEF.
function startChild(port) {
  const previous = child;
  childPort = port;
  const cdpUrl = 'http://127.0.0.1:' + port;
  child = spawn(process.execPath, [MCP_BIN, '--browserUrl', cdpUrl, '--no-usage-statistics', '--no-performance-crux'], {
    stdio: ['pipe', 'pipe', 'inherit'],
    windowsHide: true,
  });
  const server = child;
  let replay = previous && initialize;
  child.on('exit', (code) => {
    if (server === child) process.exit(code ?? 0);
  });
  child.on('error', (e) => {
    warn(`chrome-devtools-mcp error: ${e.message}`);
    process.exit(1);
  });
  lines(child.stdout, (line) => {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      process.stdout.write(line + '\n');
      return;
    }
    if (replay && msg.id === initialize.id) {
      replay = false;
      return;
    }
    if (automatic && msg.id === initialize?.id && msg.result?.capabilities?.tools) {
      msg.result.capabilities.tools.listChanged = true;
      msg.result.capabilities.logging ??= {};
    }
    if (msg.id !== undefined && listIds.has(msg.id)) {
      listIds.delete(msg.id);
      if (Array.isArray(msg.result?.tools)) {
        msg.result.tools.forEach(withLabel);
        if (!msg.result.tools.some((t) => t.name === CLOSE_TOOL.name)) msg.result.tools.push(CLOSE_TOOL);
      }
    }
    toClient(msg);
  });
  if (previous) {
    previous.stdin.end();
    if (initialize) server.stdin.write(JSON.stringify(initialize) + '\n');
    if (initialized) server.stdin.write(JSON.stringify(initialized) + '\n');
  }
}

startChild(readCdpPort());

let queue = Promise.resolve();
lines(process.stdin, (line) => {
  queue = queue.then(() => fromClient(line)).catch((e) => warn(String(e?.stack || e)));
});
process.stdin.on('end', () => {
  queue.then(() => {
    if (link) link.close();
    if (child) {
      child.stdin.end();
      setTimeout(() => child.kill(), 3000).unref();
    }
  });
});

async function fromClient(line) {
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    if (child) child.stdin.write(line + '\n');
    else toClient({jsonrpc:'2.0',id:null,error:{code:-32700,message:'Invalid JSON'}});
    return;
  }
  if (upgraded) {
    void upgraded(msg);
    return;
  }
  if (link && msg.method === 'logging/setLevel' && msg.id !== undefined) return link.setLevel(msg);
  if (link && ['notifications/initialized','tools/list','tools/call'].includes(msg.method)) link.watch();
  if (automatic && msg.method === 'tools/list' && msg.id !== undefined) {
    // Switch only when the client asks for fresh tools. A client ignoring
    // notifications can keep using its existing page IDs and DevTools schema.
    const current = link.read();
    if (current && (await healthOf(current))?.agent_mcp >= 1) {
      const previous = child;
      child = null;
      previous.stdin.end();
      // Even hosts without a thread ID keep their connection's random owner.
      upgraded = nativeHandler(link,cache,toClient,caller,undefined,usedLegacyEndpoint);
      void upgraded(msg);
      return;
    }
  }
  if (msg.method === 'initialize') {
    initialize = msg;
    who['tachyon/agent'] = process.env.TACHYON_AGENT || msg.params?.clientInfo?.name || 'Agent';
  }
  if (msg.method === 'notifications/initialized') initialized = msg;
  if (msg.method === 'tools/list' && msg.id !== undefined) listIds.add(msg.id);
  if (msg.method === 'tools/call' && msg.id !== undefined) {
    if (link) usedLegacyEndpoint = link.read() ?? usedLegacyEndpoint;
    const name = msg.params?.name;
    if (name === CLOSE_TOOL.name) {
      closeAgentTabs(sign, msg.params.arguments?.force === true)
        .then((result) => toClient({ jsonrpc: '2.0', id: msg.id, result }))
        .catch((e) => toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: e.message }], isError: true } }));
      return;
    }
    if (name === 'new_page') {
      const url = msg.params?.arguments?.url || 'about:blank';
      const background = msg.params?.arguments?.background !== false;
      const label = msg.params?.arguments?.label;
      if (typeof label === 'string' && label.trim()) groupLabel = label.trim();
      try {
        const opened = await openAgentTab(url, background, sign);
        // Let chrome-devtools-mcp refresh its page list so subsequent tool calls see the new tab.
        toClient({
          jsonrpc: '2.0',
          id: msg.id,
          result: {
            content: [
              {
                type: 'text',
                text: `Opened Tachyon tab (tab_id=${opened.tab_id}) in your "${opened.group || groupLabel || 'Agent'}" tab group.${opened.waited_ms ? ' Waited ' + opened.waited_ms + ' ms.' : ''} Call list_pages to select it over CDP.`,
              },
            ],
          },
        });
      } catch (e) {
        toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: e.message }], isError: true } });
      }
      return;
    }
    try {
      const info = await ensureTachyon();
      if (info.cdpPort !== childPort) startChild(info.cdpPort);
    } catch (e) {
      toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: e.message }], isError: true } });
      return;
    }
  }
  child.stdin.write(JSON.stringify(msg) + '\n');
}

}
