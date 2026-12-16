// MCP stdio launcher for Tachyon: bridges chrome-devtools-mcp to Tachyon's native CEF CDP
// port while routing new_page and close_all_pages through Tachyon's local HTTP API so every
// agent-opened tab appears visibly in the background. Each bridge is one agent session: its tabs
// share one purple tab group in Tachyon, named by the label the agent gives new_page.
//
// chrome-devtools-mcp sees every tab in Tachyon: Tim's and those of other agents. This bridge
// shows each agent only the pages it opened (and pages those opened): page lists in every reply
// are cut down to them, and page tools refuse to work on any other page.
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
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
  description: 'Closes every tab you opened in Tachyon (your tab group). Tim\'s tabs and other agents\' tabs stay open.',
  inputSchema: { type: 'object', properties: {}, additionalProperties: false },
  annotations: { readOnlyHint: false, destructiveHint: true },
};

/** Tachyon tab ids this bridge opened with new_page. */
const ownTabs = new Set();

/** chrome-devtools-mcp page ids of this agent's pages. Ids are never reused within one child. */
const ownPages = new Set();
/** The page chrome-devtools-mcp has selected, as its last page list showed; null when unknown. */
let selectedPage = null;
/** Tabs opened with new_page whose page had not shown up yet: { before, url, until }. */
const unclaimed = [];

/**
 * Tools that work without a page of the agent's own being selected: the page list tools and the
 * heap snapshot tools, which read saved snapshot files. Page tools name their page with pageId.
 */
const PAGELESS_TOOLS = new Set(['list_pages', 'new_page', 'select_page', 'close_page', CLOSE_TOOL.name]);
const pageless = (name) => PAGELESS_TOOLS.has(name) || (/heapsnapshot/.test(name) && name !== 'take_heapsnapshot');
const NOT_YOURS = 'Page %s is not one of your pages. You can only use pages you opened with new_page.';
const NONE_SELECTED =
  'None of your pages is selected. Open one with new_page, or pick one of yours with select_page.';

function forgetPages() {
  ownPages.clear();
  selectedPage = null;
  unclaimed.length = 0;
}

function hostOf(url) {
  for (const candidate of [url, `https://${url}`]) {
    try {
      const host = new URL(candidate).hostname;
      if (host) return host.replace(/^www\./, '');
    } catch {}
  }
  return null;
}

/**
 * Pages that appeared since `claim.before` and are on the site that claim opened. A search or a
 * redirect to another site leaves nothing to match: with `allowSingle`, one new page is then
 * taken as ours, but never a guess between several, since one of them may be Tim's. Two agents
 * opening the same site within the same second both get both pages: chrome-devtools-mcp does not
 * say which Tachyon tab a page is.
 */
function claimPages(claim, pages, allowSingle) {
  const fresh = [...pages.keys()].filter((id) => !claim.before.has(id) && !ownPages.has(id));
  const blank = claim.url === 'about:blank';
  const wanted = blank ? null : hostOf(claim.url);
  const matching = fresh.filter((id) =>
    blank ? pages.get(id) === 'about:blank' : wanted !== null && hostOf(pages.get(id)) === wanted,
  );
  if (matching.length) return matching;
  return allowSingle && fresh.length === 1 ? fresh : [];
}

/**
 * Updates what this agent owns from a reply's structured content, never from its text: page
 * content such as a dialog or console message lands in the text and could fake a page list.
 * Returns every listed page by id with its URL.
 */
function notePages(structured) {
  const pages = new Map();
  if (!structured || typeof structured !== 'object') return pages;
  if (structured.reconnected) forgetPages();
  const listed = Array.isArray(structured.pages) ? structured.pages : null;
  for (const page of listed || []) {
    if (Number.isInteger(page?.id)) pages.set(page.id, String(page.url ?? ''));
  }
  for (const page of Array.isArray(structured.openedPages) ? structured.openedPages : []) {
    if (Number.isInteger(page?.id)) ownPages.add(page.id);
  }
  if (listed) selectedPage = listed.find((page) => page?.selected)?.id ?? null;
  const now = Date.now();
  for (let i = unclaimed.length - 1; i >= 0; i--) {
    const claim = unclaimed[i];
    const mine = now < claim.until ? claimPages(claim, pages, false) : [];
    for (const id of mine) ownPages.add(id);
    if (mine.length || now >= claim.until) unclaimed.splice(i, 1);
  }
  return pages;
}

/** Cuts every page list in a reply down to this agent's pages. */
function scopeText(text) {
  const out = [];
  let section = null;
  let kept = 0;
  const closeSection = () => {
    if (section === 'pages' && !kept) out.push('None of your pages are open.');
    section = null;
  };
  let fenced = false;
  for (const line of text.split('\n')) {
    if (line.startsWith('```')) fenced = !fenced;
    if (fenced || line.startsWith('```')) {
      closeSection();
      out.push(line);
      continue;
    }
    if (line === '## Pages' || line === '## Opened pages') {
      closeSection();
      section = line === '## Pages' ? 'pages' : 'opened';
      kept = 0;
      out.push(line);
      continue;
    }
    const m = section && /^(\d+): /.exec(line);
    if (m) {
      if (ownPages.has(Number(m[1]))) {
        out.push(line);
        kept += 1;
      }
      continue;
    }
    closeSection();
    // "Page N is now selected" after the selected page closed: say nothing about others' pages.
    const fallback = /^(Note: the previously selected page .*?\.) Page (\d+) is now selected\.$/.exec(line);
    out.push(fallback && !ownPages.has(Number(fallback[2])) ? fallback[1] : line);
  }
  closeSection();
  return out.join('\n');
}

