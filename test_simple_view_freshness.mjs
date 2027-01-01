import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const CLOCK = 1_700_000_000;
const source = readFileSync(new URL('./web/simple-view.mjs', import.meta.url), 'utf8')
  .replace("'/model-control-view.mjs'", JSON.stringify(new URL('./web/model-control-view.mjs', import.meta.url).href))
  .replace("'/monitor-store.mjs'", JSON.stringify(new URL('./web/monitor-store.mjs', import.meta.url).href));
const { mountSimpleView: mountStoredSimpleView } = await import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);

// Snapshot production is controlled through the store boundary; requests for controls stay in the view.
function mountSimpleView(options) {
  let state = {snapshot: null, snapshotStatus: {fresh: false, available: false}}, listener;
  const refresh = async () => {
    try {
      const reply = await options.fetch('/api/snapshot');
      const snapshot = reply.ok ? await reply.json() : null;
      const stamp = snapshot?.fullSampledAt ?? snapshot?.sampledAt, age = options.now() - stamp;
      state = {snapshot, snapshotStatus: {available: Boolean(snapshot), fresh: Number.isFinite(stamp) && age >= -1 && age <= 3}};
    } catch (_) { state = {...state, snapshotStatus: {fresh: false, available: false}}; }
    listener?.(state);
  };
  const store = options.store || {getState: () => state, subscribe(fn) { listener = fn; fn(state); return () => { listener = null; }; }, start: refresh};
  return mountStoredSimpleView({...options, store, setInterval(fn, ms) {
    return options.setInterval(ms === 1000 ? async () => { await refresh(); return fn(); } : fn, ms);
  }});
}

function element(document, tag) {
  const node = {
    tag, className: '', id: '', children: [], attrs: {}, listeners: {}, _text: '', dataset: {},
    setAttribute(name, value) { this.attrs[name] = value; if (name === 'id') this.id = value; },
    getAttribute(name) { return this.attrs[name]; },
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
    addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); },
    closest() { return null; },
  };
  Object.defineProperty(node, 'textContent', {
    get() { return node.children.length ? node.children.map(child => child.textContent || '').join('') : node._text; },
    set(value) { node._text = value; node.children = []; },
  });
  document.nodes.push(node);
  return node;
}

function documentFor() {
  const document = { nodes: [], documentElement: { dataset: {} }, body: { append() {} }, tick: null };
  document.createElement = tag => element(document, tag);
  document.addEventListener = () => {};
  document.removeEventListener = () => {};
  document.getElementById = id => document.nodes.find(node => node.id === id) || null;
  document.body.append = node => { document.bodyNode = node; };
  return document;
}

const windowFor = () => ({
  agiwPrefs: { view: 'simple' },
  webkit: { messageHandlers: { monitor: { postMessage() {} } } },
  addEventListener() {},
});

function model(name = 'Example') {
  return {
    id: 'instance-1', name, host: 'mac', source: 'lms-ps', state: 'idle', queued: 0, loaded: true,
    modelKey: 'example', instanceId: 'instance-1', loadedInstanceIds: ['instance-1'],
  };
}

function snapshot(name = 'Example', extra = {}) {
  return {
    demo: false, sampledAt: CLOCK, fullSampledAt: CLOCK,
    sources: [{ id: 'lmstudio-api', state: 'live' }],
    modelControl: { supported: true, reason: '' },
    memory: { availablePercent: 40 },
    models: [model(name)],
    ...extra,
  };
}

const ok = body => ({ ok: true, json: async () => body });
const rejected = () => ({ ok: false, status: 503, json: async () => ({ status: 'starting' }) });
const flush = async () => { for (let i = 0; i < 8; i++) await new Promise(resolve => setImmediate(resolve)); };

function unloadButton(body) {
  const walk = node => [node, ...(node.children || []).flatMap(walk)];
  return walk(body).find(node => node.tag === 'button' && /^Unload /.test(node.textContent || ''));
}

