// The scripts injected into a page before its own code. These run in a
// jsdom document, which is not a WebView2: they check the JavaScript
// contract (signals, the request firewall's decision, guards around a
// missing canvas), not native painting.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const { JSDOM } = require('jsdom');

const read = (where) => fs.readFileSync(path.join(__dirname, '..', where), 'utf8');
const GPC = read('src/privacy/gpc.js');
const FINGERPRINT = read('src/privacy/fingerprint.js');
const FIREWALL = read('src/privacy/request_firewall.js');

function page(t, url = 'https://news.test/article') {
  const { window } = new JSDOM('<!doctype html><html><body></body></html>', {
    url,
    runScripts: 'outside-only',
  });
  t.after(() => window.close());
  return window;
}

test('the privacy signals are visible to a page that asks', (t) => {
  const window = page(t);
  window.eval(GPC + '\ninstallPrivacySignals();');
  assert.equal(window.navigator.globalPrivacyControl, true);
  assert.equal(window.navigator.doNotTrack, '1');
  assert.equal(window.doNotTrack, '1');
});

test('the fingerprint report is a common machine, not this one', (t) => {
  const window = page(t);
  window.eval(
    'var CFG = {seed: 7, trackers: []};\n' +
      FINGERPRINT +
      '\ninstallFingerprintProtection(CFG);',
  );
  assert.ok(window.navigator.hardwareConcurrency >= 2);
  assert.ok(window.navigator.hardwareConcurrency <= 4);
  assert.ok([4, 6, 8].includes(window.navigator.deviceMemory));
});

test('the fingerprint seed is stable within a page', (t) => {
  const first = page(t);
  const second = page(t);
  const source =
    'var CFG = {seed: 7, trackers: []};\n' +
    FINGERPRINT +
    '\ninstallFingerprintProtection(CFG);';
  first.eval(source);
  second.eval(source);
  assert.equal(first.navigator.hardwareConcurrency, second.navigator.hardwareConcurrency);
  assert.equal(first.navigator.deviceMemory, second.navigator.deviceMemory);
});

test('a listed tracker is rejected by fetch, an unlisted host is not', async (t) => {
  const window = page(t);
  const calls = [];
  window.fetch = (input) => {
    calls.push(String(input));
    return Promise.resolve('network');
  };
  window.eval(FIREWALL + '\ninstallRequestFirewall({trackers: ["doubleclick.net"]});');

  await assert.rejects(
    window.fetch('https://stats.g.doubleclick.net/collect'),
    /Failed to fetch/,
  );
  assert.equal(await window.fetch('https://news.test/api'), 'network');
  assert.deepEqual(calls, ['https://news.test/api']);
});

test('the site the reader chose is never a third party to itself', async (t) => {
  const window = page(t, 'https://widgets.test/page');
  window.fetch = () => Promise.resolve('own');
  window.eval(FIREWALL + '\ninstallRequestFirewall({trackers: ["widgets.test"]});');
  assert.equal(await window.fetch('https://widgets.test/api'), 'own');
});

test('a tracker beacon is accepted without being sent', (t) => {
  const window = page(t);
  const sent = [];
  window.navigator.sendBeacon = (url) => {
    sent.push(String(url));
    return true;
  };
  window.eval(FIREWALL + '\ninstallRequestFirewall({trackers: ["doubleclick.net"]});');
  assert.equal(window.navigator.sendBeacon('https://stats.g.doubleclick.net/x', 'x'), true);
  assert.equal(window.navigator.sendBeacon('https://news.test/log', 'x'), true);
  assert.deepEqual(sent, ['https://news.test/log']);
});

test('a blocked XMLHttpRequest fails through its own error event', async (t) => {
  const window = page(t);
  window.eval(FIREWALL + '\ninstallRequestFirewall({trackers: ["doubleclick.net"]});');
  const request = new window.XMLHttpRequest();
  let errors = 0;
  request.addEventListener('error', () => {
    errors += 1;
  });
  request.open('GET', 'https://stats.g.doubleclick.net/x');
  request.send();
  await new Promise((done) => setTimeout(done, 20));
  assert.equal(errors, 1);
});

test('a blocked WebSocket refuses to connect', (t) => {
  const window = page(t);
  window.eval(FIREWALL + '\ninstallRequestFirewall({trackers: ["doubleclick.net"]});');
  assert.throws(
    () => new window.WebSocket('wss://stats.g.doubleclick.net/socket'),
    /WebSocket blocked/,
  );
});
