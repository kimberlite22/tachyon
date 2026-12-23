// Optional read projections. Never expand a control or navigate the page.
(root, options, visible, labelOf, shadowText, walk, notes = {}) => {
  const clean = s => (s || '').replace(/\s+/g,' ').trim();
  const hasVisibleText = el =>
    (el?.innerText ?? el?.textContent ?? '').replace(/[\s\u200b-\u200d\u2060\ufeff\u00ad]+/g, '').length > 0;
  const lines = [];
  if (options.view === 'links') {
    const links = new Map();
    for (const link of root.querySelectorAll('a[href]')) {
      if (!visible(link) || !/^https?:/.test(link.href)) continue;
      const label = labelOf(link);
      const score = !label || label === link.href || /^(here|more|read more|link)$/i.test(label) ? 0 : label.length;
      const previous = links.get(link.href);
      if (!previous || score > previous.score) links.set(link.href, {label,score});
    }
    for (const [url, item] of links) lines.push(item.label + '\t' + url);
    return lines.join('\n');
  }
  if (options.view === 'tables') {
    const rowSelector = 'tr,[role=row]';
    const tableSelector = 'table,[role=table],[role=grid],[role=treegrid]';
    const cellSelector = 'th,td,[role=cell],[role=gridcell],[role=rowheader],[role=columnheader]';
    const trackHeadings = !!(options.report || options.find);
    const headings = trackHeadings && new Map();
    const headingSelector = 'h1,h2,h3,h4,h5,h6,[role=heading]';
    const headers = new Map();
    const scope = el => el.closest('section,article,[role=tabpanel],[role=region]') ?? root;
    for (const row of root.querySelectorAll(trackHeadings ? rowSelector + ',' + headingSelector : rowSelector)) {
      if (trackHeadings && row.matches(headingSelector)) {
        if (visible(row)) headings.set(scope(row), clean(row.innerText));
        continue;
      }
      const hidden = !visible(row);
      if (hidden && !options.collapsed) continue;
      const table = row.closest(tableSelector);
      const caption = table?.querySelector('caption') ?? row.closest('details')?.querySelector('summary');
      const name = table?.getAttribute('aria-label') || clean(caption?.textContent);
      const cells = [];
      let header = true;
      for (const cell of row.querySelectorAll(cellSelector)) {
        if (cell.closest(rowSelector) !== row) continue;
        header &&= cell.localName === 'th' || cell.getAttribute('role') === 'columnheader';
        const index = Number(cell.getAttribute('aria-colindex'));
        if (Number.isInteger(index) && index > cells.length + 1 && index <= 512) {
          while (cells.length < index - 1) cells.push(null);
        }
        if (!visible(cell) && !options.collapsed) cells.push(null);
        else cells.push(clean(cell.innerText || cell.textContent));
      }
      const activeHeading = trackHeadings ? headings.get(scope(row)) || null : null;
      const heading = options.report ? activeHeading : undefined;
      // A search returns clipped excerpts, so remember column titles, heading and full row cells.
      if (options.find && cells.length) {
        if (table) {
          if (header && cells.length > 1) headers.set(table, cells);
          else if (headers.has(table)) (notes.columns ??= {})[lines.length] = headers.get(table);
        }
        if (activeHeading || name) (notes.headings ??= {})[lines.length] = activeHeading || name;
        (notes.rows ??= {})[lines.length] = {table:name || undefined, cells};
      }
      if (cells.length) lines.push(JSON.stringify({table:name,id:row.id || row.getAttribute('aria-rowindex'),heading,hidden,cells}));
    }
    return lines.join('\n');
  }
  // Menus, tables of contents and link lists beside an article. An aside can also hold
  // a warning that belongs to the text, so it only counts when links make up most of it.
  function navigation(main) {
    const found = new Set();
    const linked = el => {
      const total = clean(el.innerText).length;
      let links = 0;
      for (const link of el.querySelectorAll('a[href]')) if (visible(link)) links += clean(link.innerText).length;
      return total > 0 && links * 2 > total;
    };
    for (const el of main.querySelectorAll('nav,[role=navigation],[role=doc-toc],aside,[role=complementary],ul,ol')) {
      if (!visible(el) || [...found].some(other => other.contains(el))) continue;
      if (el.matches('ul,ol')) {
        const links = Array.from(el.querySelectorAll('a[href]')).filter(visible);
        const words = links.map(link => clean(link.innerText)).join(' ');
        if (links.length < 2 || links.some(link => link.matches('[role=tab]') || !link.getAttribute('href').startsWith('#')) ||
            words !== clean(el.innerText)) continue;
        let top = el;
        for (let p = el.parentElement; p && p !== main && main.contains(p); p = p.parentElement) {
          const rest = clean(p.innerText).replace(words, '').trim();
          if (rest && !/^(?:on this page|in this article|(?:table of )?contents)$/i.test(rest)) break;
          top = p;
        }
        found.add(top);
      } else if (el.matches('nav,[role=navigation],[role=doc-toc]') || linked(el)) found.add(el);
    }
    return found;
  }
  // innerText cannot skip a descendant. Only the ancestors of a skipped block are
  // joined by hand, every other subtree keeps Chromium's own text layout.
  function without(main, parts) {
    let out = '', gap = 0;
    const put = text => {
      if (!text) return;
      if (out && gap) out = out.replace(/[ \n]+$/,'') + '\n'.repeat(gap);
      out += gap ? text.replace(/^\s+/,'') : text;
      gap = 0;
    };
    const visit = node => {
      for (const child of node.childNodes) {
        if (child.nodeType === 3) {
          const text = child.nodeValue.replace(/\s+/g,' ');
          if (text !== ' ' || !gap) put(text);
        }
        if (child.nodeType !== 1 || parts.has(child)) continue;
        const display = getComputedStyle(child).display;
        if (display === 'none') continue;
        const lines = /^(?:inline|contents)/.test(display) ? 0 : child.localName === 'p' ? 2 : 1;
        gap = Math.max(gap, lines);
        if (display === 'contents' || [...parts].some(part => child.contains(part))) visit(child);
        else put(child.innerText);
        gap = Math.max(gap, lines);
      }
    };
    visit(main);
    return out.trim();
  }
  const candidates = root.matches?.('main,article,[role=main]') ? [root] :
    Array.from(root.querySelectorAll('main,article,[role=main]')).filter(visible);
  // Skip a placeholder landmark containing only zero-width skeleton cells when visible text exists elsewhere.
  const main = candidates.find(hasVisibleText) ??
    (candidates.length && !hasVisibleText(root) ? candidates[0] : root);
  if (options.view === 'article') {
    if (!visible(main)) return '';
    if (main.nodeType === 11) return shadowText();
    const parts = navigation(main);
    if (!parts.size) return main.innerText || '';
    notes.excluded = {navigation_blocks:parts.size,still_in:'read without view'};
    return without(main, parts);
  }
  let heading = '';
  let link = '';
  // Keep the text between blocks too. Prices and conditions are often plain
  // text inside a div or span, with no paragraph tag to select.
  const headings = 'h1,h2,h3,h4,h5,h6,[role=heading]';
  const blocks = 'p,li,pre,blockquote';
  let represented;
  for (const node of walk(main)) {
    if (represented?.contains(node)) continue;
    represented = null;
    let content;
    if (node.nodeType === 3) {
      const owner = node.parentElement ?? main.host;
      content = clean(node.nodeValue);
      if (!content || !owner || owner.closest('script,style,noscript,template,textarea,select,option') || !visible(owner)) continue;
    } else if (node.matches(headings) && visible(node)) {
      heading = clean(node.innerText);
      const id = node.id || node.closest('section[id]')?.id;
      const url = node.ownerDocument?.URL ?? location.href;
      link = id && url !== 'about:srcdoc' ? url.split('#')[0] + '#' + encodeURIComponent(id) : '';
      represented = node;
      continue;
    } else if (node.matches(blocks) && !node.querySelector(blocks + ',' + headings) && visible(node)) {
      content = clean(node.innerText);
      represented = node;
    } else continue;
    if (content) lines.push([heading,link,content].filter(Boolean).join('\t'));
  }
  return lines.join('\n');
}
