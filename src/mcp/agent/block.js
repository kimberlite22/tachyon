// Return only a fixed reason code. Never send page text or the challenge URL.
(() => {
  // A ready selector can match before CEF reports load completion.
  const status = performance.getEntriesByType('navigation')[0]?.responseStatus;
  if (status === 429) return 'http_429';
  const host = location.hostname.toLowerCase().replace(/\.$/, '');
  const title = document.title.trim();
  if (/^(www\.|sorry\.)?google\.com$/.test(host) && location.pathname.startsWith('/sorry/'))
    return 'unusual_traffic';
  const visible = el => el?.checkVisibility({visibilityProperty:true}) && el.getClientRects().length;
  const dialog = [...document.querySelectorAll('dialog[open],[role=dialog][aria-modal=true]')].find(visible);
  const text = (dialog || document.body)?.innerText?.slice(0, 2048).trim() || '';
  if (/unusual traffic from your computer network/i.test(text)) return 'unusual_traffic';
  // Neither an embedded widget on an ordinary form nor a slider instruction
  // on its own means the site has stopped serving pages.
  const prompt = /^(?:please )?(?:verify (?:that )?you(?:['\u2019]re| are) (?:a )?human|confirm you['\u2019]re not a bot|complete the (?:captcha|puzzle)|drag the slider to (?:verify|prove|complete the puzzle))\b/i;
  const botLogin = /^sign in to confirm you['\u2019]re not a bot\b/i;
  const widget = () => [...document.querySelectorAll('iframe[src]')].some(frame => {
    if (!visible(frame)) return false;
    try {
      const url = new URL(frame.src);
      return (url.hostname === 'challenges.cloudflare.com' && url.pathname.startsWith('/cdn-cgi/challenge-platform/')) ||
        (/^(www\.)?(google\.com|recaptcha\.net)$/.test(url.hostname) && url.pathname.startsWith('/recaptcha/')) ||
        /^(newassets\.hcaptcha\.com|geo\.captcha-delivery\.com)$/.test(url.hostname);
    } catch { return false; }
  });
  const ordinaryForm = () => [...(dialog || document).querySelectorAll('form input:not([type=hidden]):not([type=submit]),form textarea')].some(visible);
  // Provider challenge pages can have no text or a localized prompt.
  if (document.querySelector('script[src*="/cdn-cgi/challenge-platform/"][src*="/orchestrate/"]') ||
      visible(document.querySelector('#captcha-form,#captcha_container,#challenge-running,#verify-bar-box')))
    return 'verification';
  const wall = () => dialog || status === 403 ||
    /^(captcha|security verification|just a moment|verify you are human)\b/i.test(title) ||
    (widget() && !ordinaryForm());
  if ((botLogin.test(text) && (dialog || text.length < 512) && !ordinaryForm()) ||
      (prompt.test(text) && wall()))
    return 'verification';
  // Login and permission failures apply to this document only. Check for
  // challenge providers and bot walls first, even on a 403 response.
  if (status === 403) return 'http_403';
  if (/^consent\.(google|youtube)\.com$/.test(host) ||
      /^before you continue to (google|youtube)/i.test(title + ' ' + text) ||
      /^(before you continue to (google|youtube)|consent required\b)/i.test(text) ||
      (dialog && /accept (all )?cookies|we (use|value) cookies|consent to continue/i.test(text)))
    return 'consent';
  return null;
})()
