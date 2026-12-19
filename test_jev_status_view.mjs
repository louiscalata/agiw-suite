import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const source = readFileSync(new URL('./web/components.js', import.meta.url), 'utf8');
const tick = () => new Promise(resolve => setTimeout(resolve, 20));

async function render(jev) {
  const els = {};
  const element = id => ({ id, textContent: '', disabled: false, title: '', addEventListener() {} });
  const document = { hidden: false, getElementById: id => (els[id] ||= element(id)), querySelector: () => null, addEventListener() {} };
  const components = { nisi: { integrity: 'verified', version: '0.2.1', entry: '/x/nisi.mjs' }, node: { found: true }, check: { state: 'not-run' } };
  const fetch = async path => {
    if (path === '/api/components') return { ok: true, status: 200, json: async () => components };
    if (path === '/api/components/jev') return { ok: true, status: 200, json: async () => jev };
    throw new Error('unexpected path ' + path);
  };
  const window = { addEventListener() {}, webkit: { messageHandlers: { monitor: { postMessage() {} } } } };
  vm.runInContext(source, vm.createContext({ document, window, fetch, AbortSignal, setTimeout: () => 1, clearTimeout() {}, console }));
  await tick();
  return els;
}

test('an unreadable Keychain is reported as unreadable, never as "Not configured"', async () => {
  const els = await render({ configured: false, state: 'unavailable', message: 'Secure Jev credential storage is unavailable.' });
  const text = els.jevStatus.textContent;
  assert.doesNotMatch(text, /Not configured/);
  assert.doesNotMatch(text, /Set up a connection/);
  assert.match(text, /Keychain/);
  assert.match(text, /unlock/i);
  assert.equal(els.jevCheck.disabled, true);
});

test('a missing key is still reported as "Not configured"', async () => {
  const els = await render({ configured: false, state: 'not-configured', message: 'Add a TypeSafe API key to enable the optional check.' });
  assert.match(els.jevStatus.textContent, /^Not configured\. Set up a connection/);
  assert.equal(els.jevCheck.disabled, true);
});

test('a saved key is still reported as saved', async () => {
  const els = await render({ configured: true, state: 'idle', message: 'Connection check has not been run.' });
  assert.equal(els.jevStatus.textContent, 'API key saved in Keychain.');
  assert.equal(els.jevCheck.disabled, false);
});