function mount(fetch) {
  const document = documentFor();
  const posts = [];
  mountSimpleView({
    window: { ...windowFor(), webkit: { messageHandlers: { monitor: { postMessage: message => posts.push(message) } } } },
    document, fetch, now: () => CLOCK,
    setInterval(fn) { document.tick = fn; return 1; },
    clearInterval() {},
  });
  return { document, posts };
}

test('the face opens on Overview unless simple was saved', async () => {
  const opened = documentFor();
  mountSimpleView({
    window: { agiwPrefs: {}, webkit: { messageHandlers: { monitor: { postMessage() {} } } }, addEventListener() {} },
    document: opened, fetch: async () => rejected(), now: () => CLOCK,
    setInterval() { return 1; }, clearInterval() {},
  });
  await flush();
  assert.equal(opened.documentElement.dataset.view, 'advanced');
  const saved = documentFor();
  mountSimpleView({
    window: windowFor(),
    document: saved, fetch: async () => rejected(), now: () => CLOCK,
    setInterval() { return 1; }, clearInterval() {},
  });
  await flush();
  assert.equal(saved.documentElement.dataset.view, 'simple');
  assert.match(saved.bodyNode.textContent, /Inventory unknown/);
  assert.doesNotMatch(saved.bodyNode.textContent, /Unload /);
});

test('destroy removes the view listener and ignores queued swaps and late events', () => {
  const document = documentFor(), window = windowFor(), listeners = new Map();
  window.addEventListener = (type, fn) => listeners.set(type, fn);
  window.removeEventListener = (type, fn) => { if (listeners.get(type) === fn) listeners.delete(type); };
  let swap;
  document.documentElement.classList = {add() {}, remove() {}};
  document.startViewTransition = fn => { swap = fn; return {}; };
  const view = mountStoredSimpleView({window, document, store: {subscribe: () => () => {}, start() {}},
    setInterval: () => 1, clearInterval() {}});
  document.bodyNode.remove = () => {};
  const onView = listeners.get('agiw:view');
  onView({detail: 'advanced'});
  view.destroy();
  swap();
  assert.equal(document.documentElement.dataset.view, 'simple');
  assert.equal(listeners.has('agiw:view'), false);
  document.documentElement.dataset.view = 'advanced';
  swap = null;
  onView({detail: 'simple'});
  assert.equal(swap, null);
  assert.equal(document.documentElement.dataset.view, 'advanced');
});

test('compact unload selects the idle alias regardless of its catalog row order', async () => {
  const { models } = JSON.parse(readFileSync(
    new URL('./monitor-app/Tests/Fixtures/control-inventory.json', import.meta.url), 'utf8',
  ));
  for (const [order, rows] of [
    ['catalog first', models],
    ['instance first', [...models].reverse()],
  ]) {
    const sample = snapshot('Example', { models: rows });
    const { document } = mount(async path => path === '/api/snapshot' ? ok(sample) : ok({ status: 'idle' }));
    await flush();
    const button = unloadButton(document.bodyNode);
    assert.equal(button?.textContent, 'Unload alias-1', order);
    button.listeners.click[0]();
    assert.match(document.bodyNode.textContent, /vendor\/model-q4 · instance alias-1/);
  }
});

test('compact unload binds both identities and submits only once after confirmation', async () => {
  const sample = snapshot(), writes = [];
  const view = mount(async (path, options) => {
    if (path === '/api/snapshot') return ok(sample);
    if (options.method === 'POST') writes.push(JSON.parse(options.body));
    return ok({status: 'idle'});
  });
  await flush();
  const body = view.document.bodyNode;
  const click = label => body.children[1].children.find(node => node.textContent === label).listeners.click[0];
  const review = () => unloadButton(body).listeners.click[0]();
  review();
  click('Cancel')();
  assert.doesNotMatch(body.textContent, /Unloading stops it/);
  review();
  const old = click('Confirm action');
  sample.models[0].modelKey = 'second';
  await view.document.tick(); await flush();
  assert.match(body.textContent, /cancelled.*model/i);
  await old();
  review();
  const changed = click('Confirm action');
  Object.assign(sample.models[0], {id: 'new', instanceId: 'new', loadedInstanceIds: ['new']});
  await changed();
  assert.match(body.textContent, /cancelled.*instance/i);
  assert.deepEqual(writes, []);
  review();
  const confirm = click('Confirm action');
  await Promise.all([confirm(), confirm()]);
  assert.deepEqual(writes, [{action: 'unload', modelId: 'new', modelKey: 'second'}]);
});

