// Shared by both wait paths, which already receive this file.
// Wait results keep ordinary query parameters in their original order and encoding.
// Filter the page and hash route independently so a safe route survives a sign-in redirect.
Object.assign(href => {
  const [page, ...rest] = href.split('#');
  const hash = rest.join('#');
  const result = {};
  const safe = part => {
    const at = part.indexOf('?');
    if (at < 0) return part;
    const kept = part.slice(at + 1).split('&').filter(pair => {
      const split = pair.indexOf('=');
      if (split <= 0) return false;
      try {
        const key = decodeURIComponent(pair.slice(0, split)).toLowerCase().replace(/[-_.]/g, '');
        const value = decodeURIComponent(pair.slice(split + 1));
        // Omit ambiguous keys, nested URLs, email addresses and opaque credentials.
        return /^[a-z0-9]+$/.test(key) &&
          !/token|secret|pass|auth|session|cookie|key|signature|credential|csrf|xsrf|nonce|code|email|phone|redirect|return|saml|^(state|next|sig|sid|jwt|pwd|otp|pin|ticket|url)$/.test(key) &&
          !/[@?&#=;%]|:\/\/|[a-z0-9_-]{32,}|^eyJ[\w-]*\./i.test(value);
      } catch {
        return false;
      }
    });
    const filtered = part.slice(0, at) + (kept.length ? '?' + kept.join('&') : '');
    if (filtered !== part) result.query_removed = true;
    return filtered;
  };
  result.url = safe(page);
  if (/[=&]|%(?:3d|26)/i.test(hash.split('?')[0])) result.fragment_removed = true;
  else if (hash) result.url += '#' + safe(hash);
  return result;
}, {
  // textContent needs no layout, so a wait reads innerText only when this could match.
  // Layout may collapse spaces or change case, so words are enough to look closer.
  mayContain(raw, text) {
    if (!raw) return false;
    if (raw.includes(text)) return true;
    const words = text.trim().split(/\s+/);
    if (words.length > 1 && words.every(word => raw.includes(word))) return true;
    const lower = raw.toLowerCase();
    return words.every(word => lower.includes(word.toLowerCase()));
  }
})
