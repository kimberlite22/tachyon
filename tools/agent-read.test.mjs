import assert from 'node:assert/strict';
import {webcrypto} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = name => readFileSync(new URL('../src/mcp/agent/' + name, import.meta.url), 'utf8');
const page = source('page.js');
const search = source('find.js');
const ready = source('ready.js');
const view = source('view.js');

function control(attrs = {}, fields = {}) {
  return {
    localName:'button', getAttribute:key=>attrs[key] ?? null, querySelector:()=>null,
    matches:name=>name.startsWith('a,'), closest:()=>null,
    checkVisibility:()=>true, getClientRects:()=>[{}], isConnected:true,
    ...fields,
  };
}

function inspect(op, document, args = {}) {
  return runInNewContext('(' + page + ')(' + JSON.stringify({op,args,session:'test'}) + ')',
    {document,window:{devicePixelRatio:2},crypto:webcrypto,innerWidth:100,innerHeight:100,scrollX:0,scrollY:0,CSS:{escape:id=>id}});
}

test('capture padding includes external outlines and checks the final pixel budget', async () => {
  const target = control({}, {getBoundingClientRect:()=>({x:2,y:5,width:30,height:10})});
  const doc = {querySelector:()=>target};
  const region = await inspect('measure',doc,{selector:'button',padding:4});
  assert.deepEqual({...region.clip},{x:0,y:1,width:36,height:18,scale:1});
  assert.equal(region.viewport.dpr,2);
  const big = {region:{x:0,y:0,width:4000,height:4000},padding:1};
  await assert.rejects(inspect('clip',doc,big),/megapixels/);
  const outside = {region:{x:90,y:25,width:20,height:30}};
  await assert.rejects(inspect('measure',doc,outside),/entire target/);
  assert.equal((await inspect('clip',doc,outside)).width,20);
});

test('snapshot identifies active options, accessible counts and dialog links', async () => {
  const nodes = [
    control({'aria-label':'Annual','role':'tab','aria-selected':'true','aria-pressed':'false'}),
    control({'role':'checkbox','aria-checked':'mixed','aria-disabled':'true'}, {innerText:'Include all'}),
    control({'aria-label':'12,345'}, {localName:'span',innerText:'12',matches:()=>false}),
    control({}, {localName:'a',innerText:'Sign in',closest:()=>({})}),
  ];
  const body = control({}, {localName:'body',matches:()=>false,querySelectorAll:()=>nodes});
  const result = await inspect('snapshot',{body});
  assert.match(result.view, /tab Annual pressed=false selected/);
  assert.match(result.view, /checkbox Include all checked=mixed disabled/);
  assert.match(result.view, /span 12,345/);
  assert.match(result.view, /Sign in in-dialog/);
});

test('a covered target is centered once and identifies the covering dialog', async () => {
  const scrolls = [];
  const target = control({}, {contains:()=>false,scrollIntoView:opts=>scrolls.push(opts),
    getBoundingClientRect:()=>({left:10,top:15,right:110,bottom:45,width:100,height:30})});
  const blocker = control({role:'dialog','aria-label':'About'});
  const doc = {querySelector:()=>target,elementFromPoint:(x,y)=>{
    assert.equal(x,55);
    assert.equal(y,30);
    return control({}, {closest:()=>blocker});
  }};
  await assert.rejects(inspect('point',doc,{selector:'button'}), /covered by dialog "About"/);
  assert.equal(scrolls.length,1);
  assert.equal(scrolls[0].block,'center');
});

test('focus errors show hidden duplicate IDs without echoing field values', async () => {
  const input = control({}, {id:'find',value:'private text',focus:()=>{}});
  const doc = {querySelector:()=>input,querySelectorAll:()=>[control({}, {checkVisibility:()=>false}),input]};
  await assert.rejects(inspect('fill',doc,{selector:'#find'}), error =>
    error.message.includes('visible=true') && error.message.includes('hidden=1') && !error.message.includes(input.value));
});

