// Evaluated once, after a wait has timed out.
(() => {
  const clip = s => {
    s = (s ?? '').replace(/\s+/g,' ').trim();
    return s.length > 100 ? s.slice(0,99) + '…' : s;
  };
  const headings = Array.from(document.querySelectorAll('h1,h2,h3,[role=heading]'))
    .filter(el => el.checkVisibility({visibilityProperty:true}) && el.getClientRects().length > 0)
    .map(el => clip(el.innerText)).filter(Boolean);
  const page = {document:document.readyState, title:clip(document.title), headings:headings.slice(0,8)};
  if (headings.length > 8) page.more_headings = headings.length - 8;
  return page;
})()
