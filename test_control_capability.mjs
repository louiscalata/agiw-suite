import * as fleet from './web/fleet-state.mjs';
import {harness} from './test_support/monitor-harness.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import {modelControlView} from './web/model-control-view.mjs';

test('native capability is attached only to same-origin POSTs', async () => {
  const swift = readFileSync(new URL('./Monitor.swift', import.meta.url), 'utf8');
  const match = swift.match(/let source = """\n([\s\S]*?)\n        """/);
  assert.ok(match, 'native startup must install the capability script');
  // Public fixture text, never a generated capability.
  const settings = {origin: 'http://127.0.0.1:8765', capability: 'fixture-only'};
  const script = match[1].replace('\\(settings)', JSON.stringify(settings));
  const sent = [];
  const context = {URL, Request, location: {origin: settings.origin, href: `${settings.origin}/monitor`},
    window: {fetch: async request => { sent.push(request); return {}; }}};
  vm.runInNewContext(script, context);
  await context.window.fetch('/api/components/jev/check', {method: 'POST', body: '{}'});
  await context.window.fetch('/api/snapshot');
  await context.window.fetch('http://127.0.0.1:9999/api/control', {method: 'POST'});
  await context.window.fetch(new Request(`${settings.origin}/api/models/control`, {method: 'POST', body: '{}'}));
  assert.equal(sent[0].headers.has('X-AGIW-Control'), true);
  assert.equal(sent[1].headers.has('X-AGIW-Control'), false);
  assert.equal(sent[2].headers.has('X-AGIW-Control'), false);
  assert.equal(sent[3].headers.has('X-AGIW-Control'), true);
  assert.equal(await sent[3].text(), '{}');
});

test('unconfirmed model operation disables controls and explains reconciliation', () => {
  const state = modelControlView({host: 'mac', source: 'lmstudio-api', loaded: false,
    state: 'unloaded', modelKey: 'qwen', id: 'qwen'}, {host: 'mac', feedFresh: true,
    supported: true, status: {status: 'failed', settlement: 'unconfirmed'}});
  assert.equal(state.action, null);
  assert.match(state.reason, /fresh inventory/i);
});

test('the actual control panel displays the settlement explanation', () => {
  const app = readFileSync(new URL('./web/app.js', import.meta.url), 'utf8');
  const render = app.split('\n').find(line => line.startsWith('function renderModelAction()'));
  const lookup = app.split('\n').find(line => line.startsWith('function inspectorNodeFor('));
  const elements = Object.fromEntries(['modelActionDock', 'modelActionTitle', 'modelActionStatus', 'modelAction']
    .map(id => [id, {dataset: {}, setAttribute() {}}]));
  vm.runInNewContext(lookup + '\n' + render + '\nrenderModelAction();', {
    $: id => elements[id], canonicalNodeId: id => id, graph: {nodes: [{id: 'qwen', kind: 'model', model: {id: 'qwen', host: 'mac'}}]},
    selected: 'qwen', view: 'runtime', snapshot: {host: 'mac'}, name: value => value,
    modelActionState: () => ({action: null, reason: 'Waiting for fresh inventory to confirm settlement.'}),
    modelControlError: '', modelControlPosting: false,
    modelControlStatus: {modelId: 'qwen', status: 'failed', settlement: 'unconfirmed', message: 'Command failed'},
  });
  assert.match(elements.modelActionStatus.textContent, /fresh inventory/);
});

test('closing an inspector-only target restores its sidebar button and opens compact Browse', () => {
  const h = harness({width: 375});
  const key = 'model:mac:vendor/path["quoted"]';
  const button = h.doc.createElement('button'); button.dataset.key = key;
  h.$('runtimeSidebar').append(h.$('list'));
  h.$('list').append(button);
  h.api.stubMapFocus(key, null);
  h.$('drawer').focus();
  h.api.closeDrawer();
  assert.equal(h.doc.activeElement, button);
  assert.equal(h.doc.body.classList.contains('sidebar-open'), true);
  assert.equal(h.$('drawer').hidden, true);
  assert.equal(h.api.selected, null);
  h.api.stubMapFocus('filtered-away', null);
  h.api.closeDrawer();
  assert.equal(h.doc.activeElement, h.$('sidebarToggle'));
});

