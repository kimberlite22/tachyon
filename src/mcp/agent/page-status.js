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
  if (a.current_handle) {
    const active = find(a.current_handle);
    const displayed = active.length===1 ? active[0].innerText?.trim() : '';
    result.handle_matches = /^@[^\s@]+$/.test(displayed ?? '') ?
      displayed.normalize('NFC').toLowerCase()===a.expected_handle.normalize('NFC').toLowerCase() : null;
  }
  return result;
}