test('a rejected snapshot withdraws an eligible unload', async () => {
  let mode = 'eligible';
  const calls = [];
  const view = mount(async path => {
    calls.push(String(path));
    if (path === '/api/snapshot') return mode === 'eligible' ? ok(snapshot()) : rejected();
    return ok({ status: 'idle' });
  });
  await flush();
  const button = unloadButton(view.document.bodyNode);
  assert.ok(button);
  button.listeners.click[0]();
  assert.match(view.document.bodyNode.textContent, /Unloading stops it/);
  assert.deepEqual(calls.filter(path => path.startsWith('POST')), []);
  mode = 'reject';
  view.document.tick();
  await flush();
  assert.equal(unloadButton(view.document.bodyNode), undefined);
  assert.match(view.document.bodyNode.textContent, /Inventory unknown/);
  assert.match(view.document.bodyNode.textContent, /Control is unavailable/);
});

test('a rejected control reply keeps the new snapshot and withdraws unload', async () => {
  let controlOk = true;
  let label = 'First';
  let memory = 40;
  const view = mount(async path => {
    if (path === '/api/snapshot') return ok(snapshot(label, { memory: { availablePercent: memory } }));
    return controlOk ? ok({ status: 'idle' }) : rejected();
  });
  await flush();
  assert.equal(unloadButton(view.document.bodyNode).textContent, 'Unload First');
  controlOk = false;
  label = 'Second';
  memory = 55;
  view.document.tick();
  await flush();
  assert.equal(unloadButton(view.document.bodyNode), undefined);
  assert.match(view.document.bodyNode.textContent, /Control is unavailable/);
  assert.match(view.document.bodyNode.textContent, /55% available/);
  assert.doesNotMatch(view.document.bodyNode.textContent, /Unload /);
});

test('an empty or schema-invalid control reply does not enable unload', async () => {
  const replies = [{}, { status: '' }, { status: 'error' }, { status: 1 }, { status: null }, { message: 'ok' }, []];
  for (const reply of replies) {
    const view = mount(async path => path === '/api/snapshot' ? ok(snapshot()) : ok(reply));
    await flush();
    assert.equal(unloadButton(view.document.bodyNode), undefined, JSON.stringify(reply));
    assert.match(view.document.bodyNode.textContent, /Control is unavailable/);
    assert.match(view.document.bodyNode.textContent, /Loaded/);
    assert.doesNotMatch(view.document.bodyNode.textContent, /No local model/);
  }
});

test('an isolated generating instance counts as activity without selecting its namesake', async () => {
  const extra = {
    models: ['a', 'b'].map(id => ({ id, modelKey: id, host: 'mac', loaded: false, state: 'unloaded' })),
    localInstanceObservations: [{ ...model(), id: 'a', instanceId: 'a', modelKey: 'b', state: 'generating', ageSeconds: 0 }],
    sources: [{ id: 'lmstudio-api', state: 'live' }, { id: 'lms-ps', state: 'live' }],
    machines: [{ host: 'mac', trust: 'local', state: 'up', modelsComplete: true, loadedCount: 1, busyCount: 1 }],
  };
  for (const data of [extra, { ...extra, machines: [] }, { ...extra, localInstanceObservations: [] }]) {
    const view = mount(async path => ok(path === '/api/snapshot' ? snapshot('Example', data) : { status: 'idle' }));
    await flush();
    const state = view.document.nodes.findLast(node => node.className === 'sv-model-state');
    assert.match(state.textContent, /Loaded.*active/i);
    assert.equal(unloadButton(view.document.bodyNode), undefined);
  }
});

