// Tachyon page autofill script. Runs inside a private V8 closure per frame (main frame and
// cross-origin iframes such as Stripe Elements); exposes nothing on `window`.
(function (send) {
  'use strict';
  if (location.protocol !== 'http:' && location.protocol !== 'https:') {
    return { fill: function () { return { filled: [] }; }, activeRect: function () { return null; }, setPopup: function () {} };
  }

  let activeEl = null;
  let popupOpen = false;
  let lastUsername = '';
  let lastUsernameAt = 0;
  let lastCapturedKey = '';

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

  function isVisible(el) {
    if (!el || !el.isConnected || el.disabled || el.readOnly) return false;
    if (el.tagName === 'INPUT') {
      const t = (el.type || 'text').toLowerCase();
      if (/^(hidden|submit|button|reset|image|checkbox|radio|file|range|color)$/.test(t)) return false;
    }
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) return false;
    const cs = getComputedStyle(el);
    return cs.visibility !== 'hidden' && cs.display !== 'none' && cs.opacity !== '0';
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
    const pws = scope.querySelectorAll('input[type="password"]');
    for (let i = 0; i < pws.length; i++) {
      if (isVisible(pws[i])) return true;
    }
    return false;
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
    if (inputType === 'password') {
      if (/(new|confirm|repeat|create|bestätig|wiederhol)/.test(hint)) {
        return { category: 'password', field: 'new-password' };
      }
      return { category: 'password', field: 'password' };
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

  function notifyFocus(el, force) {
    if (!isVisible(el)) return;
    const info = classify(el);
    if (!info) {
      if (popupOpen) emit({ type: 'blur' });
      return;
    }
    activeEl = el;
    const query = (el.tagName === 'INPUT' && info.field !== 'password' && info.field !== 'new-password')
      ? String(el.value || '')
      : '';
    emit({
      type: 'focus',
      category: info.category,
      field: info.field,
      query: query,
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
    const fields = allFields().filter(isVisible);
    const filled = [];
    const scope = (activeEl && activeEl.isConnected && activeEl.form) ? activeEl.form : null;

    // Prefer fields in the active form if present, otherwise all visible fields in this frame.
    const candidates = scope ? fields.filter(function (f) { return f.form === scope; }) : fields;
    const list = candidates.length ? candidates : fields;

    if (payload.kind === 'password') {
      for (let i = 0; i < list.length; i++) {
        const el = list[i];
        const info = classify(el);
        if (!info) continue;
        if (info.category === 'password' && info.field === 'username' && payload.username != null && payload.username !== '') {
          if (setNativeValue(el, payload.username)) filled.push('username');
        } else if (info.category === 'password' && (info.field === 'password' || info.field === 'new-password') && payload.password != null) {
          if (setNativeValue(el, payload.password)) filled.push('password');
        } else if (info.category === 'address' && info.field === 'email' && payload.username && payload.username.includes('@') && el === activeEl) {
          if (setNativeValue(el, payload.username)) filled.push('username');
        }
      }
      // Fallback: if focused element itself wasn't filled and it's a visible text/email/password input
      if (filled.length === 0 && activeEl && isVisible(activeEl)) {
        const t = (activeEl.type || '').toLowerCase();
        if (t === 'password' && payload.password != null) {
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

  function captureScope(root) {
    const fields = [];
    collectElements(root || document, fields);
    let username = '';
    let password = '';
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
      if (info.category === 'password') {
        if (info.field === 'username' && !username) username = val;
        if ((info.field === 'password' || info.field === 'new-password') && !password) password = val;
      } else if (info.category === 'card') {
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

    if (username && !password) {
      rememberUsername(username);
    }
    if (password) {
      const u = username || addr.email || recallUsername();
      const key = 'pw:' + location.origin + '|' + u + '|' + password.length;
      if (key !== lastCapturedKey) {
        lastCapturedKey = key;
        emit({ type: 'capture_password', origin: location.origin, username: u, password: password });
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
        const key = 'card:' + digits.slice(-4) + '|' + month + '|' + year;
        if (key !== lastCapturedKey) {
          lastCapturedKey = key;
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
      const key = 'addr:' + addr.street + '|' + (addr.city || '') + '|' + (addr['postal-code'] || '');
      if (key !== lastCapturedKey) {
        lastCapturedKey = key;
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

  document.addEventListener('focusin', function (e) {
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
    const el = e.composedPath ? e.composedPath()[0] : e.target;
    if (!el || el !== activeEl) return;
    const info = classify(el);
    if (info && info.category === 'password' && info.field === 'username') {
      rememberUsername(el.value);
    }
    if (info) notifyFocus(el, false);
  }, true);

  document.addEventListener('keydown', function (e) {
    if (!popupOpen) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Enter' || e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      emit({ type: 'key', key: e.key });
    }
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

  document.addEventListener('click', function (e) {
    const el = e.composedPath ? e.composedPath()[0] : e.target;
    const btn = el && el.closest && el.closest('button, input[type="submit"], [role="button"]');
    if (!btn) return;
    const t = ((btn.textContent || btn.value || '') + ' ' + (btn.type || '')).toLowerCase();
    if (/(submit|sign.?in|log.?in|continue|next|pay|checkout|place.?order|complete|confirm|save|anmelden|weiter|bezahlen|bestellen)/.test(t)) {
      captureScope(btn.form || document);
    }
  }, true);

  window.addEventListener('pagehide', function () {
    captureScope(document);
  });

  function activeRect() {
    const el = document.activeElement;
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: Math.round(r.left), y: Math.round(r.top), w: Math.round(r.width), h: Math.round(r.height), dpr: window.devicePixelRatio || 1 };
  }

  return {
    fill: fill,
    activeRect: activeRect,
    setPopup: function (open) { popupOpen = !!open; }
  };
})
