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

test('null session counts render unknown and a counted zero stays zero', () => {
  const usage = row => renderModel({lanes:[{id:'lane', label:'Lane', usage:row, state:'unknown'}]}, now).lanes[0].usage;
  assert.equal(usage({runs_started_24h: null}), 'unknown');
  assert.equal(usage({runs_started_24h: 0}), '0 runs/24h');
  assert.equal(usage({active_sessions: null}), 'unknown');
  assert.equal(usage({active_sessions: 0}), '0 sessions');
  assert.equal(usage({runs_started_24h: null, used_percent: 3}), '3% used');
});

test('live null-heavy samples retain usage counters without inventing metrics', () => {
  const view = renderModel(live, Date.parse('2026-11-30T21:06:26Z'));
  const codex = view.lanes.find(lane => lane.id === 'codex-cli');
  assert.equal(codex.tok, 'unknown'); assert.equal(codex.model, 'unknown');
  assert.equal(codex.usage, '3 runs/24h · 3% used'); assert.match(codex.rate, /^ok 3% \(resets/);
  assert.equal(view.lanes.find(lane => lane.id === 'claude-code').usage, '2 sessions');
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
  assert.equal(map.freshness.textContent,'Last update 0s ago');
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — up');
  app.stop();
});

test('late successful suite poll clears the stale state', async () => {
  let calls=0, clock=now, resolveLate;
  const callbacks={};
  const makeNode=()=>({textContent:'',children:[],append(...items){this.children.push(...items);},replaceChildren(...items){this.children=[...items];},setAttribute(){},addEventListener(){}});
  const map=Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id=>[id,makeNode()]));
  const doc={hidden:false,getElementById:id=>map[id],createElement:tag=>({...makeNode(),tag}),addEventListener(){}};
  const next={...fixture,lanes:fixture.lanes.map(lane=>lane.id==='agiw-suite'?{...lane,state:'degraded'}:lane)};
  const app=mountSuite({document:doc,window:{},fetch:()=>++calls===1?Promise.resolve({ok:true,json:async()=>fixture}):new Promise(resolve=>{resolveLate=resolve}),now:()=>clock,setInterval:(fn,delay)=>(callbacks[delay]=fn,delay),clearInterval(){}});
  await app.poll();
  const pending=app.poll(); await Promise.resolve();
  clock+=20_000; callbacks[1000]();
  assert.match(map.freshness.textContent,/^Stale ·/);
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
  assert.equal(calls,2);
  assert.match(map.freshness.textContent,/^Stale ·/);
  assert.equal(map.pipeline.children[0].children[1].textContent,'AGIW Suite — unknown');
  resolveHang({ok:false}); await pending;
  app.stop();
});
