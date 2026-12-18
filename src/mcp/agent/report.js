// Collect visible evidence in the same renderer task as the text. Do not infer a
// buyer's region from their language, or turn an ambiguous $ into a currency code.
(root, selectors, visible, redact, shadowText) => {
  const result = {currency_markers:[]};
  if (visible(root)) {
    const markers = new Set();
    const prices = /(?:\b(?:EUR|USD|GBP|CAD|AUD|JPY|INR|CHF|NZD|CNY|BRL|KRW)\b|[$€£¥₹₩])/g;
    const text = root.nodeType === 11 ? shadowText() : root.innerText || '';
    for (const match of text.matchAll(prices)) {
      markers.add(match[0]);
    }
    result.currency_markers = [...markers];
  }
  for (const [field, selector] of Object.entries(selectors)) {
    const labels = result[field] = [];
    for (const item of root.querySelectorAll(selector)) {
      if (!visible(item) || item.matches('input,textarea,[contenteditable=true],[aria-selected=false],[aria-pressed=false],[aria-checked=false]')) continue;
      const selected = item.localName === 'select' ? Array.from(item.selectedOptions, o => o.label) : [item.innerText];
      for (const text of selected) {
        const label = redact((text || '').replace(/\s+/g,' ').trim());
        if (!label) continue;
        if (labels.length === 16) { result.truncated = true; break; }
        if (label.length > 160) result.truncated = true;
        labels.push(label.slice(0,160));
      }
      if (labels.length === 16 && result.truncated) break;
    }
  }
  return result;
}
