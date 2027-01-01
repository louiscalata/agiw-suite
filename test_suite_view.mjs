import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {renderModel, formatRetry, mountSuite} from './web/suite.mjs';

const fixture = JSON.parse(readFileSync(new URL('./test_support/suite-fixture.json', import.meta.url), 'utf8'));
const live = JSON.parse(readFileSync(new URL('./test_support/suite-live-sample.json', import.meta.url), 'utf8'));
const now = Date.parse('2026-11-30T20:00:05Z');

test('missing values render unknown and preserves observed zero', () => {
  const view = renderModel(fixture, now);
  const lane = view.lanes.find(item => item.id === 'agiw-suite');
  assert.equal(lane.model, 'suite'); assert.equal(lane.queue, '0'); assert.equal(lane.p95, '0.1');
  const absent = view.lanes.find(item => item.id === 'nisi');
  assert.equal(absent.model, 'unknown'); assert.equal(absent.tok, 'unknown');
});

test('retry countdown uses observed_at and clamps at zero', () => {
  assert.equal(formatRetry({limited:true, retry_after_s:60, observed_at:'2026-11-30T20:00:00Z'}, now), '429 retry 55s');
  assert.equal(formatRetry({limited:true, retry_after_s:2, observed_at:'2026-11-30T20:00:00Z'}, now), '429 retry 0s');
});

test('limited retry prefers resets_at over a remaining interval counted from observation', () => {
  const at = Date.parse('2026-12-01T12:08:00Z');
  assert.equal(formatRetry({
    limited: true, retry_after_s: 120, resets_at: '2026-12-01T12:10:00Z', observed_at: '2026-12-01T12:00:00Z',
  }, at), '429 retry 2m');
});

test('retry countdown accepts Unix seconds on the limit or its lane, including zero', () => {
  const rate = {limited:true, retry_after_s:60};
  const seconds = now / 1000 - 5;
  assert.equal(formatRetry({...rate, observed_at:seconds}, now), '429 retry 55s');
  assert.equal(formatRetry(rate, now, seconds), '429 retry 55s');
  assert.equal(formatRetry({...rate, observed_at:0}, 5000, 4), '429 retry 55s');
  assert.equal(formatRetry({...rate, observed_at:seconds}, now + 60000), '429 retry 0s');
});

test('retry countdown humanizes all duration ranges without zero leading units', () => {
  const expected = [[0,'0s'],[59,'59s'],[3599,'59m'],[3600,'1h 0m'],[90000,'1d 1h']];
  for (const [seconds, label] of expected) {
    assert.equal(formatRetry({limited:true,retry_after_s:seconds}, now), `429 retry ${label}`);
  }
});

test('non-finite retry countdown omits countdown and preserves reset text', () => {
  assert.equal(formatRetry({limited:true, retry_after_s:Infinity, resets_at:'later'}, now), '429');
  assert.equal(formatRetry({limited:true, retry_after_s:NaN}, now), '429');
});

test('tiers follow pipeline order and missing or stale readings are unknown', () => {
  const view = renderModel(fixture, now);
  assert.deepEqual(view.tiers.map(tier => tier.tier), [0,1,2,3]);
  assert.equal(view.tiers[0].lanes[0].id, 'agiw-suite');
  assert.equal(view.tiers[3].onlyIfNeeded, true);
  assert.equal(view.lanes.find(item => item.id === 'mbp-muse').state, 'unknown');
  assert.equal(renderModel(fixture, now + 20_000, true).lanes.find(item => item.id === 'agiw-suite').state, 'unknown');
});

test('lane ages include time in transit and a ledger lane outlives the probe interval', () => {
  const data = {generated_at: 100, pipeline: {order: [['x', 'ledger']]},
    lanes: [{id: 'x', state: 'idle', observed_at: 97, age_s: 0, metrics: {queue: 0}},
      {id: 'ledger', state: 'up', observed_at: 100 - 3600, age_s: null}]};
  const fresh = renderModel(data, 112000);
  assert.deepEqual(fresh.lanes.map(lane => [lane.state, lane.age]), [['idle', '15s'], ['up', '1h']]);
  assert.equal(fresh.lanes[0].queue, '0');
  const late = renderModel(data, 115001);
  assert.deepEqual(late.lanes.map(lane => [lane.state, lane.queue]), [['unknown', 'unknown'], ['unknown', 'unknown']]);
  assert.equal(late.tiers[0].lanes[0].state, 'unknown');
  assert.equal(renderModel({...data, generated_at: null}, 112000).lanes[0].state, 'unknown');
});