test('unknown inventory does not claim that no model is loaded', async () => {
  const cases = [
    [{ models: [{ id: 'mystery' }] }, /Model state unknown/],
    [{ models: [{ id: 'mystery', state: 'unknown', loaded: null }] }, /Model state unknown/],
    [{ models: [{ id: 'mystery', state: 'unknown', loaded: true }] }, /Model state unknown/],
    [{ models: [{ id: 'mystery', loaded: true }] }, /Model state unknown/],
    [{ models: [], localInstanceObservations: [{ ...model(), state: 'generating', ageSeconds: 4 }] }, /Model state unknown/],
    [{ models: [{ id: 'mystery', state: 'stale', loaded: true }] }, /Model state unknown/],
    [{ models: null }, /Model state unknown/],
    [{ sampledAt: CLOCK - 30, fullSampledAt: CLOCK - 30, models: [] }, /Model state unknown/],
  ];
  for (const [extra, pattern] of cases) {
    const view = mount(async path => path === '/api/snapshot' ? ok(snapshot('Example', extra)) : ok({ status: 'idle' }));
    await flush();
    assert.equal(unloadButton(view.document.bodyNode), undefined, JSON.stringify(extra));
    assert.match(view.document.bodyNode.textContent, pattern);
    assert.doesNotMatch(view.document.bodyNode.textContent, /No local model/);
  }
  const empty = mount(async path => path === '/api/snapshot' ? ok(snapshot('Example', { models: [] })) : ok({ status: 'idle' }));
  await flush();
  assert.equal(unloadButton(empty.document.bodyNode), undefined);
  assert.match(empty.document.bodyNode.textContent, /No local model/);
  const unloaded = { id: 'gone', host: 'mac', loaded: false, state: 'unloaded' };
  const allUnloaded = mount(async path => path === '/api/snapshot' ? ok(snapshot('Example', { models: [unloaded, { ...unloaded, id: 'gone-2', state: 'idle' }] })) : ok({ status: 'idle' }));
  await flush();
  assert.equal(unloadButton(allUnloaded.document.bodyNode), undefined);
  assert.match(allUnloaded.document.bodyNode.textContent, /No local model/);
  const loaded = mount(async path => path === '/api/snapshot' ? ok(snapshot()) : ok({ status: 'failed' }));
  await flush();
  assert.equal(unloadButton(loaded.document.bodyNode).textContent, 'Unload Example');
  assert.match(loaded.document.bodyNode.textContent, /Loaded/);
});

test('a malformed row keeps the inventory unknown in either order', async () => {
  const unloaded = { id: 'gone', host: 'mac', loaded: false, state: 'unloaded' };
  const unknown = { id: 'mystery', state: 'unknown', loaded: null };
  const malformed = ['row', 1, null];
  const lists = [
    [null, unloaded],
    [unloaded, null],
    [unknown, unloaded],
    [unloaded, unknown],
    [malformed[0], unloaded],
    [unloaded, malformed[1]],
    [null, model('Beside')],
    [model('Beside'), null],
  ];
  for (const models of lists) {
    const view = mount(async path => path === '/api/snapshot' ? ok(snapshot('Example', { models })) : ok({ status: 'idle' }));
    await flush();
    assert.equal(unloadButton(view.document.bodyNode), undefined, JSON.stringify(models));
    assert.match(view.document.bodyNode.textContent, /Model state unknown/);
    assert.doesNotMatch(view.document.bodyNode.textContent, /No local model/);
  }
});

