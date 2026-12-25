// Evaluated only while an agent is waiting for a particular view.
({selector, text, absent, url, selected, min_chars, label, scroll, stable_ms, count}, address) => {
  const visible = el => el?.checkVisibility({visibilityProperty:true}) && el.getClientRects().length > 0;
  const root = selector ? document.querySelector(selector) : document.body;
  const status = {...address(location.href), title:document.title, language:document.documentElement?.lang,
    state:document.readyState, matched:false};
  if (url && !location.href.includes(url)) return {...status, reason:'URL pending'};
  if (!root) return {...status, reason:'element missing'};
  if (scroll) root.scrollIntoView({block:'nearest', inline:'nearest', behavior:'instant'});
  if (!visible(root)) return {...status, reason:'element hidden'};
  if (selected) {
    const active = document.querySelector(selected);
    if (!visible(active) || !active.matches(':checked,[aria-checked=true],[aria-pressed=true],[aria-selected=true],[aria-current=page]'))
      return {...status, reason:'control not selected'};
  }
  if (text && !min_chars && root.textContent != null) {
    const raw = root.textContent;
    if (!raw) return {...status, reason:'text missing'};
    if (!raw.includes(text)) {
      const tokens = text.trim().split(/\s+/);
      const missing = tokens.length === 1
        ? !raw.toLowerCase().includes(tokens[0].toLowerCase())
        : !tokens.every(t => raw.includes(t)) &&
          !tokens.every(t => raw.toLowerCase().includes(t.toLowerCase()));
      if (missing) return {...status, reason:'text missing'};
    }
  }
  const content = (root.innerText ?? root.textContent ?? '').trim();
  // Skeleton tables often fill cells with zero-width spaces that should not satisfy min_chars.
  const visibleContent = content.replace(/[\u200b-\u200d\u2060\ufeff\u00ad]+/g, '').trim();
  status.chars = visibleContent.length;
  if (min_chars && visibleContent.length < min_chars)
    return {...status, reason:visibleContent ? 'text too short' : 'element empty'};
  if (text && !content.includes(text)) return {...status, reason:'text missing'};
  if (absent && content.includes(absent)) return {...status, reason:'old text still visible'};
  if (label) {
    const refs = root.getAttribute('aria-labelledby')?.split(/\s+/).map(key =>
      document.getElementById(key)?.textContent).join(' ');
    const name = (refs || root.getAttribute('aria-label') || root.labels?.[0]?.innerText ||
      root.alt || root.title || content).trim();
    if (name !== label && content !== label) return {...status, reason:'label pending'};
    status.matched_on = name === label && content === label ? 'both' : name === label ? 'label' : 'rendered';
    for (const [field, value] of [['label',name],['rendered',content]]) {
      if (value.length > 240) {
        status[field + '_truncated'] = true;
        status[field + '_length'] = value.length;
      }
      const end = value.length > 240 && /[\uD800-\uDBFF]/.test(value[239]) ? 239 : 240;
      status[field] = value.slice(0,end);
    }
  }
  if (count) {
    // Part of the view, so stable_ms also waits for the number to hold still.
    let items;
    try { items = document.querySelectorAll(count); }
    catch { throw Error('Invalid ready.count selector'); }
    status.count = Array.from(items).filter(visible).length;
  }
  if (stable_ms) {
    // Keep the text in the renderer. Only its change marker crosses the bridge.
    let hash = 0;
    for (let i = 0; i < content.length; i++) hash = (Math.imul(hash, 31) + content.charCodeAt(i)) | 0;
    status.marker = [performance.timeOrigin, hash];
  }
  return {...status, matched:true};
}