test('routes keep newest-first input order, cap at twenty and show local clock times', () => {
  const malicious = {...fixture, pipeline:{...fixture.pipeline, routes:Array.from({length:24}, (_, i) => ({at:`<img ${i}>`,task:'<script>x</script>',lane:'<b>',tier:1,outcome:'ok'}))}};
  const view = renderModel(malicious, now);
  assert.equal(view.routes.length, 20);
  assert.match(view.routes[0][0], /^\d{2}:\d{2}:\d{2}$/);
  const ordered = renderModel({...fixture,pipeline:{...fixture.pipeline,routes:[{at:'2026-11-30T20:00:00Z',task:'new',lane:'jev',tier:0,outcome:'ok'},{at:'2026-11-30T19:00:00Z',task:'old',lane:'jev',tier:0,outcome:'error'}]}}, now);
  assert.deepEqual(ordered.routes.map(route=>route[1]), ['new','old']);
  assert.match(ordered.routes[0][0], /^\d{2}:\d{2}:\d{2}$/);
  const source = readFileSync(new URL('./web/suite.mjs', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /innerHTML/);
  assert.match(source, /textContent\s*=/);
});

test('lane reasons remain available to chip and lane table details', async () => {
  const data={...fixture,lanes:fixture.lanes.map(lane=>lane.id==='jev'?{...lane,reason:'ledger observed'}:lane)};
  const callbacks=[], map=Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,{textContent:'',children:[],append(...xs){this.children.push(...xs)},replaceChildren(...xs){this.children=[...xs]},setAttribute(){},addEventListener(){}}]));
  const doc={hidden:false,getElementById:id=>map[id],createElement:tag=>({tag,textContent:'',children:[],append(...xs){this.children.push(...xs)},replaceChildren(...xs){this.children=[...xs]},setAttribute(k,v){this[k]=v},addEventListener(){}}),addEventListener(){}};
  const app=mountSuite({document:doc,window:{},fetch:async()=>({ok:true,json:async()=>data}),now:()=>now,setInterval:fn=>(callbacks.push(fn),callbacks.length),clearInterval(){}});
  await app.poll();
  const chip=map.pipeline.children[0].children.find(node=>node.textContent.startsWith('Jev'));
  assert.equal(chip.title,'ledger observed');
  assert.equal(chip.textContent,'Jev — down');
  const jevRow=map.lanes.children.find(row=>row.children?.[0]?.children?.[0]?.textContent==='Jev');
  assert.ok(jevRow.children[0].children.some(node=>node.textContent==='ledger observed'));
  app.stop();
});

test('focused lane follows its stable id through refresh and expansion', async () => {
  const doc = {hidden: false, addEventListener() {}};
  const makeNode = () => ({
    children: [],
    listeners: {},
    contains(node) { return this === node || this.children.some(child => child.contains(node)); },
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) {
      if (this.contains(doc.activeElement)) doc.body.focus();
      this.children = nodes;
    },
    focus() { doc.activeElement = this; },
    setAttribute(name, value) { this[name] = value; },
    addEventListener(name, listener) { this.listeners[name] = listener; },
  });
  const nodes = Object.fromEntries(['pipeline', 'lanes', 'routes', 'errors', 'freshness'].map(id => [id, makeNode()]));
  doc.body = makeNode();
  doc.body.focus();
  doc.getElementById = id => nodes[id];
  doc.createElement = makeNode;
  const intervals = new Map();
  let lanes = [{id: 'one', label: 'Same label'}, {id: 'two', label: 'Same label'}];
  const app = mountSuite({
    document: doc, window: {}, now: () => now,
    fetch: async () => ({ok: true, json: async () => ({lanes})}),
    setInterval: (callback, ms) => (intervals.set(ms, callback), ms),
    clearInterval: ms => intervals.delete(ms),
  });
  try {
    await app.poll();
    const buttonAt = index => nodes.lanes.children[index].children[0].children[0];
    buttonAt(2).focus();
    intervals.get(1000)();
    assert.equal(doc.activeElement, buttonAt(2));
    lanes = [lanes[1], lanes[0]];
    await app.poll();
    assert.equal(doc.activeElement, buttonAt(1));
    doc.activeElement.listeners.click();
    assert.equal(doc.activeElement, buttonAt(1));
    assert.equal(doc.activeElement['aria-expanded'], 'true');
    doc.activeElement.listeners.click();
    assert.equal(doc.activeElement, buttonAt(1));
    assert.equal(doc.activeElement['aria-expanded'], 'false');
    lanes = [lanes[1]];
    await app.poll();
    assert.equal(doc.activeElement, doc.body);
  } finally {
    app.stop();
  }
});