test('demo, non-live, stale, and undated samples do not offer unload', async () => {
  const cases = [
    [{ demo: true }, /sample data/],
    [{ sources: [{ id: 'lmstudio-api', state: 'unavailable' }] }, /isn't answering/],
    [{ sampledAt: CLOCK - 30, fullSampledAt: CLOCK - 30 }, /stale/],
    [{ sampledAt: undefined, fullSampledAt: undefined }, /Control is unavailable/],
  ];
  for (const [extra, pattern] of cases) {
    const view = mount(async path => path === '/api/snapshot' ? ok(snapshot('Example', extra)) : ok({ status: 'idle' }));
    await flush();
    assert.equal(unloadButton(view.document.bodyNode), undefined, JSON.stringify(extra));
    assert.match(view.document.bodyNode.textContent, pattern);
  }
});

test('a pending control refresh is serialized while store updates keep rendering', async () => {
  let hold = false, finish, controls = 0;
  const view = mount(path => {
    if (path === '/api/snapshot') return Promise.resolve(ok(snapshot(hold ? 'Newest' : 'Seed')));
    controls++;
    return hold ? new Promise(resolve => { finish = resolve; }) : Promise.resolve(ok({status: 'idle'}));
  });
  await flush();
  assert.equal(unloadButton(view.document.bodyNode).textContent, 'Unload Seed');
  hold = true;
  view.document.tick();
  view.document.tick();
  await flush();
  assert.equal(controls, 2, 'one pending control read despite repeated refreshes');
  assert.equal(unloadButton(view.document.bodyNode).textContent, 'Unload Newest', 'a pending control read cannot hide a newer snapshot');
  finish(rejected());
  await flush();
  assert.equal(unloadButton(view.document.bodyNode), undefined);
});

test('the status ModelControl sends after a confirmed operation keeps the compact view answering', async () => {
  const reply = { status: 'succeeded', operationId: 'abc', action: 'unload', modelId: 'instance-1', settlement: 'confirmed',
    message: 'Model unload confirmed by fresh LM Studio inventory.', cancellationRequested: false };
  const view = mount(async path => path === '/api/snapshot' ? ok(snapshot()) : ok(reply));
  await flush();
  assert.doesNotMatch(view.document.bodyNode.textContent, /Control is unavailable/);
  assert.ok(unloadButton(view.document.bodyNode), 'the next unload is offered again');
  assert.match(view.document.bodyNode.textContent, /DONE, INVENTORY CONFIRMS/);
});

test('the compact memory line needs a fresh sample and a percentage that can be one', async () => {
  const cases = [
    [{ memory: { availablePercent: 40 } }, /40% available/],
    [{ memory: { availablePercent: 0 } }, /0% available/],
    [{ memory: { availablePercent: 100 } }, /100% available/],
    [{ memory: { availablePercent: 140 } }, /Memory not reported/],
    [{ memory: { availablePercent: -5 } }, /Memory not reported/],
    [{ memory: { availablePercent: '40' } }, /Memory not reported/],
    [{ memory: {} }, /Memory not reported/],
    [{ sampledAt: CLOCK - 100, fullSampledAt: CLOCK - 100, memory: { availablePercent: 40 } }, /Memory not reported/],
  ];
  for (const [extra, expected] of cases) {
    const view = mount(async path => path === '/api/snapshot' ? ok(snapshot('Example', extra)) : ok({ status: 'idle' }));
    await flush();
    assert.match(view.document.bodyNode.textContent, expected, JSON.stringify(extra));
  }
});


test('store ageing reaches the simple face during a hung control read, and the deadline permits recovery', async () => {
  const document = documentFor(), timers = [];
  let now = CLOCK, listener, controls = 0, controlTick;
  const state = {snapshot: snapshot(), snapshotStatus: {available: true, fresh: true, error: null}};
  const store = {subscribe(fn) { listener = fn; fn(state); return () => {}; }, start() {}};
  mountStoredSimpleView({window: windowFor(), document, store, now: () => now,
    fetch: () => ++controls === 1 ? new Promise(() => {}) : Promise.resolve(ok({status: 'idle'})),
    setInterval(fn) { controlTick = fn; return 1; }, clearInterval() {},
    setTimeout(fn, ms) { timers.push({fn, ms}); return timers.length; }, clearTimeout() {}});
  assert.match(document.bodyNode.textContent, /40% available/);
  now += 4;
  listener({...state, snapshotStatus: {available: true, fresh: false, error: null}});
  assert.match(document.bodyNode.textContent, /Inventory is stale/);
  assert.match(document.bodyNode.textContent, /Memory not reported/);
  assert.equal(unloadButton(document.bodyNode), undefined);
  timers.find(timer => timer.ms === 1800).fn();
  await flush();
  listener({snapshot: snapshot('Recovered', {sampledAt: now, fullSampledAt: now}), snapshotStatus: {available: true, fresh: true, error: null}});
  await flush();
  assert.equal(controls, 2);
  assert.equal(unloadButton(document.bodyNode).textContent, 'Unload Recovered');
  listener({snapshot: snapshot('Recovered', {sampledAt: now, fullSampledAt: now}), snapshotStatus: {available: true, fresh: true, error: {code: 'request_deadline'}}});
  controlTick();
  assert.equal(unloadButton(document.bodyNode), undefined, 'a retained fresh sample with a failed transport cannot authorize a control');
});


test('a running operation names its own model rather than the first loaded row', async () => {
  const alpha = { ...model('Alpha'), id: 'alpha', modelKey: 'alpha', instanceId: 'alpha', loadedInstanceIds: ['alpha'] };
  const beta = { ...model('Beta'), id: 'beta', modelKey: 'beta', instanceId: 'beta', loadedInstanceIds: ['beta'] };
  const view = mount(async path => path === '/api/snapshot'
    ? ok(snapshot('Alpha', { models: [alpha, beta] }))
    : ok({ status: 'running', action: 'unload', modelId: 'beta', settlement: 'pending', message: 'LM Studio unload requested; checking current state.' }));
  await flush();
  assert.match(view.document.bodyNode.textContent, /UNLOAD\s+BETA/);
  assert.doesNotMatch(view.document.bodyNode.textContent, /UNLOAD\s+ALPHA/);
  const idle = mount(async path => path === '/api/snapshot'
    ? ok(snapshot('Alpha', { models: [alpha, beta] }))
    : ok({ status: 'idle' }));
  await flush();
  assert.match(idle.document.bodyNode.textContent, /Unload Alpha/);
  const missing = mount(async path => path === '/api/snapshot'
    ? ok(snapshot('Alpha', { models: [alpha, beta] }))
    : ok({ status: 'running', action: 'unload', modelId: 'gamma', settlement: 'pending' }));
  await flush();
  assert.match(missing.document.bodyNode.textContent, /UNLOAD\s+GAMMA/);
});

test('an expired unavailable source is historical rather than a current outage', async () => {
  const view = mount(async path => path === '/api/snapshot'
    ? ok(snapshot('Example', {sampledAt: CLOCK - 4, fullSampledAt: CLOCK - 4, sources: [{id: 'lmstudio-api', state: 'unavailable'}]}))
    : ok({status: 'idle'}));
  await flush();
  assert.match(view.document.bodyNode.textContent, /Inventory is stale \(4 s old\)/);
  assert.doesNotMatch(view.document.bodyNode.textContent, /isn't answering|inventory is live/);
  assert.equal(unloadButton(view.document.bodyNode), undefined);
});

test('a different running operation clears the unload warning and invalidates its button', async () => {
  let control = {status: 'idle'};
  const writes = [];
  const view = mount(async (path, options) => {
    if (path === '/api/snapshot') return ok(snapshot());
    if (options.method === 'POST') writes.push(options.body);
    return ok(control);
  });
  await flush();
  const body = view.document.bodyNode;
  unloadButton(body).listeners.click[0]();
  const confirm = body.children[1].children.find(node => node.textContent === 'Confirm action');
  control = {status: 'running', action: 'load', modelId: 'second'};
  await view.document.tick(); await flush();
  assert.match(body.textContent, /LOAD\s+SECOND/);
  assert.doesNotMatch(body.textContent, /Unloading stops it|Confirm action/);
  await confirm.listeners.click[0]();
  assert.deepEqual(writes, []);
});
