// MCP stdio launcher for Tachyon: bridges chrome-devtools-mcp to Tachyon's native WebView2 CDP
// port while routing new_page and close_all_pages through Tachyon's local HTTP API so every
// agent-opened tab appears visibly in the background with Tachyon's native purple AGENT badge.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const LOCAL_APP = process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local');
const TACHYON_DATA = process.env.TACHYON_DATA || path.join(LOCAL_APP, 'Tachyon');
const TACHYON_EXE = process.env.TACHYON_EXE || path.join(TACHYON_DATA, 'bin', 'tachyon.exe');
const MCP_BIN =
  process.env.CHROME_DEVTOOLS_MCP ||
  path.join(process.env.APPDATA || '', 'npm', 'node_modules', 'chrome-devtools-mcp', 'out', 'Default', 'gen', 'src', 'bin', 'chrome-devtools-mcp.js');

const CLOSE_TOOL = {
  name: 'close_all_pages',
  description: 'Closes every AGENT tab opened in Tachyon without closing your personal tabs.',
  inputSchema: { type: 'object', properties: {}, additionalProperties: false },
  annotations: { readOnlyHint: false, destructiveHint: true },
};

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
  try {
    const raw = fs.readFileSync(path.join(TACHYON_DATA, 'webview2', 'EBWebView', 'DevToolsActivePort'), 'utf8');
    const port = Number(raw.split(/\r?\n/)[0]?.trim());
    if (port > 0 && port <= 65535) return port;
  } catch {}
  return 9222;
}

async function tachyonHealth(origin) {
  try {
    const r = await fetch(`${origin}/health`, { signal: AbortSignal.timeout(1000) });
    return r.ok;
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

async function ensureTachyon() {
  let ep = readTachyonEndpoint();
  if (ep && (await tachyonHealth(ep.origin))) {
    const port = readCdpPort();
    return { ...ep, cdpPort: port };
  }
  if (!fs.existsSync(TACHYON_EXE)) {
    throw new Error(`Tachyon executable not found at ${TACHYON_EXE}`);
  }
  warn('Tachyon is not running; starting it minimized');
  spawn('cmd.exe', ['/d', '/s', '/c', `"start "" /min "${TACHYON_EXE}""`], {
    windowsHide: true,
    windowsVerbatimArguments: true,
    detached: true,
    stdio: 'ignore',
  }).unref();

  const until = Date.now() + 20_000;
  while (Date.now() < until) {
    await new Promise((r) => setTimeout(r, 250));
    ep = readTachyonEndpoint();
    if (ep && (await tachyonHealth(ep.origin))) {
      const port = readCdpPort();
      if (await cdpReady(port)) {
        return { ...ep, cdpPort: port };
      }
    }
  }
  throw new Error('Timed out waiting for Tachyon MCP/CDP to become ready.');
}

async function openAgentTab(url, background) {
  const { origin, token, cdpPort } = await ensureTachyon();
  const r = await fetch(`${origin}/api/${token}/open`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ url: url || 'about:blank', activate: background === false }),
    signal: AbortSignal.timeout(15_000),
  });
  const body = await r.json();
  if (!r.ok || body.error) {
    throw new Error(body.error || `status ${r.status}`);
  }
  // Wait briefly for WebView2 to expose the new page target over CDP.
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

async function closeAgentTabs() {
  const { origin, token } = await ensureTachyon();
  const r = await fetch(`${origin}/api/${token}/close-agent`, {
    method: 'POST',
    signal: AbortSignal.timeout(15_000),
  });
  const body = await r.json();
  if (!r.ok || body.error) {
    throw new Error(body.error || `status ${r.status}`);
  }
  const n = Number(body.closed || 0);
  return {
    content: [{ type: 'text', text: n ? `Closed ${n} Tachyon AGENT tab${n === 1 ? '' : 's'}.` : 'No AGENT tabs were open.' }],
  };
}

if (!fs.existsSync(MCP_BIN)) {
  warn(`chrome-devtools-mcp not found at ${MCP_BIN}`);
  process.exit(1);
}

let child = null;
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

async function ensureChild() {
  if (child && !child.killed) return child;
  const info = await ensureTachyon();
  const cdpUrl = `http://127.0.0.1:${info.cdpPort}`;
  child = spawn(process.execPath, [MCP_BIN, '--browserUrl', cdpUrl, '--no-usage-statistics', '--no-performance-crux'], {
    stdio: ['pipe', 'pipe', 'inherit'],
    windowsHide: true,
  });
  child.on('exit', (code) => process.exit(code ?? 0));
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
    if (msg.id !== undefined && listIds.has(msg.id)) {
      listIds.delete(msg.id);
      if (Array.isArray(msg.result?.tools) && !msg.result.tools.some((t) => t.name === CLOSE_TOOL.name)) {
        msg.result.tools.push(CLOSE_TOOL);
      }
    }
    toClient(msg);
  });
  return child;
}

// Start child right away using current or default CDP port so MCP initialize is instant.
const initialPort = readCdpPort();
child = spawn(process.execPath, [MCP_BIN, '--browserUrl', `http://127.0.0.1:${initialPort}`, '--no-usage-statistics', '--no-performance-crux'], {
  stdio: ['pipe', 'pipe', 'inherit'],
  windowsHide: true,
});
child.on('exit', (code) => process.exit(code ?? 0));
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
  if (msg.id !== undefined && listIds.has(msg.id)) {
    listIds.delete(msg.id);
    if (Array.isArray(msg.result?.tools) && !msg.result.tools.some((t) => t.name === CLOSE_TOOL.name)) {
      msg.result.tools.push(CLOSE_TOOL);
    }
  }
  toClient(msg);
});

let queue = Promise.resolve();
lines(process.stdin, (line) => {
  queue = queue.then(() => fromClient(line)).catch((e) => warn(String(e?.stack || e)));
});
process.stdin.on('end', () => {
  queue.then(() => {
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
    child.stdin.write(line + '\n');
    return;
  }
  if (msg.method === 'tools/list' && msg.id !== undefined) listIds.add(msg.id);
  if (msg.method === 'tools/call' && msg.id !== undefined) {
    const name = msg.params?.name;
    if (name === CLOSE_TOOL.name) {
      closeAgentTabs()
        .then((result) => toClient({ jsonrpc: '2.0', id: msg.id, result }))
        .catch((e) => toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: e.message }], isError: true } }));
      return;
    }
    if (name === 'new_page') {
      const url = msg.params?.arguments?.url || 'about:blank';
      const background = msg.params?.arguments?.background !== false;
      try {
        const opened = await openAgentTab(url, background);
        // Let chrome-devtools-mcp refresh its page list so subsequent tool calls see the new tab.
        toClient({
          jsonrpc: '2.0',
          id: msg.id,
          result: {
            content: [
              {
                type: 'text',
                text: `Opened Tachyon AGENT tab (tab_id=${opened.tab_id}) for ${url}. Call list_pages to select it over CDP.`,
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
      await ensureTachyon();
    } catch (e) {
      toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: e.message }], isError: true } });
      return;
    }
  }
  (await ensureChild()).stdin.write(JSON.stringify(msg) + '\n');
}