test('fixture includes fixed lane ids and all declared states', () => {
  assert.equal(fixture.lanes.length, 14);
  assert.deepEqual(new Set(fixture.lanes.map(lane => lane.state)), new Set(['up','degraded','down','rate_limited','idle','unknown']));
  assert.equal(renderModel(fixture, now).laneGroups.length, 4);
  assert.deepEqual(renderModel(fixture, now).laneGroups.map(group => group.tier), [0,1,2,3]);
});

test('unavailable is rendered as a distinct text state', () => {
  const data={...fixture,lanes:fixture.lanes.map(lane=>lane.id==='codex-free-pool'?{...lane,state:'unavailable'}:lane)};
  const view=renderModel(data,now);
  assert.equal(view.lanes.find(lane=>lane.id==='codex-free-pool').state,'unavailable');
});

test('lanes without tier or pipeline order are grouped as unassigned after tier 3', () => {
  const result = renderModel({...fixture, lanes:[...fixture.lanes,{id:'orphan',label:'Orphan',state:'up',observed_at:'2026-11-30T20:00:00Z'}]});
  assert.equal(result.lanes.find(lane => lane.id === 'orphan').tier, 'unassigned');
  assert.equal(result.laneGroups.at(-1).label, 'Unassigned');
  assert.deepEqual(result.laneGroups.at(-1).lanes.map(lane => lane.id), ['orphan']);
});

test('stale feed hides all readings and stale lane chip state', () => {
  const view = renderModel(fixture, now, true);
  assert.equal(view.lanes.find(lane => lane.id === 'agiw-suite').model, 'unknown');
  assert.equal(view.lanes.find(lane => lane.id === 'agiw-suite').state, 'unknown');
  assert.equal(view.tiers[0].lanes[0].state, 'unknown');
});

test('expired suite readings hide the previous reason with the metrics', () => {
  const data = {generated_at: 84, lanes: [{id: 'x', observed_at: 84, state: 'up',
    reason: 'health ok; 0/2 slots busy', metrics: {slots_busy: 0, slots_total: 2}}]};
  const lane = renderModel(data, 100000).lanes[0];
  assert.equal(lane.stale, true);
  assert.equal(lane.state, 'unknown');
  assert.equal(lane.slots, 'unknown/unknown');
  assert.equal(lane.reason, 'unknown');
});

test('future producer timestamps beyond clock skew stay unknown', () => {
  const data = {generated_at: 3600, lanes: [{id: 'x', observed_at: 3600, state: 'up',
    reason: 'health ok; 0/2 slots busy', metrics: {slots_busy: 0, slots_total: 2}}]};
  const lane = renderModel(data, 100000).lanes[0];
  assert.equal(lane.stale, true);
  assert.equal(lane.state, 'unknown');
  assert.equal(lane.slots, 'unknown/unknown');
  assert.equal(lane.age, 'unknown');
});

test('producer timestamps up to 2 s ahead count as age 0', () => {
  const reading = stamp => ({generated_at: stamp, lanes: [{id: 'x', observed_at: stamp, state: 'up',
    reason: 'health ok; 0/2 slots busy', metrics: {slots_busy: 0, slots_total: 2}}]});
  for (const stamp of [100.05, 102]) {
    const lane = renderModel(reading(stamp), 100000).lanes[0];
    assert.equal(lane.stale, false);
    assert.equal(lane.state, 'up');
    assert.equal(lane.age, '0s');
  }
  const ahead = renderModel(reading(102.001), 100000).lanes[0];
  assert.equal(ahead.stale, true);
  assert.equal(ahead.state, 'unknown');
  assert.equal(ahead.age, 'unknown');
});

test('measured calls_24h render as calls per 24 hours', () => {
  const data = {...fixture, lanes: fixture.lanes.map(lane => lane.id === 'astra'
    ? {...lane, usage: {calls_24h: 7}} : lane)};
  assert.equal(renderModel(data, now).lanes.find(lane => lane.id === 'astra').usage, '7 calls/24h');
  assert.equal(renderModel({...data, lanes: data.lanes.map(lane => lane.id === 'astra'
    ? {...lane, usage: {calls_24h: 0}} : lane)}, now).lanes.find(lane => lane.id === 'astra').usage, '0 calls/24h');
  assert.equal(renderModel({...data, lanes: data.lanes.map(lane => lane.id === 'astra'
    ? {...lane, usage: {calls_24h: null}} : lane)}, now).lanes.find(lane => lane.id === 'astra').usage, 'unknown');
});

