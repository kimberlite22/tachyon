import assert from 'node:assert/strict';
import {webcrypto} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = name => readFileSync(new URL('../src/mcp/agent/' + name, import.meta.url), 'utf8');
const page = source('page.js');
const search = source('find.js');

async function read(text, args, section) {
  const document = {
    body: {innerText:text},
    querySelector: name => name === 'main' && {innerText:section, isConnected:true},
  };
  const input = JSON.stringify({op:'read', args, session:'test'});
  const code = '(' + page + ')(' + input + ',' + (args.find == null ? '' : search) + ')';
  return structuredClone(await runInNewContext(code, {window:{}, document, crypto:webcrypto}));
}

test('literal search in an element returns original reusable offsets', async () => {
  const text = 'İ\u{1f4d6} A.\u200bB+(x)\u00ad/1 and ACB';
  const args = {selector:'main', find:'a.b+(X)/1', context:0};
  const result = await read('unrelated a.b+(x)/1', args, text);
  assert.equal(result.total, text.length);
  assert.equal(result.next, null);
  assert.equal(result.matches.length, 1);
  const [hit] = result.matches;
  assert.equal(hit.offset, text.indexOf('A.'));
  assert.equal(hit.text, 'A.\u200bB+(x)\u00ad/1');
  const original = await read(text, {offset:hit.offset, limit:hit.length});
  assert.equal(original.text, hit.text);
  assert.equal(original.start, hit.offset);
  assert.equal(original.end, original.next);
});

test('search can reach beyond the read cap and resume at the next match', async () => {
  const text = 'x'.repeat(51000) + ' ab '.repeat(21);
  const page = await read(text, {limit:65000});
  assert.equal(page.text.length, 50000);
  assert.equal(page.next, 50000);
  const args = {find:'ab', context:1};
  const first = await read(text, args);
  assert.equal(first.matches.length, 20);
  assert.equal(first.matches[0].text, ' ab ');
  assert.equal(first.next, text.lastIndexOf('ab'));
  const second = await read(text, {...args, offset:first.next});
  assert.equal(second.matches.length, 1);
  assert.equal(second.next, null);
  const tiny = await read(text, {...args, limit:4});
  assert.equal(tiny.next, first.matches[1].offset);
  assert.equal(tiny.matches.length, 1);
  await assert.rejects(read(text, {...args, limit:1}), /budget/);
});

test('context respects surrogate pairs and missing matches terminate', async () => {
  const text = '\u{1f4d6}abc\u{1f4d6}';
  const result = await read(text, {find:'abc', context:1});
  assert.equal(result.matches[0].text, 'abc');
  assert.deepEqual(await read(text, {find:'.*'}), {matches:[], total:text.length, next:null});
  await assert.rejects(read(text, {find:'\u200b'}), /Empty search/);
});
