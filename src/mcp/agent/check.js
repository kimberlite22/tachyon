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
  element.text = text.slice(0, 2000);
  if (text.length > 2000) element.text_truncated = true;
  if (el.matches('input[type=password]')) element.value_hidden = true;
  else if (el.matches('input,textarea,select')) element.value = String(el.value).slice(0, 2000);
  const aria = el.getAttribute('aria-checked') ?? el.getAttribute('aria-pressed');
  if (el.matches('input[type=checkbox],input[type=radio]')) element.checked = el.indeterminate ? null : el.checked;
  else if (aria === 'true' || aria === 'false') element.checked = aria === 'true';
  else if (aria === 'mixed') element.checked = null;
  element.disabled = el.matches(':disabled') || !!el.closest('[aria-disabled=true]');
  return result;
}
