// Return only a fixed reason code. Never send page text or the challenge URL.
(() => {
  const host = location.hostname.toLowerCase().replace(/\.$/, '');
  const title = document.title.trim();
  if (/^(www\.|sorry\.)?google\.com$/.test(host) && location.pathname.startsWith('/sorry/'))
    return 'unusual_traffic';
  if (/^consent\.(google|youtube)\.com$/.test(host)) return 'consent';
  const visible = el => el?.checkVisibility({visibilityProperty:true}) && el.getClientRects().length;
  const dialog = [...document.querySelectorAll('dialog[open],[role=dialog][aria-modal=true]')].find(visible);
  const text = (dialog || document.body)?.innerText?.slice(0, 2048).trim() || '';
  if (/unusual traffic from your computer network|^unusual traffic\b/i.test(text) ||
      /^unusual traffic\b/i.test(title)) return 'unusual_traffic';
  if (/^(captcha\b|security (check|verification)\b|verify (that )?you('re| are) (a )?human|are you a robot|human verification)/i.test(title) ||
      /^(captcha\b|verify (that )?you('re| are) (a )?human|please verify (that )?you|confirm you.re not a bot|complete the (captcha|puzzle)|drag the slider to)/i.test(text) ||
      visible(document.querySelector('#captcha-form,#captcha_container,#challenge-running,#verify-bar-box')))
    return 'verification';
  if (/^before you continue to (google|youtube)/i.test(title + ' ' + text) ||
      /^(before you continue to (google|youtube)|consent required\b)/i.test(text) ||
      (dialog && /accept (all )?cookies|we (use|value) cookies|consent to continue/i.test(text)))
    return 'consent';
  return null;
})()
