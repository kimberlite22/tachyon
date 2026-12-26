// Tachyon page autofill script. Runs inside a private V8 closure per frame (main frame and
// cross-origin iframes such as Stripe Elements); exposes nothing on `window`.
(function (send) {
  'use strict';
  if (location.protocol !== 'http:' && location.protocol !== 'https:') {
    return { fill: function () { return { filled: [] }; }, activeRect: function () { return null; }, setPopup: function () {} };
  }

  let activeEl = null;
  let popupOpen = false;
  // An arrow key moved onto a row of the open popup, so Enter picks it instead of submitting.
  let popupMoved = false;
  // Tachyon is writing into the page: the focus and input events that causes are not the user's.
  let filling = false;
  let lastUsername = '';
  let lastUsernameAt = 0;
  // The last login, card and address reported, so one submission is not reported twice.
  const reported = { login: '', card: '', address: '' };
  // The page address whose login fields were reported.
  let loginSeenAt = '';
  // Inputs seen as password fields. A "show password" button turns them into text fields.
  const passwordInputs = new WeakSet();
  // A login that is only reported once its form goes away (see watchLogin).
  let watch = null;
  const WATCH_MS = 30000;

  const USERNAME_CACHE_KEY = '__tachyon_af_u';

  function emit(obj) {
    try {
      send(JSON.stringify(obj));
    } catch (_) {}
  }

  function collectElements(root, out) {
    if (!root) return;
    const nodes = root.querySelectorAll('input, select, textarea');
    for (let i = 0; i < nodes.length; i++) out.push(nodes[i]);
    const all = root.querySelectorAll('*');
    for (let i = 0; i < all.length; i++) {
      if (all[i].shadowRoot) collectElements(all[i].shadowRoot, out);
    }
  }

  function allFields() {
    const out = [];
    collectElements(document, out);
    return out;
  }

  function isPasswordInput(el) {
    if (!el || el.tagName !== 'INPUT') return false;
    if ((el.type || '').toLowerCase() === 'password') passwordInputs.add(el);
    return passwordInputs.has(el);
  }

  // The form or dialog `el` belongs to, looking out through shadow roots, or the document.
  function scopeOf(el) {
    for (let node = el; node && node.nodeType === 1; node = node.getRootNode().host) {
      const scope = node.form instanceof HTMLFormElement ? node.form : node.closest('form, dialog, [role="dialog"]');
      if (scope) return scope;
    }
    return document;
  }

  function isShown(el) {
    if (!el || !el.isConnected) return false;
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) return false;
    const cs = getComputedStyle(el);
    return cs.visibility !== 'hidden' && cs.display !== 'none' && cs.opacity !== '0';
  }

  function isVisible(el) {
    if (!el || !el.isConnected || el.disabled || el.readOnly) return false;
    if (el.tagName === 'INPUT') {
      const t = (el.type || 'text').toLowerCase();
      if (/^(hidden|submit|button|reset|image|checkbox|radio|file|range|color)$/.test(t)) return false;
    }
    return isShown(el);
  }

  function labelText(el) {
    const parts = [];
    if (el.name) parts.push(el.name);
    if (el.id) parts.push(el.id);
    if (el.placeholder) parts.push(el.placeholder);
    const aria = el.getAttribute('aria-label');
    if (aria) parts.push(aria);
    const stable = el.getAttribute('data-elements-stable-field-name') || el.getAttribute('data-testid') || el.getAttribute('data-field');
    if (stable) parts.push(stable);
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      for (const id of labelledBy.split(/\s+/)) {
        const node = document.getElementById(id);
        if (node && node.textContent) parts.push(node.textContent);
      }
    }
    if (el.labels && el.labels.length) {
      for (let i = 0; i < el.labels.length; i++) {
        if (el.labels[i].textContent) parts.push(el.labels[i].textContent);
      }
    } else if (el.id) {
      try {
        const lbl = document.querySelector('label[for="' + CSS.escape(el.id) + '"]');
        if (lbl && lbl.textContent) parts.push(lbl.textContent);
      } catch (_) {}
    }
    const wrap = el.closest && el.closest('label');
    if (wrap && wrap.textContent) parts.push(wrap.textContent);
    return parts.join(' ').toLowerCase().replace(/\s+/g, ' ').trim();
  }

  function autocompleteTokens(el) {
    const raw = (el.getAttribute('autocomplete') || '').toLowerCase().trim();
    return raw ? raw.split(/\s+/) : [];
  }

  function hasPasswordSibling(el) {
    const scope = el.form || (el.closest && el.closest('main, section, dialog, [role="dialog"], form')) || document;
    return passwordPeers(scope).length > 0;
  }

  function passwordPeers(scope) {
    return Array.from(scope.querySelectorAll('input')).filter(function (el) {
      return isPasswordInput(el) && isVisible(el);
    });
  }

  const NEW_HINT = /(new|neues|create|choose)/;
  const CURRENT_HINT = /(current|existing|old.?pass|[^a-z]old|aktuell|bisherig)/;
  const CONFIRM_HINT = /(confirm|repeat|re-?type|re-?enter|verify|again|bestätig|wiederhol)/;

  // Whether a password field without an autocomplete hint takes a new password or a saved one.
  function passwordField(el, hint) {
    if (NEW_HINT.test(hint)) return 'new-password';
    if (CURRENT_HINT.test(hint)) return 'password';
    const peers = passwordPeers(el.form || el.getRootNode());
    // "Confirm your password" on its own asks for the one the user has.
    if (CONFIRM_HINT.test(hint)) return peers.length > 1 ? 'new-password' : 'password';
    const next = peers[peers.indexOf(el) + 1];
    if (next && CONFIRM_HINT.test(labelText(next))) return 'new-password';
    if (peers.length === 1 && /(sign-?_?up|register|registrier)/.test(location.pathname.toLowerCase())) return 'new-password';
    return 'password';
  }

  function looksLikeLoginContext(el) {
    if (hasPasswordSibling(el)) return true;
    const path = (location.pathname + ' ' + document.title).toLowerCase();
    if (/(login|log-in|signin|sign-in|auth|account|anmelden|einloggen)/.test(path)) return true;
    const form = el.form || (el.closest && el.closest('form, main, dialog'));
    if (form) {
      const btns = form.querySelectorAll('button, input[type="submit"]');
      for (let i = 0; i < btns.length; i++) {
        const t = (btns[i].textContent || btns[i].value || '').toLowerCase();
        if (/(sign in|log in|continue|next|weiter|anmelden)/.test(t)) return true;
      }
    }
    return false;
  }

  function classify(el) {
    if (!el || (el.tagName !== 'INPUT' && el.tagName !== 'SELECT')) return null;
    if (el.tagName === 'INPUT') {
      const t = (el.type || 'text').toLowerCase();
      if (/^(hidden|submit|button|reset|image|checkbox|radio|file|range|color|search)$/.test(t)) return null;
    }
    const ac = autocompleteTokens(el);
    if (ac.includes('one-time-code')) return null;
    const hint = labelText(el);
    if (/(otp|one.?time|2fa|two.?factor|verification.?code|auth.?code|captcha|coupon|promo|voucher|gift.?card|discount|search|suche)/.test(hint)) {
      return null;
    }

    // 1. Explicit autocomplete tokens
    if (ac.includes('current-password')) return { category: 'password', field: 'password' };
    if (ac.includes('new-password')) return { category: 'password', field: 'new-password' };
    if (ac.includes('username')) return { category: 'password', field: 'username' };
    if (ac.includes('cc-number')) return { category: 'card', field: 'cc-number' };
    if (ac.includes('cc-csc')) return { category: 'card', field: 'cc-csc' };
    if (ac.includes('cc-exp-month')) return { category: 'card', field: 'cc-exp-month' };
    if (ac.includes('cc-exp-year')) return { category: 'card', field: 'cc-exp-year' };
    if (ac.includes('cc-exp')) return { category: 'card', field: 'cc-exp' };
    if (ac.includes('cc-name') || ac.includes('cc-given-name') || ac.includes('cc-family-name')) return { category: 'card', field: 'cc-name' };

    // 2. Password inputs
    const inputType = el.tagName === 'INPUT' ? (el.type || 'text').toLowerCase() : 'select';
    if (isPasswordInput(el) && !/(cvc|cvv|csc|security.?code|card.?code|prüfziffer|sicherheitscode)/.test(hint)) {
      return { category: 'password', field: passwordField(el, hint) };
    }

    // 3. Payment card heuristics (also covers Stripe/Adyen/Braintree iframes)
    if (/(card.?num|cc.?num|cardnumber|credit.?card.?num|debit.?card|kartennummer|\bpan\b)/.test(hint)) {
      return { category: 'card', field: 'cc-number' };
    }
    if (/(cvc|cvv|csc|security.?code|card.?code|prüfziffer|sicherheitscode)/.test(hint)) {
      return { category: 'card', field: 'cc-csc' };
    }
    if (/(exp.*month|card.*month|ablaufmonat)/.test(hint)) {
      return { category: 'card', field: 'cc-exp-month' };
    }
    if (/(exp.*year|card.*year|ablaufjahr)/.test(hint)) {
      return { category: 'card', field: 'cc-exp-year' };
    }
    if (/(expir|exp.?date|cardexpiry|mm\s*\/\s*yy|valid.?thru|gültig|ablaufdatum)/.test(hint)) {
      return { category: 'card', field: 'cc-exp' };
    }
    if (/(card.?holder|name.?on.?card|cc.?name|karteninhaber)/.test(hint)) {
      return { category: 'card', field: 'cc-name' };
    }

    // 4. Explicit address/contact autocomplete tokens
    if (ac.includes('email')) {
      return looksLikeLoginContext(el)
        ? { category: 'password', field: 'username' }
        : { category: 'address', field: 'email' };
    }
    if (ac.includes('street-address') || ac.includes('address-line1')) return { category: 'address', field: 'street' };
    if (ac.includes('address-line2')) return { category: 'address', field: 'street2' };
    if (ac.includes('address-level2')) return { category: 'address', field: 'city' };
    if (ac.includes('address-level1')) return { category: 'address', field: 'state' };
    if (ac.includes('postal-code')) return { category: 'address', field: 'postal-code' };
    if (ac.includes('country') || ac.includes('country-name')) return { category: 'address', field: 'country' };
    if (ac.includes('tel') || ac.includes('tel-national')) return { category: 'address', field: 'phone' };
    if (ac.includes('organization')) return { category: 'address', field: 'organization' };
    if (ac.includes('given-name')) return { category: 'address', field: 'given-name' };
    if (ac.includes('family-name')) return { category: 'address', field: 'family-name' };
    if (ac.includes('name')) return { category: 'address', field: 'name' };

    // 5. Username / login field heuristics
    if (el.tagName === 'INPUT' && (inputType === 'email' || inputType === 'text' || inputType === 'tel')) {
      if (hasPasswordSibling(el)) {
        if (inputType === 'email' || /(user|login|email|e-mail|account|handle|identifier|phone|benutzer|kennung)/.test(hint)) {
          return { category: 'password', field: 'username' };
        }
        // First visible text/email input right before a password field in the same form
        const scope = el.form || (el.closest && el.closest('form'));
        if (scope) {
          const inputs = Array.from(scope.querySelectorAll('input')).filter(isVisible);
          const pwIdx = inputs.findIndex(function (i) { return (i.type || '').toLowerCase() === 'password'; });
          const myIdx = inputs.indexOf(el);
          if (pwIdx > 0 && myIdx === pwIdx - 1) {
            return { category: 'password', field: 'username' };
          }
        }
      } else if (looksLikeLoginContext(el) && (inputType === 'email' || /(user.?name|login|email|e-mail|identifier|account|benutzer)/.test(hint))) {
        return { category: 'password', field: 'username' };
      }
    }

    // 6. Address / contact heuristics
    if (inputType === 'email' || /(\be-?mail\b)/.test(hint)) return { category: 'address', field: 'email' };
    if (inputType === 'tel' || /(phone|mobile|telefon|handy|\btel\b)/.test(hint)) return { category: 'address', field: 'phone' };
    if (/(address.?line.?2|apt|suite|unit|zusatz|adresszusatz)/.test(hint)) return { category: 'address', field: 'street2' };
    if (/(street|address.?line.?1|billing.?address|shipping.?address|straße|strasse|anschrift|adresse)/.test(hint)) return { category: 'address', field: 'street' };
    if (/(postal|zip.?code|\bzip\b|postleitzahl|\bplz\b)/.test(hint)) return { category: 'address', field: 'postal-code' };
    if (/(\bcity\b|town|locality|\bort\b|stadt)/.test(hint)) return { category: 'address', field: 'city' };
    if (/(\bstate\b|province|region|bundesland)/.test(hint)) return { category: 'address', field: 'state' };
    if (/(\bcountry\b|\bland\b)/.test(hint)) return { category: 'address', field: 'country' };
    if (/(company|organization|organisation|firma)/.test(hint)) return { category: 'address', field: 'organization' };
    if (/(first.?name|given.?name|vorname)/.test(hint)) return { category: 'address', field: 'given-name' };
    if (/(last.?name|family.?name|surname|nachname)/.test(hint)) return { category: 'address', field: 'family-name' };
    if (/(full.?name|your.?name|billing.?name|shipping.?name|recipient|\bname\b)/.test(hint)) return { category: 'address', field: 'name' };

    return null;
  }

  function rectOf(el) {
    const r = el.getBoundingClientRect();
    let x = r.left;
    let y = r.top;
    // Walk up same-origin parent iframes when accessible.
    let win = window;
    try {
      while (win !== win.top && win.frameElement) {
        const fr = win.frameElement.getBoundingClientRect();
        x += fr.left;
        y += fr.top;
        win = win.parent;
      }
    } catch (_) {}
    const topResolved = (win === window.top);
    return {
      x: Math.round(x),
      y: Math.round(y),
      w: Math.round(r.width),
      h: Math.round(r.height),
      dpr: window.devicePixelRatio || 1,
      top: topResolved
    };
  }

  function reportLoginFields() {
    const here = location.origin + location.pathname;
    if (here === loginSeenAt) return;
    loginSeenAt = here;
    emit({ type: 'login_fields' });
  }

  function findLoginFields() {
    const pws = document.querySelectorAll('input[type="password"]');
    for (let i = 0; i < pws.length; i++) {
      const info = isVisible(pws[i]) && classify(pws[i]);
      if (info && info.category === 'password') return reportLoginFields();
    }
  }

  function notifyFocus(el, force) {
    if (!isVisible(el)) return;
    const info = classify(el);
    if (!info) {
      if (popupOpen) emit({ type: 'blur' });
      return;
    }
    activeEl = el;
    if (info.category === 'password') reportLoginFields();
    const query = (el.tagName === 'INPUT' && info.field !== 'password' && info.field !== 'new-password')
      ? String(el.value || '')
      : '';
    emit({
      type: 'focus',
      category: info.category,
      field: info.field,
      query: query,
      max_length: el.maxLength > 0 ? el.maxLength : 0,
      force: !!force,
      rect: rectOf(el)
    });
  }

  function setNativeValue(el, value) {
    if (el.tagName === 'SELECT') {
      const want = String(value || '').trim().toLowerCase();
      if (!want) return false;
      const wantNoZero = want.replace(/^0+/, '');
      const opts = el.options;
      let match = -1;
      for (let i = 0; i < opts.length; i++) {
        const v = String(opts[i].value || '').trim().toLowerCase();
        const t = String(opts[i].textContent || '').trim().toLowerCase();
        if (v === want || t === want || v.replace(/^0+/, '') === wantNoZero) {
          match = i;
          break;
        }
      }
      if (match < 0 && want.length === 4 && /^\d{4}$/.test(want)) {
        const yy = want.slice(2);
        for (let i = 0; i < opts.length; i++) {
          const v = String(opts[i].value || '').trim();
          const t = String(opts[i].textContent || '').trim();
          if (v === yy || t === yy) { match = i; break; }
        }
      }
      if (match < 0) {
        for (let i = 0; i < opts.length; i++) {
          const t = String(opts[i].textContent || '').trim().toLowerCase();
          if (t && (t.startsWith(want) || want.startsWith(t))) { match = i; break; }
        }
      }
      if (match < 0) return false;
      el.selectedIndex = match;
      el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
      el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
      return true;
    }

    const str = String(value == null ? '' : value);
    activeEl = el;
    try { el.focus({ preventScroll: true }); } catch (_) {}
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const desc = Object.getOwnPropertyDescriptor(proto, 'value');
    if (desc && desc.set) {
      desc.set.call(el, str);
    } else {
      el.value = str;
    }
    try {
      el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'insertReplacementText', data: str }));
    } catch (_) {
      el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    }
    el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
    return true;
  }

  function formatExpiry(el, month, year) {
    const mm = String(month).padStart(2, '0');
    const yyyy = String(year);
    const yy = yyyy.slice(-2);
    const ph = (el.placeholder || '').toLowerCase();
    const max = el.maxLength;
    if (ph.includes('yyyy') || max >= 7) return mm + '/' + yyyy;
    if (ph.includes(' / ')) return mm + ' / ' + yy;
    return mm + '/' + yy;
  }

  function splitName(full) {
    const parts = String(full || '').trim().split(/\s+/).filter(Boolean);
    if (parts.length <= 1) return { first: parts[0] || '', last: '' };
    return { first: parts.slice(0, -1).join(' '), last: parts[parts.length - 1] };
  }

  function fill(payload) {
    if (!payload || !payload.kind) return { filled: [] };
    filling = true;
    try {
      return payload.kind === 'new-password' ? fillNewPassword(payload.password) : fillEntry(payload);
    } finally {
      filling = false;
    }
  }

  // Puts a generated password into the new password field and its confirmation, and reports it
  // at once: it exists nowhere else until it is saved.
  function fillNewPassword(password) {
    const target = activeEl && activeEl.isConnected ? activeEl : null;
    const root = target ? scopeOf(target) : document;
    const fields = [];
    collectElements(root, fields);
    let targets = fields.filter(function (el) {
      const info = isVisible(el) && isPasswordInput(el) && classify(el);
      return info && info.field === 'new-password';
    });
    if (!targets.length && isPasswordInput(target) && isVisible(target)) targets = [target];
    targets.forEach(function (el) { setNativeValue(el, password); });
    if (!targets.length) return { filled: [] };
    emit({ type: 'capture_password', origin: location.origin, username: readLogin(root).username, password: password });
    return { filled: ['password'] };
  }

  function fillEntry(payload) {
    const fields = allFields().filter(isVisible);
    const filled = [];
    const scope = (activeEl && activeEl.isConnected && activeEl.form) ? activeEl.form : null;

    // Prefer fields in the active form if present, otherwise all visible fields in this frame.
    const candidates = scope ? fields.filter(function (f) { return f.form === scope; }) : fields;
    const list = candidates.length ? candidates : fields;

    if (payload.kind === 'password') {
      // A form that asks for the old and a new password takes the saved one only as the old.
      const asksCurrent = list.some(function (el) {
        const info = classify(el);
        return info && info.field === 'password';
      });
      for (let i = 0; i < list.length; i++) {
        const el = list[i];
        const info = classify(el);
        if (!info) continue;
        if (info.category === 'password' && info.field === 'username' && payload.username != null && payload.username !== '') {
          if (setNativeValue(el, payload.username)) filled.push('username');
        } else if (info.category === 'password' && (info.field === 'password' || (info.field === 'new-password' && !asksCurrent)) && payload.password != null) {
          if (setNativeValue(el, payload.password)) filled.push('password');
        } else if (info.category === 'address' && info.field === 'email' && payload.username && payload.username.includes('@') && el === activeEl) {
          if (setNativeValue(el, payload.username)) filled.push('username');
        }
      }
      // Fallback: if focused element itself wasn't filled and it's a visible text/email/password input
      if (filled.length === 0 && activeEl && isVisible(activeEl)) {
        const t = (activeEl.type || '').toLowerCase();
        if (isPasswordInput(activeEl) && payload.password != null) {
          if (setNativeValue(activeEl, payload.password)) filled.push('password');
        } else if ((t === 'text' || t === 'email') && payload.username) {
          if (setNativeValue(activeEl, payload.username)) filled.push('username');
        }
      }
    } else if (payload.kind === 'card') {
      for (let i = 0; i < list.length; i++) {
        const el = list[i];
        const info = classify(el);
        if (!info) continue;
        if (info.field === 'cc-number' && payload.number) {
          if (setNativeValue(el, payload.number)) filled.push('cc-number');
        } else if (info.field === 'cc-name' && payload.holder) {
          if (setNativeValue(el, payload.holder)) filled.push('cc-name');
        } else if (info.field === 'cc-csc' && payload.cvc) {
          if (setNativeValue(el, payload.cvc)) filled.push('cc-csc');
        } else if (info.field === 'cc-exp' && payload.exp_month && payload.exp_year) {
          if (setNativeValue(el, formatExpiry(el, payload.exp_month, payload.exp_year))) filled.push('cc-exp');
        } else if (info.field === 'cc-exp-month' && payload.exp_month) {
          if (setNativeValue(el, String(payload.exp_month).padStart(2, '0'))) filled.push('cc-exp-month');
        } else if (info.field === 'cc-exp-year' && payload.exp_year) {
          if (setNativeValue(el, String(payload.exp_year))) filled.push('cc-exp-year');
        } else if (info.field === 'postal-code' && payload.billing_zip) {
          if (setNativeValue(el, payload.billing_zip)) filled.push('postal-code');
        }
      }
    } else if (payload.kind === 'address') {
      const nameParts = splitName(payload.full_name);
      const map = {
        'name': payload.full_name,
        'given-name': nameParts.first,
        'family-name': nameParts.last,
        'email': payload.email,
        'phone': payload.phone,
        'organization': payload.organization,
        'street': payload.street,
        'street2': payload.street2,
        'city': payload.city,
        'state': payload.state,
        'postal-code': payload.postal_code,
        'country': payload.country
      };
      for (let i = 0; i < list.length; i++) {
        const el = list[i];
        const info = classify(el);
        if (!info || info.category !== 'address') continue;
        const val = map[info.field];
        if (val && setNativeValue(el, val)) filled.push(info.field);
      }
    }
    return { filled: filled };
  }

  function rememberUsername(val) {
    const v = String(val || '').trim();
    if (!v || v.length > 256) return;
    lastUsername = v;
    lastUsernameAt = Date.now();
    try {
      sessionStorage.setItem(USERNAME_CACHE_KEY, JSON.stringify({ u: v, t: lastUsernameAt }));
    } catch (_) {}
  }

  function recallUsername() {
    if (lastUsername && Date.now() - lastUsernameAt < 120000) return lastUsername;
    try {
      const raw = sessionStorage.getItem(USERNAME_CACHE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (parsed && parsed.u && Date.now() - parsed.t < 120000) return parsed.u;
      }
    } catch (_) {}
    return '';
  }

  // The login typed into `root`: the new password where one is being set, or none while the new
  // password and its confirmation differ or are still missing.
  function readLogin(root) {
    const fields = [];
    collectElements(root, fields);
    const current = [];
    const fresh = [];
    let missingNew = false;
    let username = '';
    let email = '';
    let shownAs = '';
    let field = null;
    for (let i = 0; i < fields.length; i++) {
      const el = fields[i];
      const val = String(el.value || '');
      if (!isVisible(el)) {
        // The account a later step or a password change is for, which the user cannot edit there.
        if (val.trim() && el.tagName === 'INPUT' && !isPasswordInput(el)
            && (autocompleteTokens(el).includes('username') || (el.readOnly && el.type === 'email'))) {
          shownAs = shownAs || val.trim();
        }
        continue;
      }
      const info = classify(el);
      if (!info) continue;
      if (info.category === 'password' && info.field !== 'username') {
        if (info.field === 'new-password') {
          if (val.trim()) fresh.push(val); else missingNew = true;
        } else if (val.trim()) {
          current.push(val);
        }
        if (val.trim()) field = el;
      } else if (info.field === 'username') {
        username = username || val.trim();
      } else if (info.field === 'email') {
        email = email || val.trim();
      }
    }
    let password = '';
    if (fresh.length) {
      if (fresh.length < 2 || fresh[0] === fresh[1]) password = fresh[0];
    } else if (!missingNew || root === document) {
      // Without labels, a password change lists the old password first and the new one last.
      password = current[current.length - 1] || '';
    }
    return { username: username || shownAs || email, typed: username, password: password, field: field };
  }

  function reportLogin(login) {
    if (!login.password) return;
    unwatchLogin();
    const username = login.username || recallUsername();
    const key = username + '\n' + login.password;
    if (key === reported.login) return;
    reported.login = key;
    emit({ type: 'capture_password', origin: location.origin, username: username, password: login.password });
  }

  function unwatchLogin() {
    if (!watch) return;
    watch.observer.disconnect();
    clearTimeout(watch.timer);
    clearTimeout(watch.check);
    watch = null;
  }

  // A press on something that may or may not submit, such as an icon: the login is reported only
  // when its form goes away or the page is left. Nothing is observed at any other time.
  function watchLogin(root) {
    const login = readLogin(root);
    if (!login.password) return;
    unwatchLogin();
    const state = { login: login, check: 0, timer: 0, observer: null };
    function check() {
      state.check = 0;
      // A password field still on the page means the login failed, or never happened.
      if (watch === state && !isShown(login.field) && !passwordPeers(document).length) reportLogin(login);
    }
    state.observer = new MutationObserver(function () {
      if (!state.check) state.check = setTimeout(check, 100);
    });
    const what = { childList: true, subtree: true, attributes: true, attributeFilter: ['class', 'style', 'hidden', 'open'] };
    for (let node = login.field; node; node = node.getRootNode().host) state.observer.observe(node.getRootNode(), what);
    state.timer = setTimeout(unwatchLogin, WATCH_MS);
    watch = state;
  }

  // The browser refuses to submit a form with invalid fields.
  function refusesSubmit(scope) {
    return scope instanceof HTMLFormElement && !scope.noValidate && !scope.matches(':valid');
  }

  function captureLogin(root) {
    const login = readLogin(root);
    if (login.password) reportLogin(login);
    else if (login.typed) rememberUsername(login.typed);
  }

  function capturePayment(root) {
    const fields = [];
    collectElements(root, fields);
    let cardNumber = '';
    let cardHolder = '';
    let cardExp = '';
    let cardMonth = '';
    let cardYear = '';
    let cardCvc = '';
    const addr = {};

    for (let i = 0; i < fields.length; i++) {
      const el = fields[i];
      if (!isVisible(el)) continue;
      const val = String(el.value || '').trim();
      if (!val) continue;
      const info = classify(el);
      if (!info) continue;
      if (info.category === 'card') {
        if (info.field === 'cc-number' && !cardNumber) cardNumber = val;
        if (info.field === 'cc-name' && !cardHolder) cardHolder = val;
        if (info.field === 'cc-exp' && !cardExp) cardExp = val;
        if (info.field === 'cc-exp-month' && !cardMonth) cardMonth = val;
        if (info.field === 'cc-exp-year' && !cardYear) cardYear = val;
        if (info.field === 'cc-csc' && !cardCvc) cardCvc = val;
      } else if (info.category === 'address') {
        if (!addr[info.field]) addr[info.field] = val;
      }
    }

    if (cardNumber) {
      const digits = cardNumber.replace(/\D/g, '');
      if (digits.length >= 13 && digits.length <= 19) {
        let month = parseInt(cardMonth, 10) || 0;
        let year = parseInt(cardYear, 10) || 0;
        if ((!month || !year) && cardExp) {
          const m = cardExp.match(/(\d{1,2})\s*[\/\-]\s*(\d{2,4})/);
          if (m) {
            month = parseInt(m[1], 10) || 0;
            year = parseInt(m[2], 10) || 0;
          }
        }
        if (year > 0 && year < 100) year += 2000;
        const key = digits + '|' + month + '|' + year;
        if (key !== reported.card) {
          reported.card = key;
          emit({
            type: 'capture_card',
            origin: location.origin,
            number: digits,
            holder: cardHolder,
            exp_month: month,
            exp_year: year,
            cvc: cardCvc.replace(/\D/g, ''),
            billing_zip: addr['postal-code'] || ''
          });
        }
      }
    }
    if (addr.street && (addr.city || addr['postal-code'])) {
      const fullName = addr.name || [addr['given-name'], addr['family-name']].filter(Boolean).join(' ');
      const key = addr.street + '|' + (addr.city || '') + '|' + (addr['postal-code'] || '');
      if (key !== reported.address) {
        reported.address = key;
        emit({
          type: 'capture_address',
          origin: location.origin,
          full_name: fullName,
          email: addr.email || '',
          phone: addr.phone || '',
          organization: addr.organization || '',
          street: addr.street || '',
          street2: addr.street2 || '',
          city: addr.city || '',
          state: addr.state || '',
          postal_code: addr['postal-code'] || '',
          country: addr.country || ''
        });
      }
    }
  }

  function captureScope(root) {
    captureLogin(root);
    capturePayment(root);
  }

  document.addEventListener('focusin', function (e) {
    if (filling) return;
    const el = e.composedPath ? e.composedPath()[0] : e.target;
    if (el && (el.tagName === 'INPUT' || el.tagName === 'SELECT')) {
      notifyFocus(el, false);
    }
  }, true);

  document.addEventListener('mousedown', function (e) {
    const el = e.composedPath ? e.composedPath()[0] : e.target;
    if (el && (el.tagName === 'INPUT' || el.tagName === 'SELECT') && el === document.activeElement) {
      notifyFocus(el, true);
    }
  }, true);

  document.addEventListener('input', function (e) {
    if (filling) return;
    const el = e.composedPath ? e.composedPath()[0] : e.target;
    if (!el || el !== activeEl) return;
    const info = classify(el);
    if (info && info.category === 'password' && info.field === 'username') {
      rememberUsername(el.value);
    }
    // Someone typing a password wants neither a saved nor a suggested one.
    if (isPasswordInput(el) && el.value) {
      if (popupOpen) emit({ type: 'blur' });
    } else if (info) {
      notifyFocus(el, false);
    }
  }, true);

  document.addEventListener('keydown', function (e) {
    if (popupOpen && (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Escape' || (e.key === 'Enter' && popupMoved))) {
      if (e.key !== 'Enter' && e.key !== 'Escape') popupMoved = true;
      e.preventDefault();
      e.stopPropagation();
      emit({ type: 'key', key: e.key });
      return;
    }
    if (e.key !== 'Enter' || e.isComposing || e.repeat) return;
    if (popupOpen) emit({ type: 'blur' });
    // Pages that log in from script often see only this key: no submit event, no navigation.
    const el = e.composedPath ? e.composedPath()[0] : e.target;
    const info = el && el.tagName === 'INPUT' && classify(el);
    if (!info || info.category !== 'password') return;
    const scope = scopeOf(el);
    if (!refusesSubmit(scope)) captureLogin(scope);
  }, true);

  document.addEventListener('focusout', function () {
    setTimeout(function () {
      const cur = document.activeElement;
      if (!cur || (cur.tagName !== 'INPUT' && cur.tagName !== 'SELECT')) {
        activeEl = null;
        if (popupOpen) emit({ type: 'blur' });
      }
    }, 60);
  }, true);

  window.addEventListener('scroll', function () {
    if (popupOpen) emit({ type: 'blur' });
  }, { capture: true, passive: true });

  document.addEventListener('submit', function (e) {
    captureScope(e.target || document);
  }, true);

  const SUBMIT_TEXT = /(submit|sign.?in|log.?in|continue|next|pay|checkout|place.?order|complete|confirm|save|anmelden|weiter|bezahlen|bestellen)/;
  const OTHER_TEXT = /(show|hide|reveal|toggle|forgot|cancel|close|dismiss|\bback\b|generate|suggest|copy|passkey|(with|mit) (google|apple|facebook|github|microsoft)|anzeigen|verbergen|vergessen|abbrechen|schließen|zurück)/;
  const OTHER_NAME = /(close|cancel|dismiss|toggle|reveal|visib|show|eye)/;

  // The button, or whatever the page made to act as one, that a click landed on.
  function pressedControl(path) {
    let custom = null;
    for (let i = 0; i < path.length; i++) {
      const node = path[i];
      if (!node || node.nodeType !== 1) continue;
      if (node === document.body) break;
      if (node.matches('button, input[type="submit"], input[type="button"], input[type="image"], [role="button"], a')) return node;
      if (node.matches('input, select, textarea, label')) return null;
      if (getComputedStyle(node).cursor === 'pointer') custom = node;
    }
    return custom;
  }

  document.addEventListener('click', function (e) {
    const control = pressedControl(e.composedPath ? e.composedPath() : [e.target]);
    if (!control) return;
    const words = (control.tagName === 'INPUT' ? control.value : control.textContent) || '';
    const text = [words, control.getAttribute('aria-label'), control.title].join(' ').toLowerCase();
    // A link that leads away does not submit what was typed, and neither does a whole panel.
    if (control.tagName === 'A' && !/^(#|javascript:|$)/i.test(control.getAttribute('href') || '')) return;
    if (text.length > 200 || OTHER_TEXT.test(text)) return;
    const scope = scopeOf(control);
    const submits = control.type === 'submit' && control.form;
    if (submits || SUBMIT_TEXT.test(text)) {
      if (!submits || !refusesSubmit(control.form)) captureScope(scope);
      return;
    }
    const names = [control.id, control.getAttribute('class'), control.getAttribute('data-testid')].join(' ').toLowerCase();
    if (!OTHER_NAME.test(names)) watchLogin(scope);
  }, true);

  window.addEventListener('pagehide', function () {
    if (watch) reportLogin(watch.login);
    capturePayment(document);
  });

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', findLoginFields, { once: true });
  } else {
    findLoginFields();
  }
  window.addEventListener('load', findLoginFields, { once: true });

  function activeRect() {
    const el = document.activeElement;
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: Math.round(r.left), y: Math.round(r.top), w: Math.round(r.width), h: Math.round(r.height), dpr: window.devicePixelRatio || 1 };
  }

  return {
    fill: fill,
    activeRect: activeRect,
    setPopup: function (open) {
      popupOpen = !!open;
      popupMoved = false;
    }
  };
})