test('a panel and selection must be ready together even before load completes', () => {
  let scrolled = false;
  const panel = {
    checkVisibility:()=>true, getClientRects:()=>[{}], scrollIntoView:()=>{scrolled=true;},
    getAttribute:key=>key==='aria-label'?'Last 28 days':null,
    matches:()=>false, innerText:'Loading'
  };
  const document = {title:'Report', documentElement:{lang:'de'}, readyState:'interactive',
    querySelector:key=>key==='#missing'?null:panel};
  const check = runInNewContext('(' + ready + ')', {
    document, location:{href:'https://example.com/usage'}, performance:{timeOrigin:1}
  });
  const args = {selector:'main', selected:'#tab', url:'/usage', absent:'Loading',
    scroll:true, min_chars:3, stable_ms:100, label:'Last 28 days'};
  assert.equal(check(args).reason, 'control not selected');
  panel.matches = () => true;
  assert.equal(check(args).reason, 'old text still visible');
  assert.ok(scrolled);
  panel.innerText = '';
  assert.equal(check(args).reason, 'element empty');
  panel.innerText = '42 visits';
  const first = check(args);
  assert.equal(first.matched, true);
  assert.equal(first.language, 'de');
  assert.equal(first.rendered, '42 visits');
  assert.equal(first.label, 'Last 28 days');
  panel.innerText = '43 visits';
  assert.notDeepEqual(first.marker, check(args).marker);
  assert.equal(check({...args,selector:'#missing'}).reason, 'element missing');
  assert.equal(check({...args,url:'/other'}).matched, false);
});

async function read(text, args, section, root) {
  const document = {
    body: root ?? {innerText:text},
    querySelector: name => name === 'main' && {innerText:section, isConnected:true},
  };
  const input = JSON.stringify({op:'read', args, session:'test'});
  const code = '(' + page + ')(' + input + ',' + (args.find == null ? 'null' : search) + ',' + (args.view ? view : '') + ')';
  return structuredClone(await runInNewContext(code, {window:{}, document, crypto:webcrypto,location:{href:'https://example.com/doc'}}));
}

test('links prefer descriptive labels and ignore hidden and non-web URLs', async () => {
  const href = 'https://example.com/plans?tracking=test';
  const root = {querySelectorAll:()=>[
    control({}, {href,innerText:'Here'}),control({}, {href,innerText:'Compare plans'}),
    control({}, {href:'data:text/plain,page',innerText:'Ignore'}),
    control({}, {href,innerText:'This one is hidden',checkVisibility:()=>false})
  ]};
  const result = await read('',{view:'links',mask:true},null,root);
  assert.equal(result.text,'Compare plans\thttps://example.com/plans?[masked]');
});

test('tables keep row labels, column gaps and empty cells and require explicit hidden access', async () => {
  const table = control({'aria-label':'Pricing'});
  const row = control({}, {id:'country', closest:()=>table,checkVisibility:()=>false});
  row.querySelectorAll = () => [
    control({}, {closest:()=>row,textContent:'DE'}),
    control({'aria-colindex':'3'}, {closest:()=>row,textContent:''})
  ];
  const root = {querySelectorAll:()=>[row]};
  assert.equal((await read('',{view:'tables'},null,root)).text,'');
  const result = await read('',{view:'tables',collapsed:true},null,root);
  assert.deepEqual(JSON.parse(result.text),{table:'Pricing',id:'country',hidden:true,cells:['DE',null,'']});
});

test('sections retain headings and article reads can mask emails before filtering', async () => {
  const main = control({}, {matches:()=>true,innerText:'Owner user@example.com',querySelectorAll:()=>[
    control({}, {matches:()=>true,id:'billing',innerText:'Billing'}),
    control({}, {matches:()=>false,innerText:'Next payment'})
  ]});
  assert.equal((await read('',{view:'article',mask:true},null,main)).text,'Owner [email]');
  const result = await read('',{view:'sections',find:'payment'},null,main);
  assert.equal(result.matches[0].text,'Billing\thttps://example.com/doc#billing\tNext payment');
});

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
