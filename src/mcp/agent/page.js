({op, args: a, cacheKey}, mask, search, view, report, extra, address) => {
  if (op === 'snapshot' && document.contentType === 'application/pdf' && a.within != null)
    throw Error('This scope belongs to an HTML document.');
  if (op === 'snapshot' && document.contentType === 'application/pdf')
    return {format:'PDF',view:'PDF document. Use read for text or capture with page for a PNG.',next:null};
  if (op === 'read') {
    if (document.contentType === 'application/pdf' && (a.revision != null || a.within != null))
      throw Error('This scope belongs to an HTML document. PDF reads use page numbers.');
    if (document.contentType === 'application/pdf') return {pdf:true};
    if (a.page != null || a.scan_limit != null) throw Error('This tab is not a PDF');
  }
  // IDs belong to one document. Never put attributes in the site's DOM or
  // resolve a stale ID to the element which happened to take its place.
  const key = Symbol.for('tachyon.page.v1');
  const state = window[key] ??= {
    prefix: crypto.getRandomValues(new Uint32Array(1))[0].toString(36),
    ids: new WeakMap(), refs: new Map(), next: 1, snapshots: new Map()
  };
  function id(el) {
    // The iframe element can outlive its document. A navigation needs a new
    // scope ID even when the element is still at the same DOM position.
    if (el.localName === 'iframe') {
      state.frameDocs ??= new WeakMap();
      const doc = el.contentDocument;
      if (state.frameDocs.has(el) && state.frameDocs.get(el)?.deref() !== (doc ?? undefined)) {
        state.refs.delete(state.ids.get(el));
        state.ids.delete(el);
      }
      state.frameDocs.set(el, doc ? new WeakRef(doc) : null);
    }
    if (!state.ids.has(el)) state.ids.set(el, state.prefix + '-' + state.next++);
    const value = state.ids.get(el);
    if (state.refs.size > 8000) state.refs.delete(state.refs.keys().next().value);
    state.refs.set(value, new WeakRef(el));
    return value;
  }
  const visCache = (op === 'snapshot' || op === 'read') ? new WeakMap() : null;
  const visible = el => {
    if (el?.nodeType === 11) el = el.host;
    if (!el) return false;
    if (visCache?.has(el)) return visCache.get(el);
    const shown = !!(el.checkVisibility({visibilityProperty: true}) && el.getClientRects().length > 0);
    visCache?.set(el, shown);
    return shown;
  };
  const current = el => {
    if (!el?.isConnected) return false;
    for (let doc = el.ownerDocument; doc && doc !== document;) {
      const frame = doc.defaultView?.frameElement;
      if (!frame?.isConnected || frame.contentDocument !== doc) return false;
      doc = frame.ownerDocument;
    }
    return el.localName !== 'iframe' ||
      state.frameDocs?.get(el)?.deref() === (el.contentDocument ?? undefined);
  };
  const resolve = ref => {
    const node = state.refs.get(ref)?.deref();
    if (!current(node)) return null;
    if (node.ownerDocument && node.ownerDocument !== document && op !== 'read' && op !== 'snapshot')
      throw Error('Frame references are for inspection. Their coordinates are local to the frame.');
    return node;
  };
  const normalize = s => (s ?? '').replace(/\s+/g,' ').trim();
  // The names an author gave an element, before falling back to what it shows.
  const explicitLabel = el => el.getAttribute('aria-label') ||
    el.getAttribute('aria-labelledby')?.split(/\s+/).map(key => (el.getRootNode?.() ?? document).getElementById(key)?.textContent).join(' ') ||
    el.labels?.[0]?.innerText || el.placeholder;
  const fullLabel = el => normalize(explicitLabel(el) || el.innerText || el.alt || el.title ||
    el.querySelector('img')?.alt);
  const labelOf = el => {
    const label = fullLabel(el);
    return label.length > 240 ? label.slice(0,239) + '…' : label;
  };
  const blockerName = hit => {
    const blocker = hit.closest('dialog,[role=dialog],[role=alertdialog],button,a[href],[role]') ?? hit;
    return (blocker.getAttribute('role') || blocker.localName) + ' ' + JSON.stringify(labelOf(blocker));
  };
  const boundary = a.within != null ? resolve(a.within) : null;
  if (a.within != null && !boundary) throw Error('Nested scope stale. Request a fresh parent snapshot.');
  const scopeRoot = boundary ? boundary.shadowRoot ??
    (boundary.localName === 'iframe' ? boundary.contentDocument : null) : document;
  if (!scopeRoot) throw Error('No open shadow root or same-origin frame is available at that ID.');
  const byId = a.element != null;
  const target = byId ? resolve(a.element) :
    a.selector != null ? scopeRoot.querySelector(a.selector) : null;
  if (byId && boundary && target && !scopeRoot.contains(target) && target.assignedSlot?.getRootNode() !== scopeRoot)
    throw Error('Element outside this nested scope.');
  const comparable = el => {
    if (!el?.isConnected || !visible(el) || el.disabled || el.readOnly ||
        el.getAttribute('aria-hidden') === 'true' ||
        /(?:^|\s)(?:current-password|new-password|one-time-code|cc-\S+)(?:\s|$)/i.test(el.autocomplete || '') ||
        (el.ownerDocument?.defaultView?.getComputedStyle(el).webkitTextSecurity || 'none') !== 'none') return false;
    return el.localName === 'textarea' || el.isContentEditable ||
      (el.localName === 'input' && /^(text|search|email|url|tel|number)$/.test(el.type));
  };
  // Internal follow-up to a successful fill, never an independent comparison tool.
  if (op === 'verify_edit') {
    if (!byId || !comparable(target)) return 'unknown';
    const actual = target.isContentEditable ? target.innerText : target.value;
    return actual === a.expected ? 'matched' : 'changed';
  }
  // Whether node is outer or sits below it, also across shadow roots.
  const inside = (outer, node) => {
    for (; node; node = node.parentNode ?? node.host) if (node === outer) return true;
    return false;
  };
  const deepActive = () => {
    let el = document.activeElement;
    while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
    return el;
  };
  const deepHit = (hit, x, y, done) => {
    while (hit?.shadowRoot && !done?.(hit)) {
      const deeper = hit.shadowRoot.elementFromPoint(x,y);
      if (!deeper || hit === deeper) break;
      hit = deeper;
    }
    return hit;
  };
  // A bounded field which says it was cut and never ends inside a surrogate pair.
  const cut = (key, text, max, withLength) => {
    if (text.length <= max) return {[key]: text};
    const end = /[\uD800-\uDBFF]/.test(text[max-1]) ? max - 1 : max;
    return {[key]: text.slice(0,end), [key + '_truncated']: true,
      ...(withLength && {[key + '_length']: text.length})};
  };
  if (extra) return extra({op, a, target, id, visible, fullLabel, resolve, cut, inside, deepActive, deepHit});
  const hasWaitText = (el, needle) => {
    if (!el) return false;
    const raw = needle ? el.textContent : null;
    if (raw != null && !address.mayContain(raw, needle)) return false;
    return !!el.innerText?.includes(needle);
  };
  if (op === 'wait') {
    const missing = [];
    if (a.text != null && !hasWaitText(document.body, a.text)) missing.push('text');
    if (a.url != null && !location.href.includes(a.url)) missing.push('url');
    if (a.selector != null && !visible(target)) missing.push('selector');
    if (a.text == null && a.url == null && a.selector == null && document.readyState !== 'complete')
      missing.push('page load');
    return {matched: !missing.length, ...(missing.length ? {missing} : {}), ...address(location.href)};
  }
  if (byId && !target?.isConnected)
    throw Error('Element missing or stale. Request a fresh snapshot.');
  if (a.selector != null && !target?.isConnected)
    throw Error('No element matches selector ' + JSON.stringify(a.selector));
  const root = target ?? scopeRoot.body ?? scopeRoot.documentElement ?? scopeRoot;
  const shadow = root.nodeType === 11;
  const frame = root.ownerDocument && root.ownerDocument !== document;
  // Follow assigned slot content only inside a requested shadow scope. Avoid
  // traversing the page's other component trees, non-rendered tags or display:none subtrees.
  const canSkipDisplayNone = typeof getComputedStyle === 'function';
  const skipSubtree = (walker, node) => {
    let last = node;
    while (last.lastChild) last = last.lastChild;
    walker.currentNode = last;
  };
  function* walk(parent, exhausted) {
    const walker = document.createTreeWalker(parent,5);
    for (let node=walker.nextNode(); node; node=walker.nextNode()) {
      if (exhausted?.()) return;
      if (node.nodeType === 1) {
        if (/^(?:script|style|noscript|template)$/.test(node.localName)) {
          skipSubtree(walker, node);
          continue;
        }
        const hasBox = typeof node.checkVisibility === 'function' ? node.checkVisibility() : visible(node);
        if (!hasBox && canSkipDisplayNone && getComputedStyle(node)?.display === 'none') {
          skipSubtree(walker, node);
          continue;
        }
      }
      if (shadow && node.localName === 'slot') {
        const assigned = node.assignedNodes({flatten:true});
        for (const child of assigned) {
          if (exhausted?.()) return;
          yield child;
          if (child.nodeType === 1) yield* walk(child, exhausted);
        }
        if (assigned.length) skipSubtree(walker, node);
      } else yield node;
    }
  }
  let renderedShadow;
  const shadowText = () => {
    if (renderedShadow != null) return renderedShadow;
    const parts = [];
    for (const node of walk(root)) {
      if (node.nodeType !== 3 || !node.nodeValue.trim()) continue;
      const owner = node.parentElement ?? root.host;
      if (!owner.closest('script,style,noscript,template,textarea,select,option') && visible(owner))
        parts.push(node.nodeValue);
    }
    return renderedShadow = parts.join('\n');
  };
  const offset = a.offset ?? 0;
  const limit = Math.min(50000, Math.max(1, a.limit ?? 12000));
  // Where a slice of up to size units ends, keeping a surrogate pair whole.
  const sliceEnd = (text, start, size) => {
    let end = Math.min(text.length, start + size);
    if (end < text.length && /[\uD800-\uDBFF]/.test(text[end-1])) end += end === start + 1 ? 1 : -1;
    return end;
  };
  if (op === 'read') {
    // What a view left out or knows about its rows, reported beside the text.
    const notes = {};
    // How a table is read, for the tables view and the plain search below.
    // tests.rs finds a tables read by the name rowSelector.
    const rowSelector = 'tr,[role=row]';
    const tables = {
      rows:rowSelector,
      all:'table,[role=table],[role=grid],[role=treegrid]',
      cells:'th,td,[role=cell],[role=gridcell],[role=rowheader],[role=columnheader]',
      headings:'h1,h2,h3,h4,h5,h6,[role=heading]',
      scope: el => el.closest('section,article,[role=tabpanel],[role=region]') ?? root,
      header: cell => cell.localName === 'th' || cell.getAttribute('role') === 'columnheader',
      name: (table, row) => table?.getAttribute('aria-label') ||
        normalize((table?.querySelector('caption') ?? row.closest('details')?.querySelector('summary'))?.textContent)
    };
    const blank = text => !text.replace(/[\s\u200b-\u200d\u2060\ufeff\u00ad]+/g, '').length;
    let value = view ? view(root, a, visible, fullLabel, shadowText, walk, notes, {normalize, blank, tables}) :
      shadow ? shadowText() : root.innerText ?? root.textContent;
    if (a.mask) value = mask(value);
    // Fingerprint the actual masked projection, not the surrounding page. These
    // are change markers, not authorization tokens. Never cache a page copy.
    const revision = () => {
      state.readScopes ??= new WeakMap();
      if (!state.readScopes.has(root)) state.readScopes.set(root, state.next++);
      const scope = JSON.stringify([cacheKey,state.prefix,state.readScopes.get(root),
        a.within,a.element,a.selector,a.view,!!a.collapsed,!!a.mask,a.find,a.context,a.report]);
      let x = 2166136261, y = 5381;
      for (const part of [scope,value]) {
        for (let i=0; i<part.length; i++) {
          const c = part.charCodeAt(i);
          x = Math.imul(x ^ c, 16777619);
          y = Math.imul(y, 33) + c | 0;
        }
      }
      return [value.length,x>>>0,y>>>0].map(n=>n.toString(36)).join('-');
    };
    const checked = a.revision != null ? revision() : null;
    if (checked != null && checked !== a.revision)
      return {changed:true,restart:0,revision:checked,next:null,total:value.length};
    const start = Math.min(offset, value.length);
    const end = sliceEnd(value, start, limit);
    const result = search ? search(value, a.find, a.context ?? 100, offset, limit, a.max_matches) :
      {text: value.slice(start, end), start, end, total: value.length,
        next: end < value.length ? end : null};
    if (result.next != null || checked != null || offset) result.revision = checked ?? revision();
    if (result.next != null) result.continue_with = {offset:result.next,revision:result.revision};
    if (checked != null) result.changed = false;
    if (notes.excluded) result.excluded = notes.excluded;
    const ROW_BUDGET = 2000;
    const boundRow = cells => {
      const out = [];
      let used = 0, truncated = false;
      for (const raw of cells) {
        if (out.length) used++;
        if (used > ROW_BUDGET) { truncated = true; break; }
        if (raw == null) { out.push(null); continue; }
        const text = a.mask ? mask(raw) : raw;
        if (used + text.length > ROW_BUDGET) {
          const room = Math.max(0, ROW_BUDGET - used);
          if (room > 0) out.push(text.slice(0, room) + '…');
          truncated = true;
          break;
        }
        out.push(text);
        used += text.length;
      }
      return {cells: out, truncated};
    };
    const attachRow = (match, heading, columns, rowCells, tableName) => {
      if (heading) match.heading = a.mask ? mask(heading) : heading;
      if (tableName && tableName !== heading) match.table = a.mask ? mask(tableName) : tableName;
      if (columns) match.columns = a.mask ? columns.map(cell => cell == null ? null : mask(cell)) : columns;
      if (match.cut && rowCells) {
        const bounded = boundRow(rowCells);
        match.row = bounded.cells;
        if (bounded.truncated) {
          match.row_truncated = true;
          match.row_budget = ROW_BUDGET;
        }
      }
    };
    if (search && (notes.columns || notes.headings || notes.rows)) {
      // Offsets only grow, so each newline is counted once. Masking never adds or
      // removes a line, so the row number still fits.
      let line = 0, newline = value.indexOf('\n');
      for (const match of result.matches) {
        while (newline !== -1 && newline < match.offset) {
          line++;
          newline = value.indexOf('\n', newline + 1);
        }
        const row = notes.rows?.[line];
        attachRow(match, notes.headings?.[line], notes.columns?.[line], row?.cells, row?.table);
      }
    } else if (search && !a.view && result.matches.some(m => m.cut) &&
        root.querySelector?.(tables.all)) {
      const headings = new Map(), headers = new Map(), tableRows = new Map();
      const lines = new Map();
      for (const match of result.matches) {
        if (!match.cut) continue;
        const start = value.lastIndexOf('\n', match.offset) + 1;
        const end = value.indexOf('\n', match.offset + match.length);
        const line = normalize(value.slice(start, end === -1 ? value.length : end));
        if (line) lines.set(match, line);
      }
      const wanted = new Set(lines.values());
      for (const el of root.querySelectorAll(tables.rows + ',' + tables.headings)) {
        if (el.matches(tables.headings)) {
          if (visible(el)) headings.set(tables.scope(el), normalize(el.innerText));
          continue;
        }
        if (!visible(el)) continue;
        const table = el.closest(tables.all);
        if (!table) continue;
        const cells = [];
        let header = true;
        for (const cell of el.querySelectorAll(tables.cells)) {
          if (cell.closest(tables.rows) !== el || !visible(cell)) continue;
          header &&= tables.header(cell);
          cells.push(normalize(cell.innerText || cell.textContent));
        }
        if (!cells.length) continue;
        if (header && cells.length > 1) headers.set(table, cells);
        const name = tables.name(table, el);
        const heading = headings.get(tables.scope(el)) || name || null;
        // A price alone can occur in several plans. Attach only a unique full-line match.
        const row = {heading, table: name || undefined, columns: header ? null : headers.get(table) ?? null, cells};
        const joined = cells.join(' ');
        const raw = el.innerText || '';
        for (const line of new Set([joined, raw].map(t => normalize(a.mask ? mask(t) : t)))) {
          if (wanted.has(line)) tableRows.set(line, tableRows.has(line) ? null : row);
        }
      }
      for (const [match, line] of lines) {
        const hit = tableRows.get(line);
        if (hit) attachRow(match, hit.heading, hit.columns, hit.cells, hit.table);
        else if (hit === null) match.row_ambiguous = true;
      }
    }
    if (!search && blank(value) && root.querySelectorAll) {
      let frames = 0, shadowRoots = 0;
      for (const el of root.querySelectorAll('*')) {
        if (el.localName === 'iframe' && visible(el)) frames++;
        if (el.shadowRoot && visible(el)) shadowRoots++;
      }
      if (frames || shadowRoots) result.uninspected = {frames, shadowRoots};
    }
    // An empty search of a projection is not an empty search of the page.
    if (search && view && !offset && !result.matches.length && result.next == null) {
      const all = shadow ? shadowText() : root.innerText ?? '';
      if (search(a.mask ? mask(all) : all, a.find, 0, 0, 50000, 1).matches.length)
        result.found_outside_view = true;
    }
    if (offset && checked == null) result.continuity = 'unchecked';
    if (!search && end - start > limit) result.extra_utf16_units = end - start - limit;
    if (a.limit != null && a.limit !== limit) result.effective_limit = limit;
    if (report) result.report = report(root, a.report, visible, a.mask ? mask : s => s, shadowText);
    result.scope = frame ? 'same-origin frame' : shadow ? 'open shadow root' : target ? 'element' : 'document';
    result.nested = 'separate';
    return result;
  }
  if (op === 'snapshot') {
    const rows = [];
    const dialogs = 'dialog,[role=dialog],[role=alertdialog],tp-yt-paper-dialog';
    const elements = 'a[href],button,input:not([type=hidden]),textarea,select,summary,dialog,tp-yt-paper-dialog,[role],[aria-label],[tabindex],[contenteditable=true],video,audio,iframe,h1,h2,h3,h4,h5,h6,p,li,pre,td,th,label';
    let size = 0, index = 0, next = null, frames = 0, shadowRoots = 0;
    const represented = new WeakSet(), named = new WeakMap();
    // Real controls keep their whole label. Any other element with a role, a label or a
    // tab stop is a container once it holds listed elements: those print its text.
    const atomic = 'a,button,input,textarea,select,summary,video,audio,iframe,[contenteditable=true],' +
      ['button','link','tab','option','menuitem','menuitemcheckbox','menuitemradio','checkbox','radio','switch',
        'textbox','searchbox','combobox','slider','spinbutton','heading','img'].map(role => '[role=' + role + ']').join(',');
    const heading = /^h[1-6]$/, block = /^(?:p|li|pre|td|th|label)$/;
    const container = el => el.childElementCount !== 0 && !el.matches(atomic) && !heading.test(el.localName) &&
      !!el.querySelector?.(block.test(el.localName) ? 'li,pre,table,h1,h2,h3,h4,h5,h6' : elements);
    const hasDialogs = !a.account_rows && !!root.querySelector?.(dialogs);
    let cutStart = false, cutEnd = false, timedOut = false;
    const budgetMs = 5000;
    const started = typeof performance === 'object' && typeof performance?.now === 'function' ? performance.now() : null;
    let visited = 0;
    const overBudget = () => {
      if (timedOut || next != null) return true;
      if (started == null || (++visited & 63) !== 0 || performance.now() - started < budgetMs) return false;
      timedOut = true;
      if (rows.length) next = index;
      return true;
    };
    const textRows = new WeakMap(), controls = new Map();
    const rememberText = (owner,row) => {
      if (owner && owner !== root && !textRows.has(owner)) textRows.set(owner,row);
    };
    // Keep the existing row cursor. Split exceptionally long rows at the page
    // budget so an offset can retrieve their tails, including a text-only scope.
    const append = text => {
      const line = a.mask ? mask(text) : text;
      for (let start = 0; start < line.length;) {
        const end = sliceEnd(line, start, limit);
        if (index++ >= offset) {
          const length = end - start + (rows.length ? 1 : 0);
          if (rows.length && size + length > limit) {
            next = index - 1;
            cutEnd = start > 0;
            return;
          }
          if (!rows.length) cutStart = start > 0;
          rows.push(line.slice(start,end));
          size += length;
        }
        start = end;
      }
    };
    // A link within this document only needs its fragment.
    const here = el => {
      const page = el.ownerDocument?.URL?.split('#')[0];
      return page && el.href?.startsWith?.(page + '#') ? el.href.slice(page.length) : el.href;
    };
    const add = el => {
      if (!visible(el)) return;
      const tag = el.localName;
      const kind = el.getAttribute('role') || (tag === 'input' ? el.type : tag);
      const account = a.account_rows && el.closest(a.account_rows);
      const hide = a.account_rows && (!account || !account.matches(':checked,[aria-current=page],[aria-current=true],[aria-selected=true],[aria-checked=true]'));
      const dialog = el.closest(dialogs);
      const outer = !a.account_rows && dialog !== el && container(el);
      let label, normText;
      if (hide) {
        label = '[masked]';
      } else if (outer) {
        label = normalize(el.getAttribute('aria-label') ||
          el.getAttribute('aria-labelledby') && fullLabel(el) || el.title);
      } else {
        const explicit = normalize(explicitLabel(el));
        if (explicit) {
          label = explicit;
        } else {
          normText = normalize(el.innerText);
          label = normText || normalize(el.alt || el.title || el.querySelector('img')?.alt);
        }
      }
      const interactive = !!el.shadowRoot || el.matches('a,button,input,textarea,select,summary,[role],[tabindex],[contenteditable=true],video,audio,iframe');
      if (!interactive && !label) return;
      if (outer && !label && !el.shadowRoot && /^(?:presentation|none|generic)$/.test(kind) &&
        !el.hasAttribute?.('tabindex')) return;
      if (!a.account_rows && !interactive) {
        for (let p = el.parentElement; p && p !== root.parentElement; p = p.parentElement)
          if (represented.has(p)) return;
        // A list item or cell that only wraps one control adds nothing to that control's row.
        const only = block.test(tag) && el.childElementCount !== 0 && el.querySelector?.(atomic);
        if (only && visible(only) && fullLabel(only) === label) return;
      }
      if (tag === 'iframe') frames++;
      if (!a.account_rows && label && !outer) {
        if (normText === undefined) {
          normText = el.textContent === '' ? '' : normalize(el.innerText);
        }
        if (label === normText) represented.add(el);
        else named.set(el, ' ' + label + ' ');
      }
      const flags = [];
      if (el.shadowRoot && !hide) flags.push('open-shadow');
      if (tag === 'iframe' && !hide) flags.push(el.contentDocument ? 'same-origin-frame' : 'frame-unavailable');
      for (const attr of ['checked','pressed','selected','expanded','current','busy','disabled']) {
        const attrValue = el.getAttribute('aria-' + attr);
        if (attrValue === 'true' || (attr === 'checked' && el.checked) ||
            (attr === 'disabled' && el.disabled) || (attr === 'selected' && el.selected)) flags.push(attr);
        else if (attrValue && !(attrValue === 'false' && /^(?:busy|disabled)$/.test(attr)))
          flags.push(attr + '=' + normalize(attrValue));
      }
      if (dialog && dialog !== el) flags.push('in-dialog');
      if (dialog === el && !a.account_rows) {
        const warning = normalize(el.innerText);
        if (warning && warning !== label) flags.push(warning);
        represented.add(el);
      }
      const parts = [interactive ? '['+id(el)+']' : '', kind, label, ...flags,
        !hide && tag === 'a' && (a.mask ? el.href?.split(/[?#]/)[0] : here(el))].filter(Boolean).join(' ');
      const before = rows.length;
      append(parts);
      if (a.account_rows || rows.length === before) return;
      if (!interactive && label) {
        rememberText(el,before);
        rememberText(el.parentElement,before);
      } else if (interactive && label) {
        const key = kind + '\n' + label;
        if (!controls.has(key)) controls.set(key,[]);
        controls.get(key).push(el);
      }
    };
    // A confirmation can be at the end of a long page. Keep its warning and
    // controls together ahead of background rows, without focusing the page.
    const first = new Set();
    const prioritize = el => {
      if (first.has(el)) return;
      first.add(el);
      add(el);
    };
    if (hasDialogs) {
      for (const dialog of root.querySelectorAll(dialogs)) {
        if (overBudget()) break;
        if (!visible(dialog) || dialog.closest('[aria-hidden=true],[inert]')) continue;
        prioritize(dialog);
        if (timedOut || next != null) break;
        for (const action of dialog.querySelectorAll('button,[role=button],input[type=button],input[type=submit]')) {
          if (overBudget()) break;
          prioritize(action);
          if (timedOut || next != null) break;
        }
        if (timedOut || next != null) break;
        for (const item of dialog.querySelectorAll(elements)) {
          if (overBudget()) break;
          prioritize(item);
          if (timedOut || next != null) break;
        }
        if (timedOut || next != null) break;
      }
    }
    if (!timedOut && next == null && (root.matches?.(elements) || root.shadowRoot)) add(root);
    if (!timedOut && next == null && !a.account_rows) {
      // Include visible facts in plain divs and spans, in document order.
      // A labelled control can have different visible text. Only suppress a
      // descendant when its rendered text was included by an ancestor.
      if (root.shadowRoot) shadowRoots++;
      for (const node of walk(root, overBudget)) {
        if (node.nodeType === 1) {
          if (node.shadowRoot && visible(node)) shadowRoots++;
          if (!first.has(node) && (node.shadowRoot || node.matches(elements))) add(node);
          continue;
        }
        const parent = node.parentElement ?? root.host;
        if (!parent || parent.closest?.('script,style,noscript,template,textarea,select,option')) continue;
        let p = parent;
        while (p && !represented.has(p) && p !== root) p = p.parentElement;
        if (represented.has(p)) continue;
        const value = normalize(node.nodeValue);
        if (!value) continue;
        let labelled = false;
        for (let q = parent; q && q !== root; q = q.parentElement) {
          // A button's visible words are already in its accessible name.
          if (named.get(q)?.includes(' ' + value + ' ')) { labelled = true; break; }
        }
        if (!labelled && visible(parent)) {
          const before = rows.length;
          append(value);
          if (rows.length !== before) {
            rememberText(parent,before);
            if (parent.matches('span,b,strong,em,small')) rememberText(parent.parentElement,before);
          }
        }
      }
    } else if (!timedOut && next == null) {
      for (const el of root.querySelectorAll(elements)) {
        if (overBudget()) break;
        add(el);
        if (next != null) break;
      }
    }
    if (!index && !timedOut && !a.account_rows && visible(root)) append(root.innerText || '');
    const scope = JSON.stringify([cacheKey, a.within, a.selector, a.element, offset, limit, !!a.mask, a.account_rows]);
    const previous = state.snapshots.get(scope);
    const old = previous?.rows;
    const revision = state.snapshotRevision = (state.snapshotRevision ?? 0) + 1;
    const meta = {next, revision};
    if (timedOut) {
      meta.partial = true;
      meta.stopped_reason = 'time_budget';
      meta.budget_ms = budgetMs;
      meta.scope_options = ['selector','element'];
    }
    if (frame) meta.frame = {references:'read and snapshot',coordinates:'frame-local'};
    if (next != null) {
      meta.continue_with = {offset:next};
      for (const key of ['selector','element','within','mask','account_rows']) if (a[key] != null) meta.continue_with[key] = a[key];
    }
    // The first or last row is only a piece of a longer one.
    if (cutStart) meta.first_row_continues_previous = true;
    if (cutEnd) meta.last_row_continues = true;
    if (a.within != null) meta.within = a.within;
    // Point to already returned, masked rows. Never use a hint to select a
    // control. Identical or unavailable context stays explicitly ambiguous.
    for (const group of controls.values()) {
      if (group.length < 2) continue;
      const hints = group.map(el => {
        for (let p = el.parentElement; p && p !== root; p = p.parentElement) {
          if (textRows.has(p)) return textRows.get(p);
        }
      });
      const counts = new Map();
      for (const row of hints) counts.set(rows[row],(counts.get(rows[row]) ?? 0)+1);
      meta.context_rows ??= {};
      group.forEach((el,i) => {
        const row = hints[i];
        meta.context_rows[id(el)] = row != null && counts.get(rows[row]) === 1 ? offset + row : null;
      });
    }
    if (frames || shadowRoots) meta.uninspected = {frames, shadowRoots};
    if (size > limit) meta.extra_utf16_units = size - limit;
    // A partial traversal cannot establish that unseen rows were deleted.
    if (timedOut) {
      state.snapshots.delete(scope);
      if (a.changes) meta.full_view_reason = 'time_budget';
      return {view:rows.join('\n'),...meta};
    }
    const hadSnapshots = state.snapshots.size > 0;
    state.snapshots.delete(scope);
    if (state.snapshots.size >= 12) state.snapshots.delete(state.snapshots.keys().next().value);
    state.snapshots.set(scope,{rows, revision});
    if (a.changes && old) {
      let start = 0, end = 0;
      while (start < rows.length && rows[start] === old[start]) start++;
      while (end < Math.min(rows.length,old.length)-start && rows.at(-1-end) === old.at(-1-end)) end++;
      return {fromRow:start, remove:old.length-start-end, insert:rows.slice(start, rows.length-end).join('\n'),
        base:previous.revision, ...meta};
    }
    // No baseline for this scope. Another one means the scope changed.
    if (a.changes) meta.full_view_reason = hadSnapshots ? 'scope_changed' : 'no_previous_snapshot';
    return {view:rows.join('\n'),...meta};
  }
  if (op === 'point') {
    if (!target && a.x != null && a.y != null) {
      if (a.scroll && !(a.x >= 0 && a.y >= 0 && a.x < innerWidth && a.y < innerHeight))
        throw Error(`Point outside the ${innerWidth} by ${innerHeight} viewport`);
      return {x:a.x,y:a.y};
    }
    if (!target) throw Error('Specify an element, selector or x and y');
    if (target.matches(':disabled')) throw Error('Element disabled');
    // A drag places both of its ends before the press, so the second must not move the first away.
    const scroll = a.scroll ?? 'center';
    if (scroll !== 'none') target.scrollIntoView({block:scroll,inline:scroll,behavior:'instant'});
    const probe = rect => {
      if (!rect || ![rect.left,rect.right,rect.top,rect.bottom].every(Number.isFinite) || rect.width <= 0 || rect.height <= 0) return null;
      const left = Math.max(0,rect.left), right = Math.min(innerWidth,rect.right);
      const top = Math.max(0,rect.top), bottom = Math.min(innerHeight,rect.bottom);
      if (right <= left || bottom <= top) return null;
      const x = (left+right)/2, y = (top+bottom)/2;
      // Stop at the target, so its own shadow tree still counts as a hit on it.
      const hit = deepHit(document.elementFromPoint(x,y), x, y, el => target.contains(el));
      return {x,y,hit};
    };
    const r = target.getBoundingClientRect();
    const first = probe(r);
    if (first?.hit && target.contains(first.hit)) return {x:first.x,y:first.y};
    let fallback = first;
    const rects = typeof target.getClientRects === 'function' ? target.getClientRects() : [];
    if (rects.length > 1) for (const box of rects) {
      const attempt = probe(box);
      if (!attempt) continue;
      if (attempt.hit && target.contains(attempt.hit)) return {x:attempt.x,y:attempt.y};
      if (!fallback?.hit && attempt.hit) fallback = attempt;
    }
    if (!fallback?.hit || r.width <= 0 || r.height <= 0) throw Error('Element hidden or outside the viewport');
    throw Error('Element covered by ' + blockerName(fallback.hit));
  }
  if (op === 'clip' || op === 'measure') {
    const r = target?.getBoundingClientRect();
    const {x,y,width,height} = r ? {x:r.x+scrollX,y:r.y+scrollY,width:r.width,height:r.height} : a.region;
    if (![x,y,width,height].every(Number.isFinite) || width<=0 || height<=0)
      throw Error('Invalid capture region');
    const pad = a.padding ?? 0;
    const left = pad ? Math.max(0,x-pad) : x, top = pad ? Math.max(0,y-pad) : y;
    const clip = {x:left,y:top,width:pad?x+width+pad-left:width,height:pad?y+height+pad-top:height,scale:1};
    if (clip.width<=0 || clip.height<=0 || clip.width*clip.height>16000000)
      throw Error('Invalid capture region or over 16 megapixels');
    if (op === 'clip') return clip;
    const viewport = {x:scrollX,y:scrollY,width:innerWidth,height:innerHeight,dpr:window.devicePixelRatio};
    if (left<scrollX || top<scrollY || left+clip.width>scrollX+innerWidth || top+clip.height>scrollY+innerHeight)
      throw Error('Stable capture needs the entire target and padding in view');
    return {viewport,clip,marker:target ? id(target) : state.prefix};
  }
  if (op === 'scroll') {
    (target ?? window).scrollBy({left:a.x??0,top:a.y??innerHeight*0.8,behavior:'instant'});
    return {x:target?.scrollLeft??scrollX,y:target?.scrollTop??scrollY};
  }
  if (op === 'video_frames') return view(target ?? document.querySelector('video'),a);
  if (op === 'media') {
    const el = target ?? document.querySelector('video,audio');
    if (!(el instanceof HTMLMediaElement)) throw Error('No matching video or audio element');
    if (a.seek != null) el.currentTime = a.seek;
    if (a.rate != null) el.playbackRate = a.rate;
    if (a.track != null) {
      if (!el.textTracks[a.track]) throw Error('Missing caption track');
      for (const track of el.textTracks) track.mode = track === el.textTracks[a.track] ? 'showing' : 'disabled';
    }
    return (async () => {
      if (a.playing === true) await el.play();
      if (a.playing === false) el.pause();
      return {time:el.currentTime, duration:el.duration, playing:!el.paused, playerMuted:el.muted, rate:el.playbackRate,
        ...await view(el, {}),tracks:Array.from(el.textTracks,t=>({label:t.label,language:t.language,mode:t.mode,
          cues:Array.from(t.activeCues??[],c=>c.text)}))};
    })();
  }
  if (!target) throw Error('Specify element or selector');
  if (op === 'select') {
    if (!(target instanceof HTMLSelectElement) || !Array.from(target.options).some(o=>o.value===a.value))
      throw Error('Select or option missing');
    target.value=a.value;
    for (const event of ['input','change']) target.dispatchEvent(new Event(event,{bubbles:true}));
    return target.value;
  }
  function replacement(original) {
    // Report where the target and every field with its ID or label are, never their values.
    const name = el => normalize(explicitLabel(el) || el.getAttribute('aria-placeholder') || el.title);
    const where = el => {
      const r = el.getBoundingClientRect();
      if (!visible(el) || r.width <= 0 || r.height <= 0) return {state:'hidden'};
      if (r.bottom <= 0 || r.right <= 0 || r.top >= innerHeight || r.left >= innerWidth) return {state:'offscreen'};
      const x = (Math.max(0,r.left)+Math.min(innerWidth,r.right))/2, y = (Math.max(0,r.top)+Math.min(innerHeight,r.bottom))/2;
      const scope = el.getRootNode(), hit = (scope.elementFromPoint ? scope : document).elementFromPoint(x,y);
      if (!hit || hit === el || el.contains(hit) || hit.contains(el)) return {state:'visible'};
      return {state:'covered', covered_by:blockerName(hit)};
    };
    const describe = el => ({element:id(el), ...where(el),
      disabled:!!el.disabled || el.getAttribute('aria-disabled') === 'true', read_only:!!el.readOnly});
    const label = name(original);
    const tree = original.getRootNode();
    const others = new Set(original.id ? tree.querySelectorAll('#' + CSS.escape(original.id)) : []);
    if (label) for (const el of tree.querySelectorAll('input:not([type=hidden]),textarea,' +
        '[contenteditable]:not([contenteditable=false]),[role=textbox],[role=searchbox],[role=combobox]'))
      if (name(el) === label) others.add(el);
    others.delete(original);
    const source = describe(original);
    const matches = [];
    let unique, eligible = 0;
    for (const el of others) {
      const other = name(el);
      const same_id = !!original.id && el.id === original.id;
      const same_label = !!label && other === label;
      const compatible = (same_id || same_label) && label === other &&
        (!el.id || !original.id || same_id) && el.localName === original.localName &&
        el.type === original.type && el.form === original.form && el.name === original.name &&
        el.getAttribute('autocomplete') === original.getAttribute('autocomplete') &&
        (el.localName === 'textarea' || el.isContentEditable ||
          (el.localName === 'input' && /^(text|search|email|url|tel|password|number)$/.test(el.type)));
      const info = {...describe(el),same_id,same_label,compatible};
      matches.push(info);
      if (compatible && !info.disabled && !info.read_only && (info.state === 'visible' || info.state === 'offscreen')) {
        eligible++;
        unique = el;
      }
    }
    // The preview size never affects the choice. Include every candidate in the
    // uniqueness check and put usable fields ahead of hidden copies.
    matches.sort((x,y) => (x.state === 'hidden') - (y.state === 'hidden') || y.compatible - x.compatible);
    const report = {target:{...source,label}, matches:matches.slice(0,8), match_count:matches.length,
      omitted_matches:Math.max(0,matches.length-8), eligible};
    const choice = source.state === 'hidden' && !source.disabled && !source.read_only && eligible === 1 ? unique : null;
    return {choice, report};
  }
  if (a.retry_from) {
    const original = resolve(a.retry_from);
    if (!original?.isConnected) throw Error('Original field is stale.');
    const {choice, report} = replacement(original);
    if (choice !== target) throw Error('Field changed before focus ' + JSON.stringify(report));
  }
  target.focus();
  const field = deepActive();
  // A host that delegates focus hands it to the field inside its shadow root.
  if (field !== target && !(target.shadowRoot?.delegatesFocus && inside(target, field))) {
    const {choice,report} = replacement(target);
    if (choice && a.retry !== false) return {focused:false, retry:id(choice), ...report};
    throw Error('Cannot focus element ' + JSON.stringify(report));
  }
  if (op === 'fill') {
    if (field.isContentEditable) getSelection().selectAllChildren(field);
    else if (field.select && !field.readOnly) field.select();
    else throw Error('Not an editable field');
  }
  if (deepActive() !== field || !target.isConnected) throw Error('Field changed while preparing input.');
  if (op === 'fill' && a.verify) return {field:comparable(field) ? id(field) : null};
  return true;
}
