import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createContext, runInContext, runInNewContext } from 'node:vm';
import { transformJs } from './engine.mjs';
import { buildEdition } from './build.mjs';
import * as rules from './appstore-rules.mjs';
import { adaptEdition } from './jaryo-adapt.mjs';
import { localModelCounts } from '../../web/monitor-store.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const web = join(here, '..', '..', 'web');

test('a drifted model-control anchor fails the build and drop lists do not leak', () => {
  const source = readFileSync(join(web, 'model-control-view.mjs'), 'utf8');
  const drifted = source.replace('models = [] } = {}) {', 'models = [ ] } = {}) {');
  assert.notEqual(drifted, source);
  adaptEdition(rules, new Map([
    ['model-control-view.mjs', drifted],
    ['app.js', 'function keep(){return 1;}\n'],
    ['map-layout.mjs', ''],
    ['usage-format.mjs', ''],
    ['index.html', ''],
  ]));
  const anchorProblems = [];
  transformJs(drifted, rules.js['model-control-view.mjs'], 'model-control-view.mjs', anchorProblems);
  assert.ok(anchorProblems.some((problem) => problem.includes('models = [] } = {}) {')), anchorProblems);

  const bare = new Map([
    ['app.js', 'function keep(){return 1;}\n'],
    ['map-layout.mjs', 'export function keep(){return 1;}\n'],
    ['model-control-view.mjs', ''],
    ['usage-format.mjs', ''],
    ['index.html', ''],
  ]);
  adaptEdition(rules, bare);
  const second = 'function openFixInference(){return 1;}\nfunction keep(){return openFixInference();}\n';
  adaptEdition(rules, new Map([...bare, ['app.js', second]]));
  const dropProblems = [];
  const { text } = transformJs(second, rules.js['app.js'], 'app.js', dropProblems);
  assert.equal(text.includes('function openFixInference'), false);
  assert.deepEqual(dropProblems, []);
});

test('a rewritten glow rule that keeps the private colours fails the build', () => {
  for (const extra of ['', 'webGlows(graph.nodes,{fresh:fresh()&&!forcedColors()});']) {
    const source = `function renderGlows(){${extra}return n.kind==='jev'?n.color:null;}\n`;
    adaptEdition(rules, new Map([['app.js', source], ['map-layout.mjs', ''], ['model-control-view.mjs', ''], ['usage-format.mjs', ''], ['index.html', '']]));
    const problems = [];
    transformJs(source, rules.js['app.js'], 'app.js', problems);
    assert.ok(problems.some((problem) => problem.includes("['pipeline','jev'].includes(n.kind)")), problems);
  }
});