function reviewedRepairHarness() {
  const app = readFileSync(new URL('./web/app.js', import.meta.url), 'utf8');
  const definitions = app.replace(/^import .*;\r?\n/gm, '').split("$('pause').addEventListener")[0];
  const sent = [], elements = new Map();
  const document = {activeElement: null, getElementById(id) {
    if (!elements.has(id)) elements.set(id, {dataset: {}, hidden: true, open: false,
      setAttribute() {}, focus() {document.activeElement = this;},
      showModal() {this.open = true;}, close() {this.open = false;}});
    return elements.get(id);
  }};
  const api = vm.runInNewContext(definitions + `
updateOnlineCodeMode=()=>{};recordOnlineCodeAction=()=>{};pollOnlineCodeAction=()=>{};
snapshot={host:'mac'};
({requestOnlineCodeAction,reviewOnlineCodeAction,openActionReview,closeActionReview,confirmActionReview,
  scopes:[...REPAIR_SCOPES]})`, {
    document, AbortController, setTimeout: () => 1, clearTimeout() {},
    fetch: async (path, options) => {sent.push({path, ...options}); return {ok: true, json: async () => ({status: 'ready'})};},
  });
  return {api, sent, elements, document};
}

test('repair capability exposes exactly the separately reviewed local, route and Nisi scopes', () => {
  const {api} = reviewedRepairHarness();
  assert.deepEqual(Array.from(api.scopes).sort(), ['local', 'nisi', 'route']);
});

test('repair dispatch requires review and pins the scope in its POST', async () => {
  for (const scope of ['local', 'route', 'nisi']) {
    const {api, sent} = reviewedRepairHarness();
    await api.requestOnlineCodeAction(`fix-${scope}`);
    assert.deepEqual(sent, [], `unreviewed ${scope} must not dispatch`);
    await api.requestOnlineCodeAction(`fix-${scope}`, {reviewed: true});
    assert.equal(sent.length, 1);
    assert.equal(sent[0].path, '/api/eci-tuning/repair');
    assert.equal(sent[0].method, 'POST');
    assert.deepEqual(JSON.parse(sent[0].body), {scope, reviewed: true});
  }
});

test('bundled and readiness aliases cannot dispatch a repair even when marked reviewed', async () => {
  for (const action of ['fix-all', 'fix-both', 'check-and-repair', 'readiness', 'fix-share', 'unknown']) {
    const {api, sent} = reviewedRepairHarness();
    await api.requestOnlineCodeAction(action, {reviewed: true});
    assert.deepEqual(sent, [], action);
  }
});

test('a consequence review shows target, effects and honest duration before any dispatch', () => {
  const {api, sent, elements, document} = reviewedRepairHarness();
  const opener = {focus() {document.activeElement = this;}};
  document.activeElement = opener;
  api.openActionReview({title: 'Review repair', target: 'This Mac', effects: 'May start the local API.',
    duration: 'Completion time is unknown.'}, () => {throw new Error('opening must not confirm');});
  assert.deepEqual(sent, []);
  assert.equal(elements.get('actionReview').open, true);
  assert.match(elements.get('actionReviewHeading').textContent, /review/i);
  assert.equal(elements.get('actionReviewTarget').textContent, 'This Mac');
  assert.equal(elements.get('actionReviewEffects').textContent, 'May start the local API.');
  assert.equal(elements.get('actionReviewDuration').textContent, 'Completion time is unknown.');
  assert.equal(document.activeElement, elements.get('actionReviewCancel'), 'Cancel is focused');
  api.closeActionReview();
  assert.equal(document.activeElement, opener, 'focus returns to the opener');
  assert.deepEqual(sent, []);
});


