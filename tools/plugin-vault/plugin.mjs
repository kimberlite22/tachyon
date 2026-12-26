// Optional Tachyon plugin bridging a local vault.ps1 credential store into Tachyon autofill.
// Copy this folder to <Tachyon data>/plugins/vault-bridge/ and set TACHYON_VAULT_SCRIPT (or
// create vault.config.json next to this file with { "vaultScript": "path/to/vault.ps1" }).
// Only unlocked [Agent] entries whose note includes a site URL or host are synced; [Protected]
// entries remain protected by the vault password and are skipped.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const mcpUrl = process.env.TACHYON_MCP_URL;
const meta = JSON.parse(process.env.TACHYON_MCP_META || '{}');
const here = dirname(fileURLToPath(import.meta.url));
let nextId = 0;

function vaultScriptPath() {
  if (process.env.TACHYON_VAULT_SCRIPT) return process.env.TACHYON_VAULT_SCRIPT;
  const cfgPath = join(here, 'vault.config.json');
  if (existsSync(cfgPath)) {
    const cfg = JSON.parse(readFileSync(cfgPath, 'utf8'));
    if (cfg?.vaultScript) return cfg.vaultScript;
  }
  throw new Error('Set TACHYON_VAULT_SCRIPT or vault.config.json { "vaultScript": "..." }');
}

function runVault(script, args) {
  return execFileSync(
    'powershell',
    ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script, ...args],
    { encoding: 'utf8', windowsHide: true },
  );
}

async function tool(name, args = {}) {
  if (!mcpUrl) throw new Error('The MCP server is off (Settings, Agents)');
  const response = await fetch(mcpUrl, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: ++nextId,
      method: 'tools/call',
      params: { name, arguments: args, _meta: meta },
    }),
  });
  const reply = await response.json();
  if (reply.error) throw new Error(reply.error.message);
  if (reply.result.isError) throw new Error(reply.result.content[0].text);
  return JSON.parse(reply.result.content[0].text);
}

function parseList(output) {
  const entries = [];
  for (const raw of output.split(/\r?\n/)) {
    const m = raw.match(/^(\S+)\s+\[(Agent|Protected)\]\s+(.*?)\s+saved\s+\S+\s*$/);
    if (!m) continue;
    entries.push({ name: m[1], tier: m[2], note: m[3].trim() });
  }
  return entries;
}

function extractSite(note) {
  const urlMatch = note.match(/https?:\/\/[^\s),;]+/i);
  if (urlMatch) return urlMatch[0];
  const hostMatch = note.match(/\b([a-z0-9-]+(?:\.[a-z0-9-]+)+)(?:\/[^\s),;]*)?/i);
  if (hostMatch && !hostMatch[1].endsWith('.ps1') && !hostMatch[1].endsWith('.md')) {
    return `https://${hostMatch[1]}/`;
  }
  return '';
}

async function syncAgentEntries() {
  const script = vaultScriptPath();
  const list = parseList(runVault(script, ['list']));
  const existing = await tool('autofill', { action: 'list', kind: 'password' });
  const byNoteTag = new Map();
  for (const e of existing.entries || []) {
    const tag = (e.note || '').match(/\[vault:([^\]]+)\]/);
    if (tag) byNoteTag.set(tag[1], e);
  }

  let synced = 0;
  let skippedProtected = 0;
  let skippedNoSite = 0;
  let skippedEmpty = 0;
  const dir = mkdtempSync(join(tmpdir(), 'tachyon-vault-'));
  try {
    for (const entry of list) {
      if (entry.tier !== 'Agent') {
        skippedProtected++;
        continue;
      }
      const site = extractSite(entry.note);
      if (!site) {
        skippedNoSite++;
        continue;
      }
      const outFile = join(dir, 'secret.txt');
      try {
        let value;
        try {
          runVault(script, ['get', entry.name, '-OutFile', outFile]);
          value = readFileSync(outFile, 'utf8').trim();
        } finally {
          // The plaintext leaves the disk before anything is awaited.
          rmSync(outFile, { force: true });
        }
        if (!value) {
          skippedEmpty++;
          log({ command: 'sync-agent-entries', entry: entry.name, error: 'The vault returned an empty value' });
          continue;
        }
        const prev = byNoteTag.get(entry.name);
        await tool('autofill', {
          action: 'save',
          kind: 'password',
          ...(prev ? { id: prev.id } : {}),
          site,
          username: entry.name,
          password: value,
          note: `[vault:${entry.name}] ${entry.note}`.trim(),
          tier: 'agent',
        });
        synced++;
      } catch (err) {
        log({ command: 'sync-agent-entries', entry: entry.name, error: err.message });
      }
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  return { synced, skippedProtected, skippedNoSite, skippedEmpty };
}

const log = value => console.log(JSON.stringify(value));
log({ started: process.pid, plugin: process.env.TACHYON_PLUGIN_ID, mcp: Boolean(mcpUrl) });

for await (const line of createInterface({ input: process.stdin })) {
  const message = JSON.parse(line);
  if (message.type !== 'command') continue;
  try {
    if (message.command === 'sync-agent-entries') {
      log({ command: message.command, ...(await syncAgentEntries()) });
    } else if (message.command === 'vault-status') {
      const script = vaultScriptPath();
      const entries = parseList(runVault(script, ['list']));
      const agent = entries.filter(e => e.tier === 'Agent').length;
      const prot = entries.filter(e => e.tier === 'Protected').length;
      log({ command: message.command, total: entries.length, agent, protected: prot });
    }
  } catch (error) {
    log({ command: message.command, error: error.message });
  }
}
log({ stopped: process.pid });