test('live null-heavy samples retain usage counters without inventing metrics', () => {
  const view = renderModel(live, Date.parse('2026-11-30T21:06:26Z'));
  const codex = view.lanes.find(lane => lane.id === 'codex-cli');
  assert.equal(codex.tok, 'unknown'); assert.equal(codex.model, 'unknown');
  assert.equal(codex.usage, '3 runs/24h · 3% used'); assert.match(codex.rate, /^ok 3% \(resets/);
  assert.equal(codex.state, 'up');
  assert.equal(view.lanes.find(lane => lane.id === 'jev').age, '22m');
  assert.equal(view.lanes.find(lane => lane.id === 'agiw-suite').state, 'up');
  assert.equal(view.laneGroups[0].label, 'AGIW suite + Nisi + Jev');
  assert.equal(view.tiers[3].onlyIfNeeded, true);
  assert.equal(view.tiers[3].label, 'Mythos / Astra (only if needed)');
  assert.equal(renderModel(live, Date.parse('2026-11-30T21:06:26Z'), true).lanes.find(lane => lane.id === 'codex-cli').state, 'unknown');
});

test('poll loop pauses while hidden, marks failure stale and keeps prior data', async () => {
  const callbacks = [], cleared = [], listeners = {};
  const makeNode = () => ({textContent:'',children:[],append(...items){this.children.push(...items);},replaceChildren(...items){this.children=[...items];},setAttribute(){},addEventListener(){},dataset:{}});
  const map = Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,makeNode()]));
  const doc = {hidden:false, getElementById:id=>map[id], createElement:tag=>({...makeNode(),tag,append(...items){this.children.push(...items);},setAttribute(){},addEventListener(){},replaceChildren(...items){this.children=[...items];}}), addEventListener:(name,fn)=>listeners[name]=fn};
  let fails = false;
  const app = mountSuite({document:doc,window:{},fetch:async()=>{if(fails)throw Error('offline');return {ok:true,json:async()=>fixture};},now:()=>now,setInterval:fn=>(callbacks.push(fn),callbacks.length),clearInterval:id=>cleared.push(id)});
  await app.poll(); assert.match(map.freshness.textContent,/Last update/);
  fails=true; await app.poll(); assert.match(map.freshness.textContent,/Stale/);
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — unknown');
  doc.hidden=true; listeners.visibilitychange(); assert.deepEqual(cleared,[1,2]);
  const count=callbacks.length; listeners.visibilitychange(); assert.equal(callbacks.length,count);
  app.stop();
});


test('hung suite poll marks the last successful feed stale', async () => {
  let clock=now, calls=0;
  const makeNode=()=>({textContent:'',children:[],append(...items){this.children.push(...items);},replaceChildren(...items){this.children=[...items];},setAttribute(){},addEventListener(){}});
  const map=Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,makeNode()]));
  const doc={hidden:false,getElementById:id=>map[id],createElement:tag=>({...makeNode(),tag}),addEventListener(){}};
  let resolveHang;
  const callbacks={};
  const app=mountSuite({document:doc,window:{},fetch:()=>++calls===1?Promise.resolve({ok:true,json:async()=>fixture}):new Promise(resolve=>{resolveHang=resolve}),now:()=>clock,setInterval:(fn,delay)=>(callbacks[delay]=fn,delay),clearInterval(){}});
  await app.poll();
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — up');
  const pending=app.poll();
  assert.strictEqual(app.poll(),pending);
  await Promise.resolve();
  clock+=20_000; callbacks[1000]();
  assert.equal(calls,2);
  assert.equal(typeof resolveHang,'function');
  assert.match(map.freshness.textContent,/^Stale ·/);
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — unknown');
  if (resolveHang) {
    resolveHang({ok:false}); await pending;
    assert.match(map.freshness.textContent,/^Stale ·/);
    assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — unknown');
  }
  app.stop();
});

test('delayed snapshots stay stale and a hung body cannot block or overwrite the next poll', async () => {
  let clock = now, calls = 0, signal, finish;
  const nodes = {}, make = () => ({children: [], append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = items; }, setAttribute() {}, addEventListener() {}});
  const doc = {hidden: false, getElementById: id => nodes[id] = make(), createElement: make, addEventListener() {}};
  const data = at => ({generated_at: at, pipeline: {order: [['x']]},
    lanes: [{id: 'x', state: 'idle', age_s: 0, observed_at: at}]});
  const app = mountSuite({document: doc, window: {}, now: () => clock, setInterval: () => 1, clearInterval() {},
    fetch: async (_, options) => {
      calls++;
      if (calls === 2) {
        signal = options?.signal;
        return {ok: true, json: () => new Promise(resolve => { finish = resolve; })};
      }
      return {ok: true, json: async () => data((clock - (calls === 1 ? 20000 : 0)) / 1000)};
    }});
  try {
    await app.poll();
    assert.equal(nodes.freshness.textContent, 'Stale · Last update 20s ago');
    assert.equal(nodes.pipeline.children[0].children[1].textContent, 'x — unknown');
    assert.equal(nodes.lanes.children[1].children.at(-1).textContent, '20s');
    const pending = app.poll();
    await new Promise(resolve => setImmediate(resolve));
    clock += 40000;
    app.render();
    const retry = app.poll();
    assert.notEqual(retry, pending);
    assert.equal(signal.aborted, true);
    await Promise.all([pending, retry]);
    assert.equal(calls, 3);
    finish(data(now / 1000));
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(nodes.freshness.textContent, 'Last update 0s ago');
    assert.equal(nodes.pipeline.children[0].children[1].textContent, 'x — idle');
  } finally { app.stop(); }
});