test('Load and Unload stay unavailable until a successful control-status read', async () => {
  const app = readFileSync(new URL('./web/app.js', import.meta.url), 'utf8');
  const extract = (start, end) => app.slice(app.indexOf(start), app.indexOf(end, app.indexOf(start)));
  const snapshot = {host: 'mac', modelControl: {supported: true}, models: [
    {id: 'm', host: 'mac', source: 'lmstudio-api', modelKey: 'm', loadedInstanceIds: ['alias1']},
    {id: 'alias1', name: 'm', host: 'mac', source: 'lms-ps', state: 'idle', queued: 0, loaded: true, modelKey: 'm', instanceId: 'alias1'},
  ]};
  const model = snapshot.models[1];
  const elements = {modelActionDock: {hidden: true}, modelActionTitle: {}, modelActionStatus: {},
    modelAction: {dataset: {}, setAttribute() {}}};
  const context = {
    $: id => elements[id], view: 'runtime', selected: 'model:mac:alias1',
    inspectorNodeFor: () => ({kind: 'model', model}), snapshot, modelControlStatus: null,
    modelControlView, modelControlError: '', modelControlPosting: false, fresh: () => true,
    fetch: async () => ({ok: true, json: async () => ({status: 'idle'})}), paused: false, name: value => value,
  };
  const api = vm.runInNewContext(extract('function modelActionState', 'function validAutoUnloadState')
    + ';({renderModelAction, pollModelControl, modelControlPollWanted})', context);
  api.renderModelAction();
  assert.equal(elements.modelActionDock.hidden, false);
  assert.equal(api.modelControlPollWanted(), true);
  assert.equal(elements.modelAction.disabled, true);
  assert.equal(elements.modelAction.dataset.action, '');
  await api.pollModelControl();
  assert.equal(elements.modelAction.disabled, false);
  assert.equal(elements.modelAction.dataset.action, 'unload');
  context.modelControlPosting = true;
  api.renderModelAction();
  assert.equal(elements.modelAction.disabled, true);
  assert.match(elements.modelActionStatus.textContent, /Submitting request/);
});

test('an unknown model-control outcome keeps the unknown message after the request settles', async () => {
  const app = readFileSync(new URL('./web/app.js', import.meta.url), 'utf8');
  const extract = (start, end) => app.slice(app.indexOf(start), app.indexOf(end, app.indexOf(start)));
  const {MODEL_CONTROL_UNKNOWN, submitModelControl} = await import('./web/model-control-view.mjs');
  const snapshot = {host: 'mac', modelControl: {supported: true}, models: [
    {id: 'm', host: 'mac', source: 'lmstudio-api', modelKey: 'm', loadedInstanceIds: ['alias1']},
    {id: 'alias1', name: 'm', host: 'mac', source: 'lms-ps', state: 'idle', queued: 0, loaded: true, modelKey: 'm', instanceId: 'alias1'},
  ]};
  const model = snapshot.models[1];
  const elements = {modelActionDock: {hidden: true}, modelActionTitle: {}, modelActionStatus: {},
    modelAction: {dataset: {}, setAttribute() {}}};
  const api = vm.runInNewContext(extract('function modelActionState', 'function validAutoUnloadState')
    + extract('async function requestModelAction', 'function headlessText')
    + ';({renderModelAction, requestModelAction, get error(){return modelControlError;}, get posting(){return modelControlPosting;}})', {
    $: id => elements[id], view: 'runtime', selected: 'model:mac:alias1',
    inspectorNodeFor: () => ({kind: 'model', model}), snapshot,
    modelControlStatus: {status: 'idle'}, modelControlView, submitModelControl, MODEL_CONTROL_UNKNOWN,
    modelControlError: '', modelControlPosting: false, fresh: () => true, name: value => value,
    openActionReview() {}, fetch: async () => { throw new Error('lost'); },
    pollModelControl: async () => {},
  });
  api.renderModelAction();
  assert.equal(elements.modelAction.disabled, false);
  await api.requestModelAction({reviewedModelId: 'alias1', reviewedAction: 'unload', reviewedKey: 'm'});
  assert.equal(api.posting, false);
  assert.equal(api.error, MODEL_CONTROL_UNKNOWN);
  assert.equal(elements.modelActionStatus.textContent, MODEL_CONTROL_UNKNOWN);
});