test('jaryo replacements apply where a legacy anchor was superseded', () => {
  const names = ['app.js', 'map-layout.mjs', 'model-control-view.mjs', 'usage-format.mjs', 'index.html'];
  const upstream = new Map(names.map((name) => {
    const inWeb = join(web, name);
    const atRoot = join(web, '..', name);
    const path = existsSync(inWeb) ? inWeb : atRoot;
    return [name, existsSync(path) ? readFileSync(path, 'utf8') : ''];
  }));
  adaptEdition(rules, upstream);
  const problems = [];
  const { text } = transformJs(upstream.get('app.js'), rules.js['app.js'], 'app.js', problems);
  for (const anchor of [
    "(snapshot?.host==='windows'?3:m.host==='windows'?30:3)",
    "['pipeline','jev'].includes(n.kind)?n.color:null",
    "const web=view==='runtime'?null:renderWeb()",
    'observationRoute(a,b):edgeCurvePath(geometry)',
    'Math.max(74,heading.bottom-box.top+16,bannerBottom)',
    'renderInferenceReceipts();',
    'setInterval(pollOnlineCodeAction,1000);pollOnlineCodeAction();',
  ]) assert.equal(problems.some((problem) => problem.includes(anchor)), false, anchor);
  assert.match(text, /const web=null;/);
  assert.match(text, /'M '\+geometry\.sx/);
  assert.match(text, /Math\.max\(74,heading\.bottom-box\.top\+16\)/);
  assert.doesNotMatch(text, /bannerBottom|tableBottom|machineLanes/);
  assert.match(text, /setInterval\(updateFreshness,1000\);/);
  assert.doesNotMatch(text, /setInterval\(updateFreshness,1000\);openStream\(\)/);
  assert.doesNotMatch(text, /bindMonitorTabs\(/);

  const drifted = 'function renderGraph(){const web=renderOther();\nreturn 1;}\n';
  adaptEdition(rules, new Map([
    ['app.js', drifted],
    ['map-layout.mjs', ''],
    ['model-control-view.mjs', ''],
    ['usage-format.mjs', ''],
    ['index.html', ''],
  ]));
  const held = [];
  transformJs(drifted, rules.js['app.js'], 'app.js', held);
  assert.ok(held.some((problem) => problem.includes("const web=view==='runtime'?null:renderWeb()")), held);
  assert.ok(held.some((problem) => problem.includes('observationRoute(a,b):edgeCurvePath')), held);
});

test('a duplicated legacy anchor is reported instead of dropped', () => {
  const anchor = "(snapshot?.host==='windows'?3:m.host==='windows'?30:3)";
  const source = `function models(){return ${anchor}+${anchor};}\n`;
  adaptEdition(rules, new Map([
    ['app.js', source],
    ['map-layout.mjs', ''],
    ['model-control-view.mjs', ''],
    ['usage-format.mjs', ''],
    ['index.html', ''],
  ]));
  const problems = [];
  const {text} = transformJs(source, rules.js['app.js'], 'app.js', problems);
  assert.equal(text.split(anchor).length - 1, 2);
  assert.ok(problems.some((problem) => problem.includes('function:models') && problem.includes('found 2')), problems);
});

test('a symlink to the build script still runs it', () => {
  const dir = mkdtempSync(join(tmpdir(), 'agiw-build-link-'));
  const link = join(dir, 'build.mjs');
  symlinkSync(fileURLToPath(new URL('./build.mjs', import.meta.url)), link);
  try {
    const result = spawnSync(process.execPath, [link], { encoding: 'utf8' });
    assert.equal(result.status, 2);
    assert.match(result.stderr, /usage: node scripts\/web-edition\/build\.mjs/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('the components screen reports a loaded count only from fresh complete residency', async () => {
  const files = new Map([
    ['app.js', readFileSync(join(web, 'app.js'), 'utf8')],
    ['map-layout.mjs', readFileSync(join(web, 'map-layout.mjs'), 'utf8')],
    ['model-control-view.mjs', readFileSync(join(web, 'model-control-view.mjs'), 'utf8')],
    ['usage-format.mjs', readFileSync(join(here, '..', '..', 'usage-format.mjs'), 'utf8')],
    ['index.html', ''],
  ]);
  adaptEdition(rules, files);
  const runtime = rules.js['app.js'].append.find(item => String(item).includes('function paintEditionComponents'));
  const elements = {componentServer: {}, componentModels: {}};
  const document = {getElementById: id => elements[id], querySelector: () => null, documentElement: {dataset: {screen: 'components'}}};
  const paint = (snap, fresh) => {
    runInNewContext(runtime, {
      document, localModelCounts, setInterval() {},
      window: {agiwFeed: {snapshot: () => snap, fresh: () => fresh}},
    });
    return elements.componentModels.textContent;
  };
  for (const [fresh, loaded] of [[true, null], [false, true], [true, true]]) {
    const snap = {schemaVersion: 1, host: 'mac', sampledAt: fresh ? 100 : 90,
      sources: [{id: 'lms-ps', state: fresh ? 'unavailable' : 'live'}],
      models: [{host: 'mac', loaded}]};
    const text = paint(snap, fresh);
    assert.match(text, /unknown/i);
    assert.doesNotMatch(text, /\b[01] loaded\b/);
  }
  const unavailableEmpty = {schemaVersion: 1, host: 'mac', sampledAt: 100,
    sources: [{id: 'lms-ps', state: 'unavailable', label: 'Local server'}], models: []};
  assert.match(paint(unavailableEmpty, true), /unknown/i);
  assert.doesNotMatch(paint(unavailableEmpty, true), /\b0 loaded\b/);
  const complete = {schemaVersion: 1, host: 'mac', sampledAt: 100, inventoryComplete: true,
    sources: [{id: 'lmstudio-api', state: 'live', modelsComplete: true, ageSeconds: 0}],
    models: [{id: 'm', host: 'mac', loaded: true, ageSeconds: 0, state: 'idle'}]};
  assert.match(paint(complete, true), /1 loaded/);
  const empty = {...complete, models: []};
  assert.match(paint(empty, true), /0 loaded/);
});

test('override hashes for pinned keys are not described as the sync stop', () => {
  const header = readFileSync(new URL('./appstore-overrides.mjs', import.meta.url), 'utf8').split('export const overrides')[0];
  assert.match(header, /jaryo-adapt\.mjs PINS/);
  assert.match(header, /replaces the sha256 below before the sync check/);
});

const VOID = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'param', 'source', 'track', 'wbr']);

class FakeNode {
  constructor(doc, tag) {
    this.ownerDocument = doc;
    this.nodeType = tag === '#text' ? 3 : 1;
    this.tagName = String(tag).toUpperCase();
    this.childNodes = [];
    this.parentNode = null;
    this.attributes = {};
    this.dataset = {};
    this.style = { setProperty(name, value) { this[name] = String(value); } };
    this.listeners = {};
    this.nodeValue = '';
    const node = this;
    this.classList = {
      get set() { return new Set(String(node.className || '').split(/\s+/).filter(Boolean)); },
      add(...names) { const s = this.set; names.forEach(n => s.add(n)); node.className = [...s].join(' '); },
      remove(...names) { const s = this.set; names.forEach(n => s.delete(n)); node.className = [...s].join(' '); },
      contains(name) { return this.set.has(name); },
      toggle(name, force) { const on = force === undefined ? !this.contains(name) : Boolean(force); if (on) this.add(name); else this.remove(name); return on; },
    };
  }
  get children() { return this.childNodes.filter(c => c.nodeType === 1); }
  get firstChild() { return this.childNodes[0] || null; }
  remove() { this.parentNode?.removeChild(this); }
  replaceWith(next) {
    const parent = this.parentNode;
    parent.childNodes[parent.childNodes.indexOf(this)] = next;
    next.parentNode = parent;
    this.parentNode = null;
  }
  get lastElementChild() { return this.children.at(-1) || null; }
  get id() { return this.attributes.id || ''; }
  set id(value) { this.attributes.id = value; }
  get className() { return this.attributes.class || ''; }
  set className(value) { this.attributes.class = String(value); }
  get hidden() { return 'hidden' in this.attributes; }
  set hidden(value) { if (value) this.attributes.hidden = ''; else delete this.attributes.hidden; }
  get textContent() { return this.nodeType === 3 ? this.nodeValue : this.childNodes.map(c => c.textContent).join(''); }
  set textContent(value) { this.childNodes = []; if (String(value) !== '') this.append(String(value)); }
  get clientWidth() { return 820; }
  get clientHeight() { return 604; }
  append(...nodes) {
    for (let node of nodes) {
      if (typeof node === 'string') { const t = new FakeNode(this.ownerDocument, '#text'); t.nodeValue = node; node = t; }
      node.parentNode?.removeChild(node);
      node.parentNode = this;
      this.childNodes.push(node);
    }
  }
  removeChild(node) { this.childNodes = this.childNodes.filter(c => c !== node); node.parentNode = null; }
  contains(node) { for (let n = node; n; n = n.parentNode) if (n === this) return true; return false; }
  setAttribute(name, value) {
    if (name === 'class') this.className = value;
    else if (name === 'hidden') this.hidden = true;
    else this.attributes[name] = String(value);
    if (name.startsWith('data-')) this.dataset[name.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = String(value);
  }
  getAttribute(name) { return name in this.attributes ? this.attributes[name] : null; }
  removeAttribute(name) { delete this.attributes[name]; if (name === 'hidden') this.hidden = false; }
  addEventListener(type, listener) { (this.listeners[type] ||= []).push(listener); }
  replaceChildren(...nodes) { for (const c of this.childNodes) c.parentNode = null; this.childNodes = []; this.append(...nodes); }
  matches(selector) { return selector.split(',').some(s => matchFake(this, s.trim())); }
  closest(selector) { for (let n = this; n && n.nodeType === 1; n = n.parentNode) if (n.matches(selector)) return n; return null; }
  querySelectorAll(selector) { const out = []; const walk = n => n.children.forEach(c => { if (c.matches(selector)) out.push(c); walk(c); }); walk(this); return out; }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  focus() { this.ownerDocument.activeElement = this; }
  getBoundingClientRect() { return { left: 0, top: 0, right: 820, bottom: 604, width: 820, height: 604 }; }
}

function matchFake(node, selector) {
  const m = selector.match(/^([a-z0-9]*)((?:[.#][\w-]+|\[[^\]]+\])*)$/i);
  if (!m) return false;
  if (m[1] && node.tagName !== m[1].toUpperCase()) return false;
  for (const part of m[2].match(/[.#][\w-]+|\[[^\]]+\]/g) || []) {
    if (part[0] === '.' && !node.classList.contains(part.slice(1))) return false;
    if (part[0] === '#' && node.id !== part.slice(1)) return false;
    if (part[0] === '[') {
      const parsed = part.match(/^\[([\w-]+)(?:=["']?([^"'\]]*)["']?)?\]$/);
      if (!parsed || !(parsed[1] in node.attributes)) return false;
      if (parsed[2] !== undefined && node.attributes[parsed[1]] !== parsed[2]) return false;
    }
  }
  return true;
}

function fakeDocument(html) {
  const doc = { activeElement: null, listeners: {}, hidden: false };
  const body = new FakeNode(doc, 'body');
  const htmlNode = new FakeNode(doc, 'html');
  const stack = [body];
  const bodyHtml = html.slice(html.indexOf('<body>') + 6, html.lastIndexOf('</body>')).replace(/<!--[\s\S]*?-->/g, '');
  for (const m of bodyHtml.matchAll(/<\/?([a-zA-Z0-9]+)([^>]*)>|([^<]+)/g)) {
    const top = stack[stack.length - 1];
    if (m[3] !== undefined) { if (m[3].trim()) top.append(m[3].replace(/&amp;/g, '&')); continue; }
    if (m[0][1] === '/') { stack.pop(); continue; }
    const node = new FakeNode(doc, m[1].toLowerCase());
    for (const a of m[2].matchAll(/([\w:-]+)(?:="([^"]*)")?/g)) node.setAttribute(a[1], a[2] ?? '');
    top.append(node);
    if (!VOID.has(m[1].toLowerCase()) && !m[2].endsWith('/')) stack.push(node);
  }
  doc.body = body;
  doc.documentElement = htmlNode;
  const htmlTag = html.match(/<html([^>]*)>/);
  if (htmlTag) for (const a of htmlTag[1].matchAll(/([\w:-]+)(?:="([^"]*)")?/g)) htmlNode.setAttribute(a[1], a[2] ?? '');
  doc.activeElement = body;
  doc.getElementById = id => body.querySelector(`#${id}`);
  doc.querySelectorAll = selector => selector.split(',').flatMap(s => body.querySelectorAll(s.trim()));
  doc.querySelector = selector => doc.querySelectorAll(selector)[0] || null;
  doc.createElement = tag => new FakeNode(doc, tag);
  doc.createElementNS = (_, tag) => new FakeNode(doc, tag);
  doc.createTextNode = text => { const t = new FakeNode(doc, '#text'); t.nodeValue = String(text); return t; };
  doc.addEventListener = (type, listener) => { (doc.listeners[type] ||= []).push(listener); };
  return doc;
}

function editionUpstream() {
  const root = join(here, '..', '..');
  const names = ['index.html', 'style.css', 'app.js', 'usage-format.mjs', 'map-layout.mjs', 'model-control-view.mjs',
    'simple-view.mjs', 'simple-view.css', 'monitor-store.mjs', 'fleet-state.mjs'];
  return new Map(names.map(name => {
    const inWeb = join(root, 'web', name);
    const path = existsSync(inWeb) ? inWeb : join(root, name);
    return [name, readFileSync(path, 'utf8')];
  }));
}

async function bootEdition(overrides = {}) {
  const { files } = buildEdition(editionUpstream());
  const dir = mkdtempSync(join(tmpdir(), 'agiw-edition-boot-'));
  try {
    for (const [name, text] of files) writeFileSync(join(dir, name), text);
    const rewrite = name => {
      const source = readFileSync(join(dir, name), 'utf8').replace(/from '\/([^']+)'/g, (_, dep) =>
        `from ${JSON.stringify(pathToFileURL(join(dir, dep)).href)}`);
      const out = join(dir, `${name}.boot.mjs`);
      writeFileSync(out, source);
      return pathToFileURL(out).href;
    };
    const doc = fakeDocument(files.get('index.html'));
    const windowListeners = {};
    const window = {
      matchMedia: () => ({ matches: false, addEventListener() {} }),
      getComputedStyle: () => ({ transform: 'none' }),
      addEventListener: (type, fn) => { (windowListeners[type] ||= []).push(fn); },
      requestAnimationFrame: () => 1,
      dispatchEvent() { return true; },
      Event: class { constructor(type) { this.type = type; } },
      CustomEvent: class { constructor(type, options = {}) { this.type = type; this.detail = options.detail; } },
    };
    const context = createContext({
      document: doc, window, fetch: async () => ({ ok: false, json: async () => ({}) }),
      AbortController, performance: { now: () => 0 }, console,
      setTimeout: () => 1, clearTimeout() {}, setInterval: () => 1, clearInterval() {},
      localStorage: { getItem: () => null, setItem() {} }, location: { href: 'agiw://app/', search: '' },
      ResizeObserver: class { observe() {} }, DOMMatrixReadOnly: class { constructor() { this.m42 = 0; } },
      Date, EventSource: class { addEventListener(type, fn) { this[type] = fn; } close() {} },
      ...overrides,
    });
    const app = files.get('app.js');
    for (const m of app.matchAll(/^import \{([^}]*)\} from '\/([^']+)';$/gm)) {
      const mod = await import(rewrite(m[2]));
      for (const name of m[1].split(',')) context[name.trim()] = mod[name.trim()];
    }
    const machines = context.fleetMachines;
    context.fleetMachines = (input, options) => machines(input, {now: context.Date.now() / 1000, ...options});
    const decl = app.indexOf('let streamRetry');
    const start = app.lastIndexOf('openStream();');
    assert.ok(decl >= 0 && start > decl, 'streamRetry must be declared before the startup openStream call');
    assert.doesNotThrow(() => runInContext(app.replace(/^import .*$/gm, ''), context, { filename: 'app.js' }));
    return {doc, run: code => runInContext(code, context)};
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('the built edition starts app.js after transport declarations exist', async () => {
  await bootEdition();
});

test('a throwing stream constructor starts polling and schedules a retry', async () => {
  const reads = [];
  const {run} = await bootEdition({
    EventSource: class { constructor() { throw new Error('unsupported'); } },
    fetch: async path => { reads.push(path); return {ok: false}; },
  });
  assert.ok(reads.includes('/api/snapshot'));
  assert.equal(run('pollActive && streamRetry !== null'), true);
});

test('the edition discards late idle reads and isolates demo transitions', async () => {
  const reads = [];
  const {run} = await bootEdition({fetch: () => new Promise(resolve => reads.push(status =>
    resolve({ok: true, json: async () => ({status})})))});
  const old = run('pollModelControl()'), recent = run('pollModelControl()');
  reads[1]('running'); await recent;
  reads[0]('idle'); await old;
  assert.equal(run('modelControlStatus.status'), 'running');
  const pending = run('pollModelControl()');
  run('acceptSnapshot({demo:true})');
  reads[2]('idle'); await pending;
  assert.equal(run('modelControlStatus'), null);
});

async function editionReadings() {
  let now = 100;
  const sample = {schemaVersion: 1, host: 'mac', sampledAt: now, inventoryComplete: true, activityKnown: true,
    models: [{host: 'mac', id: 'a', state: 'idle', loaded: true, ageSeconds: 0}],
    sources: [{id: 'lmstudio-api', state: 'live', label: 'LM Studio', modelsComplete: true, ageSeconds: 0}],
    fleetState: {schemaVersion: 1, facts: ['machine', 'lane'].map(scope => ({
      id: scope, scope, state: scope === 'machine' ? 'reported' : 'endpoint answering', completeness: 'complete',
      observedAt: new Date(100000).toISOString(), expiresAt: new Date(103000).toISOString(),
      evidence: {trust: 'local', state: 'up', modelsComplete: true, loadedCount: 1, busyCount: 0},
    }))}};
  const {doc, run} = await bootEdition({sample, Date: class extends Date { static now() { return now * 1000; } }});
  const paint = () => run('feedStream.snapshot({data:JSON.stringify(sample)});renderSummary();paintEditionComponents()');
  paint();
  return {sample, paint, run, el: id => doc.getElementById(id), expire() { now += 8; run('updateFreshness()'); }};
}

test('the edition counters name local models and track freshness', async () => {
  const {el, expire} = await editionReadings();
  const group = el('activeCount').parentNode.parentNode;
  assert.match(group.getAttribute('aria-label'), /local model/i);
  assert.match(group.textContent, /0busy models.*1loaded models/i);
  assert.doesNotMatch(group.textContent, /lane/i);
  assert.match(el('feedFreshness').textContent, /fresh/i);
  expire();
  assert.match(el('feedFreshness').textContent, /stale/i);
  assert.equal(el('connection').textContent, 'STALE FEED');
});

test('incomplete inventory and stale sources stay unknown in the edition', async () => {
  const {sample, paint, run, el, expire} = await editionReadings();
  sample.models = [];
  sample.inventoryComplete = false;
  sample.sources[0].modelsComplete = false;
  paint();
  assert.match(el('componentModels').textContent, /loaded count unknown/i);
  assert.match(run('vitalsInput().vitals.mac.detail'), /loaded unknown.*activity unknown/i);
  expire();
  assert.equal(el('sources').children[0].children[1].textContent, 'stale');
});

test('the generated simple face binds REST unload to the reviewed instance', async () => {
  const {files} = buildEdition(editionUpstream());
  const url = name => 'data:text/javascript;base64,' + Buffer.from(files.get(name)
    .replace(/from '\/([^']+)'/g, (_, dep) => 'from ' + JSON.stringify(url(dep)))).toString('base64');
  const {mountSimpleView} = await import(url('simple-view.mjs'));
  const document = fakeDocument(files.get('index.html')), writes = [];
  const model = {host: 'mac', id: 'm', modelKey: 'm', source: 'lmstudio-api', loaded: true, state: 'loaded',
    loadedInstanceIds: ['one']};
  const snapshot = {sampledAt: 100, models: [model], sources: [{id:'lmstudio-api', state:'live'}],
    modelControl: {supported: true, unloadMode: 'instance'}};
  let emit;
  const store = {subscribe(fn) { emit = () => fn({snapshot, snapshotStatus: {available: true, fresh: true}}); emit(); }, start() {}};
  mountSimpleView({document, store, window: {agiwPrefs: {view: 'simple'}, addEventListener() {}},
    now: () => 100, setInterval() {}, clearInterval() {},
    fetch: async (_, options) => {
      if (options.method === 'POST') writes.push(JSON.parse(options.body));
      return {ok: true, json: async () => ({status: 'idle'})};
    }});
  await new Promise(resolve => setImmediate(resolve));
  const body = document.getElementById('svBody');
  const click = label => body.querySelectorAll('button').find(b => b.textContent === label).listeners.click[0]();
  click('Unload m');
  model.loadedInstanceIds = ['two'];
  emit();
  assert.match(body.textContent, /cancelled.*instance/i);
  assert.equal(writes.length, 0);
  click('Unload m');
  await click('Confirm action');
  assert.deepEqual(writes, [{action:'unload', modelId:'two', modelKey:'m'}]);
});

test('the Mac edition confirm dialog names this Mac without stray quotes', () => {
  const {files} = buildEdition(editionUpstream());
  assert.match(files.get('app.js'), /target:`This Mac · \$\{target\}`/);
});