test('initial pending suite poll is unknown without claiming stale history', async () => {
  let resolvePoll;
  const callbacks=[];
  const makeNode=()=>({textContent:'',children:[],append(...items){this.children.push(...items);},replaceChildren(...items){this.children=[...items];},setAttribute(){},addEventListener(){}});
  const map=Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,makeNode()]));
  const doc={hidden:false,getElementById:id=>map[id],createElement:tag=>({...makeNode(),tag}),addEventListener(){}};
  const app=mountSuite({document:doc,window:{},fetch:()=>new Promise(resolve=>{resolvePoll=resolve}),now:()=>now,setInterval:fn=>(callbacks.push(fn),callbacks.length),clearInterval(){}});
  await Promise.resolve();
  app.render();
  assert.equal(map.freshness.textContent,'Last update unknown');
  assert.equal(map.pipeline.children.length,0);
  resolvePoll({ok:true,json:async()=>fixture});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(map.freshness.textContent,'Last update 5s ago');
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — up');
  app.stop();
});

test('late successful suite poll clears the stale state', async () => {
  let calls=0, clock=now, resolveLate;
  const callbacks={};
  const makeNode=()=>({textContent:'',children:[],append(...items){this.children.push(...items);},replaceChildren(...items){this.children=[...items];},setAttribute(){},addEventListener(){}});
  const map=Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,makeNode()]));
  const doc={hidden:false,getElementById:id=>map[id],createElement:tag=>({...makeNode(),tag}),addEventListener(){}};
  const app=mountSuite({document:doc,window:{},fetch:()=>++calls===1?Promise.resolve({ok:true,json:async()=>fixture}):new Promise(resolve=>{resolveLate=resolve}),now:()=>clock,setInterval:(fn,delay)=>(callbacks[delay]=fn,delay),clearInterval(){}});
  await app.poll();
  const pending=app.poll(); await Promise.resolve();
  clock+=11_000; callbacks[1000]();
  assert.match(map.freshness.textContent,/^Stale ·/);
  const stamp = new Date(clock).toISOString();
  const next = {...fixture, generated_at: stamp, lanes: fixture.lanes.map(lane =>
    lane.id === 'agiw-suite' ? {...lane, state: 'degraded', observed_at: stamp} : lane)};
  resolveLate({ok:true,json:async()=>next});
  await pending;
  assert.equal(map.freshness.textContent,'Last update 0s ago');
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — degraded');
  app.stop();
});

test('resuming the suite page renders age before a hung poll settles', async () => {
  let calls=0, clock=now, resolveHang;
  const listeners={}, callbacks={};
  const makeNode=()=>({textContent:'',children:[],append(...items){this.children.push(...items);},replaceChildren(...items){this.children=[...items];},setAttribute(){},addEventListener(){}});
  const map=Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,makeNode()]));
  const doc={hidden:false,getElementById:id=>map[id],createElement:tag=>({...makeNode(),tag}),addEventListener:(name,fn)=>listeners[name]=fn};
  const app=mountSuite({document:doc,window:{},fetch:()=>++calls===1?Promise.resolve({ok:true,json:async()=>fixture}):new Promise(resolve=>{resolveHang=resolve}),now:()=>clock,setInterval:(fn,delay)=>(callbacks[delay]=fn,delay),clearInterval(){}});
  await app.poll();
  const pending=app.poll(); await Promise.resolve();
  doc.hidden=true; listeners.visibilitychange();
  clock+=20_000;
  doc.hidden=false; listeners.visibilitychange();
  await Promise.resolve();
  assert.equal(calls,3, 'resume starts a new request after cancelling the hidden one');
  assert.match(map.freshness.textContent,/^Stale ·/);
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — unknown');
  resolveHang({ok:false}); await Promise.all([pending, app.poll()]);
  app.stop();
});
