// Runs src/autofill/page.js in real same-origin frames and returns what went wrong, one line each.
// `source` is the script; `blank` is the address of an empty page on this origin.
async (source, blank) => {
  const wrong = [], runs = [];
  // Each case has a frame of its own, so they all run at once.
  const expect = (...given) => { runs.push(run(...given)); };
  const pause = ms => new Promise(done => setTimeout(done, ms));
  const field = (type, value = '', more = '') => `<input type="${type}" value="${value}" ${more}>`;

  async function open(html, path = '/login') {
    const frame = document.createElement('iframe');
    frame.style.cssText = 'width:600px;height:400px';
    frame.src = blank;
    await new Promise(done => { frame.onload = done; document.body.append(frame); });
    const w = frame.contentWindow, d = w.document, sent = [];
    w.history.replaceState(null, '', path);
    d.body.innerHTML = html;
    // Forms report their submission and stay where they are.
    d.addEventListener('submit', e => e.preventDefault());
    const api = w.eval(source)(text => sent.push(JSON.parse(text)));
    const $ = s => d.querySelector(s);
    return {
      api, d, w, sent, $,
      of: type => sent.filter(m => m.type === type),
      enter(s) {
        const e = new w.KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true, composed: true});
        $(s).dispatchEvent(e);
        return e.defaultPrevented;
      },
      arrow: s => $(s).dispatchEvent(new w.KeyboardEvent('keydown', {key: 'ArrowDown', bubbles: true, cancelable: true})),
      focus: s => $(s).dispatchEvent(new w.FocusEvent('focusin', {bubbles: true, composed: true})),
      close: () => frame.remove(),
    };
  }

  async function run(name, html, act, want, path) {
    const page = await open(html, path);
    try {
      await act(page);
      const got = page.of('capture_password').map(m => `${m.username}:${m.password}`);
      if (JSON.stringify(got) !== JSON.stringify(want)) wrong.push(`${name}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
    } catch (e) {
      wrong.push(`${name}: ${e.stack || e}`);
    } finally {
      page.close();
    }
  }

  const user = field('email', 'ann@a.test', 'id="u" name="email"');
  const login = user + field('password', 'pw one', 'id="p"');
  const change = more => '<form>' + field('password', 'old', 'autocomplete="current-password"')
    + field('password', 'fresh', 'id="n" autocomplete="new-password"')
    + field('password', more, 'autocomplete="new-password"') + '<button>Go</button></form>';

  expect('Enter without a form', `<div>${login}</div>`, p => p.enter('#p'), ['ann@a.test:pw one']);
  expect('Enter, then the submit event', `<form>${login}<button>Go</button></form>`,
    p => { p.enter('#p'); p.$('form').requestSubmit(); }, ['ann@a.test:pw one']);
  expect('a corrected password of the same length', `<div>${login}</div>`,
    p => { p.enter('#p'); p.$('#p').value = 'pw two'; p.enter('#p'); }, ['ann@a.test:pw one', 'ann@a.test:pw two']);
  expect('Enter while the form is incomplete', `<form>${login}<input required><button>Go</button></form>`,
    p => p.enter('#p'), []);
  expect('spaces around a password stay', `<div>${user}${field('password', ' pw ', 'id="p"')}</div>`,
    p => p.enter('#p'), ['ann@a.test: pw ']);

  expect('password change', change('fresh'), p => p.enter('#n'), [':fresh']);
  expect('password change with a wrong confirmation', change('other'), p => p.enter('#n'), []);
  expect('password change without labels',
    `<form>${field('password', 'old')}${field('password', 'fresh', 'id="n"')}${field('password', 'fresh')}</form>`,
    p => p.enter('#n'), [':fresh']);
  expect('password change with only the old one typed',
    `<form>${field('password', 'old', 'id="p" autocomplete="current-password"')}${field('password', '', 'autocomplete="new-password"')}</form>`,
    p => p.enter('#p'), []);
  expect('the hidden account of a password change',
    `<form><input type="text" autocomplete="username" value="ann" style="display:none">${field('password', 'fresh', 'id="n" autocomplete="new-password"')}</form>`,
    p => p.enter('#n'), ['ann:fresh']);
  expect('a password shown as text', `<div>${login}</div>`,
    p => { p.focus('#p'); p.$('#p').type = 'text'; p.enter('#p'); }, ['ann@a.test:pw one']);
  expect('a masked security code is no password',
    `<div>${field('password', '123', 'id="p" name="cvv"')}</div>`, p => p.enter('#p'), []);

  const icon = '<div role="button" id="go"><svg width="20" height="20"></svg></div>';
  expect('an icon that logs in', `<main>${login}${icon}</main>`,
    async p => { p.$('#go').click(); p.$('main').remove(); await pause(1500); }, ['ann@a.test:pw one']);
  expect('an icon that logs in by hiding the form', `<main>${login}${icon}</main>`,
    async p => { p.$('#go').click(); p.$('main').style.display = 'none'; await pause(1500); }, ['ann@a.test:pw one']);
  expect('a styled element that logs in', `<main>${login}<div id="go" style="cursor:pointer"><span id="in">Enter</span></div></main>`,
    async p => { p.$('#in').click(); p.$('main').remove(); await pause(1500); }, ['ann@a.test:pw one']);
  expect('an icon that leaves the form', `<main>${login}${icon}</main>`,
    async p => { p.$('#go').click(); p.$('main').title = 'x'; p.$('main').className = 'x'; await pause(1500); }, []);
  expect('a failed login that draws its form again', `<main>${login}${icon}</main>`,
    async p => { p.$('#go').click(); p.$('main').innerHTML = login; await pause(1500); }, []);
  expect('the page is left after an icon', `<main>${login}${icon}</main>`,
    p => { p.$('#go').click(); p.w.dispatchEvent(new p.w.Event('pagehide')); }, ['ann@a.test:pw one']);
  expect('the page is left without logging in', `<main>${login}<a href="/forgot" id="go">Forgot?</a></main>`,
    p => { p.$('#go').addEventListener('click', e => e.preventDefault()); p.$('#go').click(); p.w.dispatchEvent(new p.w.Event('pagehide')); }, []);
  for (const other of ['<button type="button" id="go">Show password</button>', '<button type="button" id="go" class="modal-close"></button>',
    '<button id="go" type="button" aria-label="Cancel"></button>', '<button id="go" type="button">Sign in with Google</button>']) {
    expect(other, `<form>${login}${other}</form>`,
      async p => { p.$('#go').click(); p.$('form').remove(); await pause(1500); }, []);
  }

  // The dropdown: Enter submits what was typed unless an arrow key chose a row.
  expect('Enter with the dropdown open', `<div>${login}</div>`, p => {
    p.focus('#p');
    p.api.setPopup(true);
    if (p.enter('#p')) throw new Error('Enter was kept from the page');
    if (!p.of('blur').length) throw new Error('the dropdown stayed open');
  }, ['ann@a.test:pw one']);
  expect('Enter on a chosen row', `<div>${login}</div>`, p => {
    p.focus('#p');
    p.api.setPopup(true);
    p.arrow('#p');
    if (!p.enter('#p') || p.of('key').length !== 2) throw new Error('Enter did not pick the row');
  }, []);

  // A generated password goes into the new field and its confirmation, and is offered at once.
  const signup = `<form>${user}${field('password', '', 'id="p" maxlength="16"')}${field('password', '', 'id="c" name="confirm"')}</form>`;
  expect('a generated password', signup, p => {
    p.focus('#p');
    const seen = p.of('focus').at(-1);
    if (seen.field !== 'new-password' || seen.max_length !== 16) throw new Error(JSON.stringify(seen));
    p.sent.length = 0;
    p.api.fill({kind: 'new-password', password: 'Strong-1'});
    if (p.$('#p').value !== 'Strong-1' || p.$('#c').value !== 'Strong-1') throw new Error('not in both fields');
    if (p.of('focus').length) throw new Error('filling opened the dropdown again');
  }, ['ann@a.test:Strong-1']);
  expect('a saved login leaves the new password alone', change(''), p => {
    p.$('#n').value = '';
    p.api.fill({kind: 'password', username: 'ann', password: 'saved'});
    const values = [...p.d.querySelectorAll('input')].map(i => i.value);
    if (values.join() !== 'saved,,') throw new Error(values.join());
  }, []);
  for (const [name, html, path, want] of [
    ['a login page has login fields', login, '/login', 1], ['a page without them does not', user, '/news', 0],
  ]) {
    expect(name, html, p => {
      if (p.of('login_fields').length !== want) throw new Error(JSON.stringify(p.sent));
    }, [], path);
  }
  for (const [html, path, want] of [
    [field('password', '', 'id="p"'), '/login', 'password'], [field('password', '', 'id="p"'), '/signup', 'new-password'],
    [field('password', '', 'id="p" aria-label="Confirm your password"'), '/sudo', 'password'],
  ]) {
    expect(path, html, p => {
      p.focus('#p');
      if (p.of('focus').at(-1).field !== want) throw new Error(JSON.stringify(p.sent));
    }, [], path);
  }
  await Promise.all(runs);
  return wrong;
}