/**
 * Cuts a tool reply from chrome-devtools-mcp down to this agent's pages. The structured content
 * is only for the bridge (agents got none before), so it is dropped after reading.
 */
function scopeReply(msg, track) {
  const result = msg.result;
  if (!result || typeof result !== 'object') return msg;
  if (track) notePages(result.structuredContent);
  delete result.structuredContent;
  for (const item of Array.isArray(result.content) ? result.content : []) {
    if (item?.type === 'text' && typeof item.text === 'string') item.text = scopeText(item.text);
  }
  return msg;
}

/** Applies a reply to one of the agent's tool calls to the ownership state and scopes it. */
function scopeResult(name, msg, args) {
  if (name === 'close_page' && msg.result && !msg.result.isError) ownPages.delete(Number(args?.pageId));
  return scopeReply(msg, true);
}

/** Why a tool call must not run, or null when it may. */
function refusal(name, args) {
  if (args?.pageId !== undefined && args.pageId !== null) {
    return ownPages.has(Number(args.pageId)) ? null : NOT_YOURS.replace('%s', String(args.pageId));
  }
  if (pageless(name)) return null;
  return ownPages.has(selectedPage) ? null : NONE_SELECTED;
}

// This session's tab group, and the label Tim sees on it.
const GROUP = randomUUID();
let groupLabel = '';
const LABEL = {
  type: 'string',
  description:
    'One or two words saying what you are working on, such as "Site deploy" or "Price check". ' +
    'Tachyon shows it on your tab group so Tim can tell which agent the tabs belong to. Use the same label for all your pages.',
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

async function ensureTachyon() {
  let ep = readTachyonEndpoint();
  if (!ep || !(await tachyonHealth(ep.origin))) {
    if (path.isAbsolute(TACHYON_EXE) && !fs.existsSync(TACHYON_EXE)) {
      throw new Error("Tachyon executable not found at " + TACHYON_EXE);
    }
    const windows = process.platform === 'win32';
    const browser = spawn(windows ? 'explorer.exe' : TACHYON_EXE, windows ? [TACHYON_EXE] : [], {
      windowsHide: true, detached: true, stdio: 'ignore',
    });
    browser.on('error', (err) => warn('Could not launch Tachyon: ' + err.message));
    browser.unref();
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

async function openAgentTab(url, background) {
  const { origin, token, cdpPort } = await ensureTachyon();
  const r = await fetch(`${origin}/api/${token}/open`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ url: url || 'about:blank', activate: background === false, group: GROUP, label: groupLabel }),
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
async function closeAgentTabs() {
  const ep = readTachyonEndpoint();
  if (!ownTabs.size || !ep || !(await tachyonHealth(ep.origin))) {
    ownTabs.clear();
    return { content: [{ type: 'text', text: 'You had no open tabs in Tachyon.' }] };
  }
  let closed = 0;
  for (const tab_id of [...ownTabs]) {
    const r = await fetch(`${ep.origin}/mcp/${ep.token}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'close_tab', arguments: { tab_id } } }),
      signal: AbortSignal.timeout(15_000),
    });
    const body = await r.json();
    if (!r.ok || body.error) {
      throw new Error(body.error?.message || `status ${r.status}`);
    }
    // An error here means Tim already closed that tab.
    if (!body.result?.isError) closed += 1;
    ownTabs.delete(tab_id);
  }
  return {
    content: [{ type: 'text', text: closed ? `Closed ${closed} Tachyon tab${closed === 1 ? '' : 's'}.` : 'Your tabs were already closed.' }],
  };
}

if (!fs.existsSync(MCP_BIN)) {
  warn(`chrome-devtools-mcp not found at ${MCP_BIN}`);
  process.exit(1);
}

let child = null;
const listIds = new Set();
/** Tool calls forwarded to chrome-devtools-mcp, by request id, so their replies can be scoped. */
const toolCalls = new Map();
/** The bridge's own calls to chrome-devtools-mcp, by request id. */
const internalCalls = new Map();
let internalSeq = 0;

function callChild(name, args = {}) {
  const id = `tachyon-bridge-${++internalSeq}`;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      internalCalls.delete(id);
      reject(new Error(`chrome-devtools-mcp did not answer ${name} in time.`));
    }, 60_000);
    internalCalls.set(id, (msg) => {
      clearTimeout(timer);
      if (msg.error) reject(new Error(msg.error.message || `${name} failed`));
      else resolve(msg.result);
    });
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } }) + '\n');
  });
}

function resultText(result) {
  return (result?.content || [])
    .filter((item) => item?.type === 'text')
    .map((item) => item.text)
    .join('\n');
}

/** Every page chrome-devtools-mcp sees, by id with its URL. Only the bridge reads this list. */
async function listAllPages() {
  const result = await callChild('list_pages');
  if (result?.isError) throw new Error(resultText(result) || 'list_pages failed');
  if (!result?.structuredContent) throw new Error('chrome-devtools-mcp sent no page data, so the bridge cannot tell your pages apart.');
  return notePages(result.structuredContent);
}

async function ensureChild() {
  const info = await ensureTachyon();
  if (info.cdpPort !== childPort) startChild(info.cdpPort);
  return info;
}

/**
 * Opens a tab in this agent's group through Tachyon, finds its page among the pages chrome-devtools-mcp lists
 * (the new one on the same site), and selects it so the next page tool works on it.
 */
async function openOwnPage(url, background) {
  await ensureChild();
  const claim = { before: new Set((await listAllPages()).keys()), url, until: Date.now() + 60_000 };
  const opened = await openAgentTab(url, background);
  const noSite = url !== 'about:blank' && hostOf(url) === null;
  const deadline = Date.now() + 5000;
  let mine = [];
  for (;;) {
    const lastTry = Date.now() >= deadline;
    mine = claimPages(claim, await listAllPages(), lastTry || noSite);
    if (mine.length || lastTry) break;
    await new Promise((resolve) => setTimeout(resolve, 150));
  }
  const tab = `Opened Tachyon tab (tab_id=${opened.tab_id}) for ${url} in your "${opened.group || groupLabel || 'Agent'}" tab group`;
  if (!mine.length) {
    unclaimed.push(claim);
    return { content: [{ type: 'text', text: `${tab}, but its page has not shown up yet. Call list_pages in a moment.` }] };
  }
  for (const id of mine) ownPages.add(id);
  const selected = scopeResult('select_page', { result: await callChild('select_page', { pageId: mine[0] }) }, { pageId: mine[0] }).result;
  return {
    content: [{ type: 'text', text: `${tab} as page ${mine[0]} and selected it.\n${resultText(selected)}` }],
    ...(selected?.isError ? { isError: true } : {}),
  };
}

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
  if (previous) {
    // A new chrome-devtools-mcp numbers pages from 1 again, so the old ids would point at
    // other tabs.
    forgetPages();
    for (const done of internalCalls.values()) done({ error: { message: 'chrome-devtools-mcp restarted.' } });
    internalCalls.clear();
  }
  const cdpUrl = 'http://127.0.0.1:' + port;
  // Structured content gives the bridge page ids it can trust; agents never see it.
  const args = ['--browserUrl', cdpUrl, '--no-usage-statistics', '--no-performance-crux', '--experimental-structured-content'];
  child = spawn(process.execPath, [MCP_BIN, ...args], {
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
    if (typeof msg.id === 'string' && msg.id.startsWith('tachyon-bridge-')) {
      const done = server === child && internalCalls.get(msg.id);
      internalCalls.delete(msg.id);
      if (done) done(msg);
      return;
    }
    if (msg.id !== undefined && toolCalls.has(msg.id)) {
      const call = toolCalls.get(msg.id);
      toolCalls.delete(msg.id);
      // A late reply from a replaced chrome-devtools-mcp is only cut down: its ids mean nothing now.
      if (server === child) scopeResult(call.name, msg, call.args);
      else scopeReply(msg, false);
    } else if (msg.id !== undefined && msg.result) {
      scopeReply(msg, false);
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
  if (msg.method === 'initialize') initialize = msg;
  if (msg.method === 'notifications/initialized') initialized = msg;
  if (msg.method === 'tools/list' && msg.id !== undefined) listIds.add(msg.id);
  if (msg.method === 'tools/call' && msg.id !== undefined) {
    const name = msg.params?.name;
    if (name === CLOSE_TOOL.name) {
      closeAgentTabs()
        .then((result) => toClient({ jsonrpc: '2.0', id: msg.id, result }))
        .catch((e) => toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: e.message }], isError: true } }));
      return;
    }
    const args = msg.params?.arguments || {};
    const fail = (text) => toClient({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text }], isError: true } });
    if (name === 'new_page') {
      if (typeof args.label === 'string' && args.label.trim()) groupLabel = args.label.trim();
      try {
        toClient({ jsonrpc: '2.0', id: msg.id, result: await openOwnPage(args.url || 'about:blank', args.background !== false) });
      } catch (e) {
        fail(e.message);
      }
      return;
    }
    try {
      await ensureChild();
      // Closing the selected page makes chrome-devtools-mcp select another tab, which may be
      // Tim's, so look at the real selection before every tool that works on the selected page.
      if (!pageless(name) && (args.pageId === undefined || args.pageId === null)) await listAllPages();
    } catch (e) {
      fail(e.message);
      return;
    }
    const refused = refusal(name, args);
    if (refused) {
      fail(refused);
      return;
    }
    if (name === 'select_page') selectedPage = Number(args.pageId);
    toolCalls.set(msg.id, { name, args });
  }
  child.stdin.write(JSON.stringify(msg) + '\n');
}
