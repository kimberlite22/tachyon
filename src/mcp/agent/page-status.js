// Only report markers the caller requested. Never infer identity from a URL,
// cookie, page title, or sign-in link in a consent dialog.
a => {
  const visible = node => node.checkVisibility({opacityProperty:true,visibilityProperty:true}) &&
    node.getClientRects().length > 0;
  const find = css => {
    if (!css) return [];
    try { return Array.from(document.querySelectorAll(css)).filter(visible); }
    catch { throw Error('Invalid page status selector'); }
  };
  const outside = node => !node.closest('dialog,[role=dialog],[role=alertdialog],[aria-modal=true]');
  const yes = find(a.signed_in), no = find(a.signed_out);
  const positive = yes.some(outside), negative = no.some(outside);
  const result = {
    state:document.readyState,
    account:positive===negative ? 'unknown' : positive ? 'signed_in_marker' : 'signed_out_marker',
    dialog_sign_in:no.some(n=>!outside(n)),
  };
  if (a.sections) result.sections = find(a.sections).length;
  if (a.confirmation) result.confirmation = find(a.confirmation).length > 0;
  for (const key of ['consent','verification']) if (a[key]) result[key] = find(a[key]).length > 0;
  if (a.checkbox_label) {
    const normalize = s => (s || '').trim().replace(/\s+/g,' ');
    const expected = normalize(a.checkbox_label);
    const hits = find('input[type=checkbox],[role=checkbox],[role=switch]').filter(el => {
      const refs = el.getAttribute('aria-labelledby')?.split(/\s+/).map(id =>
        document.getElementById(id)?.textContent).join(' ');
      const label = refs || el.getAttribute('aria-label') ||
        Array.from(el.labels || []).filter(visible).map(l => l.innerText).join(' ') || el.innerText;
      return normalize(label) === expected;
    });
    result.checkbox_matches = hits.length;
    if (hits.length === 1) {
      const el = hits[0], aria = el.getAttribute('aria-checked');
      const checked = el.indeterminate || aria === 'mixed' ? null :
        typeof el.checked === 'boolean' ? el.checked : aria === 'true' ? true : aria === 'false' ? false : null;
      result.checkbox = {checked,disabled:el.matches(':disabled') || !!el.closest('[aria-disabled=true]')};
    }
  }
  if (a.current_handle) {
    const active = find(a.current_handle);
    const displayed = active.length===1 ? active[0].innerText?.trim() : '';
    result.handle_matches = /^@[^\s@]+$/.test(displayed ?? '') ?
      displayed.normalize('NFC').toLowerCase()===a.expected_handle.normalize('NFC').toLowerCase() : null;
  }
  return result;
}
