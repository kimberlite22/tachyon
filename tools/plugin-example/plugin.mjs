// A Tachyon plugin: copy this folder to <Tachyon data>/plugins/event-log/ and reload plugins.
// Tachyon starts it with `node plugin.mjs` in this folder and writes one JSON line to its stdin
// for each event it asked for in plugin.toml and for each of its commands. What it prints goes
// to plugin.log. It acts on the browser through Tachyon's MCP server, as "plugin Event log".
import { createInterface } from 'node:readline';

const url = process.env.TACHYON_MCP_URL;
const meta = JSON.parse(process.env.TACHYON_MCP_META || '{}');
let next = 0;

async function tool(name, args = {}) {
  if (!url) throw new Error('The MCP server is off (Settings, Agents)');
  const response = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: ++next, method: 'tools/call',
      params: { name, arguments: args, _meta: meta } }),
  });
  const reply = await response.json();
  if (reply.error) throw new Error(reply.error.message);
  if (reply.result.isError) throw new Error(reply.result.content[0].text);
  return JSON.parse(reply.result.content[0].text);
}

const log = value => console.log(JSON.stringify(value));
log({ started: process.pid, plugin: process.env.TACHYON_PLUGIN_ID,
  protocol: Number(process.env.TACHYON_PLUGIN_PROTOCOL), mcp: Boolean(url) });

for await (const line of createInterface({ input: process.stdin })) {
  const message = JSON.parse(line);
  if (message.type !== 'command') {
    log({ event: message });
  } else if (message.command === 'page-title') {
    try {
      const { tabs } = await tool('tabs');
      const tab = tabs.find(t => t.tab === message.tab);
      log({ command: message.command, tab: message.tab, title: tab?.title ?? null });
    } catch (error) {
      log({ command: message.command, tab: message.tab, error: error.message });
    }
  }
}
// Its input closed: Tachyon is closing, or switched the plugin off or reloaded it.
log({ stopped: process.pid });
