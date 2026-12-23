// Read-only detector for common human-verification and anti-bot interstitials.
// Never interacts with, clicks, or attempts to solve any challenge.
(() => {
  const title = (document.title || '').trim();
  const has = selector => {
    try { return Boolean(document.querySelector(selector)); }
    catch { return false; }
  };
  if (
    has('iframe[src*="challenges.cloudflare.com"]') ||
    has('.cf-turnstile, [data-sitekey][class*="turnstile"]') ||
    has('#challenge-form, #challenge-running, #cf-challenge-running') ||
    (/^(?:just a moment|attention required)/i.test(title) &&
      (has('[class*="cf-"]') || /cloudflare/i.test(document.body?.innerText || '')))
  ) {
    return { detected: true, kind: 'cloudflare', signal: title || 'cloudflare challenge element' };
  }
  if (has('iframe[src*="hcaptcha.com"], .h-captcha')) {
    return { detected: true, kind: 'hcaptcha', signal: 'hCaptcha widget' };
  }
  if (has('iframe[src*="google.com/recaptcha"], iframe[src*="recaptcha.net"], .g-recaptcha')) {
    return { detected: true, kind: 'recaptcha', signal: 'reCAPTCHA widget' };
  }
  if (has('iframe[src*="captcha-delivery.com"], #dd-captcha')) {
    return { detected: true, kind: 'datadome', signal: 'DataDome challenge' };
  }
  if (has('#px-captcha, iframe[src*="perimeterx"]')) {
    return { detected: true, kind: 'perimeterx', signal: 'PerimeterX challenge' };
  }
  // Large documents are not verification-only interstitials. Avoid forcing
  // a layout and constructing their full innerText on every navigation.
  if (!document.body) return null;
  const nodes = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  let text = '';
  for (let node; (node = nodes.nextNode());) {
    if (node.parentElement?.closest('script,style,noscript,template,[hidden]')) continue;
    if (node.length + text.length >= 2500) return null;
    text += node.data + ' ';
  }
  text = text.trim();
  if (text.length > 0 && text.length < 2500) {
    const match = /\b(verify you are human|checking your browser|are you a robot|human verification|confirm you are human|press\s*&\s*hold)\b/i.exec(
      title + '\n' + text
    );
    if (match) {
      return { detected: true, kind: 'verification_interstitial', signal: match[1] };
    }
  }
  return null;
})()