test('a failed model-control status read keeps Unload unavailable after an unconfirmed operation', async () => {
  const app = readFileSync(new URL('./web/app.js', import.meta.url), 'utf8');
  const extract = (start, end) => app.slice(app.indexOf(start), app.indexOf(end, app.indexOf(start)));
  const snapshot = {host: 'mac', modelControl: {supported: true}, models: [
    {id: 'm', host: 'mac', source: 'lmstudio-api', modelKey: 'm', loadedInstanceIds: ['alias1']},
    {id: 'alias1', name: 'm', host: 'mac', source: 'lms-ps', state: 'idle', queued: 0, loaded: true, modelKey: 'm', instanceId: 'alias1'},
  ]};
  const model = snapshot.models[1];
  const elements = {modelActionDock: {hidden: true}, modelActionTitle: {}, modelActionStatus: {},
    modelAction: {dataset: {}, setAttribute() {}}};
  const api = vm.runInNewContext(extract('function modelActionState', 'function validAutoUnloadState')
    + ';({renderModelAction, pollModelControl})', {
    $: id => elements[id], view: 'runtime', selected: 'model:mac:alias1',
    inspectorNodeFor: () => ({kind: 'model', model}), snapshot, modelControlStatus: {status: 'failed', settlement: 'unconfirmed'},
    modelControlView, modelControlError: '', modelControlPosting: false, fresh: () => true,
    fetch: async () => { throw new Error('status unavailable'); }, paused: false, name: value => value,
  });
  api.renderModelAction();
  assert.equal(elements.modelAction.disabled, true);
  await api.pollModelControl();
  assert.equal(elements.modelAction.disabled, true);
  assert.notEqual(elements.modelAction.disabled, false);
});

test('confirming a headless change rechecks freshness, lease state and the intended action', async () => {
  const app = readFileSync(new URL('./web/app.js', import.meta.url), 'utf8');
  const extract = (start, end) => app.slice(app.indexOf(start), app.indexOf(end, app.indexOf(start)));
  const sent = [];
  let fresh = true, review;
  const snapshot = {host: 'mac', sampledAt: Date.now() / 1000,
    windowsWorker: {ageSeconds: 0, state: 'advertised', headless: {state: 'off'}}};
  const api = vm.runInNewContext(
    extract('const FIX_ACTIONS=', 'const REPAIR_SCOPES=')
    + extract('const REPAIR_SCOPES=', '\n')
    + extract('function reviewOnlineCodeAction', 'let cachedReadinessPolling')
    + extract('function headlessView', 'function headlessAction')
    + extract('async function requestOnlineCodeAction', '// The activity path')
    + ';({reviewOnlineCodeAction, get status(){return onlineCodeActionStatus;}})', {
      snapshot, onlineCodeActionStatus: null, onlineCodeActionPosting: false, onlineCodeActionRevision: 0,
      onlineCodeSubmittingAction: null, onlineActionName: value => value,
      openActionReview: (_, callback) => { review = callback; },
      fresh: () => fresh, updateOnlineCodeMode() {}, pollOnlineCodeAction() {},
      fetch: async (path, options) => { sent.push(JSON.parse(options.body).action); throw new Error('mock'); },
      windowsLaneView: (await import('./web/map-layout.mjs')).windowsLaneView,
      sampleAge: () => 0, AbortController, setTimeout: () => 1, clearTimeout() {},
    });
  api.reviewOnlineCodeAction('headless-on');
  fresh = false;
  await review();
  assert.deepEqual(sent, []);
  assert.equal(api.status?.message, 'PC state changed or is unknown, nothing was sent.');
});

test('an open review retains its scope and only the first confirmation dispatches', async () => {
  const {api, sent, document} = reviewedRepairHarness();
  document.activeElement = {focus() {}};
  api.reviewOnlineCodeAction('fix-route');
  api.reviewOnlineCodeAction('fix-local');
  assert.deepEqual(sent, [], 'reviewing either control sends nothing');
  api.confirmActionReview();
  api.confirmActionReview();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(sent.length, 1, 'duplicate confirmation must not dispatch again');
  assert.deepEqual(JSON.parse(sent[0].body), {scope: 'route', reviewed: true});
});
