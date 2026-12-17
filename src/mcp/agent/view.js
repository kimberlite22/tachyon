// Optional read projections. Never expand a control or navigate the page.
(root, options, visible, labelOf) => {
  const clean = s => (s || '').replace(/\s+/g,' ').trim();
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
    const headings = options.report && new Map();
    const headingSelector = 'h1,h2,h3,h4,h5,h6,[role=heading]';
    const scope = el => el.closest('section,article,[role=tabpanel],[role=region]') ?? root;
    for (const row of root.querySelectorAll(headings ? rowSelector + ',' + headingSelector : rowSelector)) {
      if (headings && row.matches(headingSelector)) {
        if (visible(row)) headings.set(scope(row), clean(row.innerText).slice(0,160));
        continue;
      }
      const hidden = !visible(row);
      if (hidden && !options.collapsed) continue;
      const table = row.closest(tableSelector);
      const caption = table?.querySelector('caption') ?? row.closest('details')?.querySelector('summary');
      const name = table?.getAttribute('aria-label') || clean(caption?.textContent);
      const cells = [];
      for (const cell of row.querySelectorAll(cellSelector)) {
        if (cell.closest(rowSelector) !== row) continue;
        const index = Number(cell.getAttribute('aria-colindex'));
        if (Number.isInteger(index) && index > cells.length + 1 && index <= 512) {
          while (cells.length < index - 1) cells.push(null);
        }
        if (!visible(cell) && !options.collapsed) cells.push(null);
        else cells.push(clean(cell.innerText || cell.textContent));
      }
      const heading = headings ? headings.get(scope(row)) || null : undefined;
      if (cells.length) lines.push(JSON.stringify({table:name,id:row.id || row.getAttribute('aria-rowindex'),heading,hidden,cells}));
    }
    return lines.join('\n');
  }
  const main = root.matches('main,article,[role=main]') ? root :
    Array.from(root.querySelectorAll('main,article,[role=main]')).find(visible) ?? root;
  if (options.view === 'article') return visible(main) ? main.innerText || '' : '';
  let heading = '';
  let link = '';
  for (const block of main.querySelectorAll('h1,h2,h3,h4,h5,h6,[role=heading],p,li,pre,blockquote')) {
    if (!visible(block)) continue;
    const content = clean(block.innerText);
    if (block.matches('h1,h2,h3,h4,h5,h6,[role=heading]')) {
      heading = content;
      const id = block.id || block.closest('section[id]')?.id;
      link = id ? location.href.split('#')[0] + '#' + encodeURIComponent(id) : '';
    } else if (content && !block.querySelector('p,li,pre,blockquote')) {
      lines.push([heading,link,content].filter(Boolean).join('\t'));
    }
  }
  return lines.join('\n');
}
