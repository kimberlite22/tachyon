// Evaluated once when a check finishes waiting. Reports the final document and
// only the requested element, never other page text or password values.
({selector}) => {
  const navigation = performance.getEntriesByType('navigation')[0];
  const result = {url: location.href, hash: location.hash, title: document.title,
    status: navigation?.responseStatus || null};
  if (selector == null) return result;
  let matches;
  try { matches = document.querySelectorAll(selector); }
  catch { throw Error('Invalid check selector'); }
  const el = matches[0];
  const element = result.element = {count: matches.length, exists: !!el};
  if (!el) return result;
  element.visible = !!el.checkVisibility({visibilityProperty: true}) && el.getClientRects().length > 0;
  const text = (el.innerText ?? el.textContent ?? '').trim();
  const excerpt = (key, value) => {
    let end = 2000;
    if (value.length > end) {
      if (/[\uD800-\uDBFF]/.test(value[end - 1])) end--;
      element[key + '_truncated'] = true;
      element[key + '_length'] = value.length;
    }
    element[key] = value.slice(0, end);
  };
  excerpt('text', text);
  if (el.matches('input[type=password]')) element.value_hidden = true;
  else if (el.matches('input,textarea,select')) excerpt('value', String(el.value));
  const aria = el.getAttribute('aria-checked') ?? el.getAttribute('aria-pressed');
  if (el.matches('input[type=checkbox],input[type=radio]')) element.checked = el.indeterminate ? null : el.checked;
  else if (aria === 'true' || aria === 'false') element.checked = aria === 'true';
  else if (aria === 'mixed') element.checked = null;
  element.disabled = el.matches(':disabled') || !!el.closest('[aria-disabled=true]');
  return result;
}
