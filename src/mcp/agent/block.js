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
  // A title (or an article heading) mentioning CAPTCHA is not a wall.
  // Ignore invisible background widgets such as reCAPTCHA analytics.
  const challenge = [...document.querySelectorAll('iframe[src]')].some(frame => {
    if (!visible(frame)) return false;
    try {
      const url = new URL(frame.src);
      return (url.hostname === 'challenges.cloudflare.com' && url.pathname.startsWith('/cdn-cgi/challenge-platform/')) ||
        (/^(www\.)?(google\.com|recaptcha\.net)$/.test(url.hostname) && url.pathname.startsWith('/recaptcha/')) ||
        /^(newassets\.hcaptcha\.com|geo\.captcha-delivery\.com)$/.test(url.hostname);
    } catch { return false; }
  });
  if (challenge || document.querySelector('script[src*="/cdn-cgi/challenge-platform/"][src*="/orchestrate/"]') ||
      /\bsign in to confirm you['\u2019]re not a bot\b/i.test(text) ||
      /^(verify (that )?you('re| are) (a )?human|please verify (that )?you are (a )?human|confirm you.re not a bot|complete the (captcha|puzzle)|drag the slider to)/i.test(text) ||
      visible(document.querySelector('#captcha-form,#captcha_container,#challenge-running,#verify-bar-box')))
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
