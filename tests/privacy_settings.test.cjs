// Settings → Privacy: the five switches, and the one route each one
// drives. The page owns the labels; the app owns the answers.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const { JSDOM } = require('jsdom');

const read = (where) => fs.readFileSync(path.join(__dirname, '..', where), 'utf8');
const SETTINGS = read('src/shell/settings/settings.html');
const SETTINGS_JS = read('src/shell/settings/settings.js');

const KEYS = ['trackers', 'https', 'parameters', 'fingerprint', 'gpc'];

// jsdom cannot navigate, and this page reports every pick by navigating,
// so the location the script sees is a recorder.
function page(t) {
  const { window } = new JSDOM(SETTINGS, {
    url: 'http://cryo.localhost/settings',
    runScripts: 'outside-only',
  });
  t.after(() => window.close());
  const went = [];
  window.__loc = {
    get href() {
      return '/settings';
    },
    set href(where) {
      went.push(where);
    },
  };
  window.fetch = () => Promise.resolve({ json: () => Promise.resolve([]) });
  window.eval(`(function (location) { ${SETTINGS_JS} })(window.__loc)`);
  return { window, went };
}

const settle = () => new Promise((done) => setImmediate(done));

const state = (window, key) => {
  const button = window.document.getElementById('privacy-' + key);
  return {
    on: button.getAttribute('aria-checked'),
    text: button.querySelector('.switch-state').textContent,
    class: button.classList.contains('on'),
  };
};

test('every switch is on the page and starts off until the app answers', (t) => {
  const { window, went } = page(t);
  for (const key of KEYS) {
    assert.ok(window.document.getElementById('privacy-' + key), `no ${key} switch`);
    assert.deepEqual(state(window, key), { on: 'false', text: 'Off', class: false });
  }
  // The page asks for the truth once its handler exists.
  assert.ok(went.includes('/settings/privacy'));
});

test('the app push paints each switch and ignores rows it does not own', (t) => {
  const { window } = page(t);
  window.__cryo_privacy([
    { key: 'trackers', on: true },
    { key: 'https', on: false },
    { key: 'parameters', on: true },
    { key: 'fingerprint', on: true },
    { key: 'gpc', on: false },
    { key: 'telemetry', on: true },
  ]);
  assert.deepEqual(state(window, 'trackers'), { on: 'true', text: 'On', class: true });
  assert.deepEqual(state(window, 'https'), { on: 'false', text: 'Off', class: false });
  assert.deepEqual(state(window, 'parameters'), { on: 'true', text: 'On', class: true });
  assert.equal(window.document.getElementById('privacy-telemetry'), null);
});

test('a click asks the app for the opposite of what is painted', (t) => {
  const { window, went } = page(t);
  window.__cryo_privacy([{ key: 'trackers', on: true }]);
  window.document.getElementById('privacy-trackers').click();
  assert.equal(went.at(-1), '/settings/privacy/trackers/off');
  // The page does not move the switch itself: the app's next push is the
  // only thing that paints it, so a failed write cannot look applied.
  assert.equal(state(window, 'trackers').text, 'On');
});

test('every key the page sends is one the parser accepts', (t) => {
  const { window, went } = page(t);
  for (const key of KEYS) {
    window.document.getElementById('privacy-' + key).click();
    assert.equal(went.at(-1), '/settings/privacy/' + key + '/on');
  }
});

test('a malformed push is ignored rather than half painted', (t) => {
  const { window } = page(t);
  window.__cryo_privacy(null);
  window.__cryo_privacy('nope');
  window.__cryo_privacy([{ key: 'gpc', on: true }]);
  assert.deepEqual(state(window, 'trackers'), { on: 'false', text: 'Off', class: false });
  assert.deepEqual(state(window, 'gpc'), { on: 'true', text: 'On', class: true });
});

test('the privacy section sits beside the other settings sections', async (t) => {
  const { window } = page(t);
  await settle();
  const sections = [...window.document.querySelectorAll('h2')].map((h) => h.textContent);
  assert.ok(sections.includes('Privacy'));
  assert.ok(sections.includes('Search'));
  assert.ok(sections.includes('Downloads'));
});
