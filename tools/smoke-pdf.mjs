// GitHub packaged smoke only. Block the next private decoder's JS thread so
// neither PDF.js nor its own timers can respond. The browser must kill it.
import { once } from 'node:events';
import assert from 'node:assert/strict';

assert.equal(process.env.GITHUB_ACTIONS, 'true');
const root = 'http://127.0.0.1:' + process.argv[2];
const browser = await (await fetch(root + '/json/version')).json();
const ws = new WebSocket(browser.webSocketDebuggerUrl);
await once(ws, 'open');
setTimeout(() => process.exit(1), 16000).unref();
let id = 0;
const pending = new Map();
const target = Promise.withResolvers();
ws.onmessage = event => {
  const {id, result, error, params} = JSON.parse(event.data);
  const info = params?.targetInfo;
  if (info?.type === 'page' && info.url.startsWith('data:text/html,') &&
      decodeURIComponent(info.url).includes('Tachyon PDF decoder')) target.resolve(info);
  if (!pending.has(id)) return;
  if (error) pending.get(id).reject(Error(error.message));
  else pending.get(id).resolve(result);
  pending.delete(id);
};
function send(method, params = {}, sessionId) {
  const reply = Promise.withResolvers();
  pending.set(++id, reply);
  ws.send(JSON.stringify({id, method, params, sessionId}));
  return reply.promise;
}
async function renderers() {
  const {processInfo} = await send('SystemInfo.getProcessInfo');
  return processInfo.filter(p => p.type === 'renderer').map(p => p.id);
}
const before = await renderers();
await send('Target.setDiscoverTargets', {discover:true});
console.log('armed');
const {targetId} = await target.promise;
const {sessionId} = await send('Target.attachToTarget', {targetId, flatten:true});
const {result} = await send('Runtime.evaluate', {expression:`
  (() => {
    if (!location.href.startsWith('data:text/html,')) return false;
    const stall = () => { for (;;) {} };
    // Stall as PDF.js begins, after CEF has assigned the decoder task.
    const key = Symbol.for('tachyon.pdf.v1');
    if (window[key]) setTimeout(stall, 0);
    else Object.defineProperty(window, key, {set:stall, configurable:true});
    return true;
  })()
`}, sessionId);
assert.equal(result.value, true);
const during = await renderers();
const added = during.filter(pid => !before.includes(pid));
assert.equal(added.length, 1, JSON.stringify({before,during}));
console.log('decoder PID ' + added[0] + ', existing renderer PIDs ' + before);
for (;;) {
  await new Promise(resolve => setTimeout(resolve, 200));
  if (!(await renderers()).includes(added[0])) break;
}
console.log('Decoder PID ' + added[0] + ' exited');
ws.close();
