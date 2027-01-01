// Reviewed migration from the 317aad2 rules onto the current Jaryo web.
// Pins below are literals. They are not computed from the file being built.
// A statement that no longer exists is not given a dummy element: its rule is dropped
// only when the key is absent. A statement that is still present keeps its removal.
import { splitJs } from './engine.mjs';

export const PINS = {
  'app.js': {
    'function:renderList': 'b912f611e8c39de8c5db3807d80a4b4b34c9fb3198347faf1ae81520d3a38f2a',
    'function:renderInspector': '50c564dee8ecdcd342b1e6daedcfca72e3ec98454f34a33ebb76239100059fee',
    'function:inspectorBody': '063eadd12d961d84e4cae5a67ef1021da8f1c472c0a29f39c26af26d075ccbf3',
    'function:renderVitals': '0044304d29b5ea42f7e5f0b3dea21caa1516c2859e8050e6dc7aaab5dcfeaee8',
    'const:INSPECTOR_EYEBROW': 'e0d88566ac70bd0420289911192fb369018c65fe16262a65f8ba45b6c0a614fc',
    'function:openStream': '836c16aa24e4cf795303a2adf303534eacc8e4dcbdcb13f6829132d7f265d893',
    'function:vitalsInput': '0736c28d18d9b73ab5df3f309823798dde4692089f1543fc9d2c09ccded0bde7',
  },
  'map-layout.mjs': {
    'function:vitalsView': '73788b19ed87177b2be8ad042a6df061b8153a5f74a6df47111ce4f7b98d09ec',
  },
};

const TRANSPORT = [
  'var feedStopped=false,streamLastSnapshotAt=typeof streamLastSnapshotAt==="number"?streamLastSnapshotAt:0,streamNewestSampledAt=typeof streamNewestSampledAt==="number"?streamNewestSampledAt:-1,pollController=pollController||null;',
  'function acceptSnapshot(data){if(Boolean(snapshot?.demo)!==Boolean(data?.demo)){modelControlError="";modelControlStatus=null;modelControlEpoch++;}snapshot=data;}',
  'function checkStreamHealth(){if(feedStopped||document.hidden||!feedStream)return;if(performance.now()-streamLastSnapshotAt<10000)return;streamFailed();}',
  'setInterval(checkStreamHealth,1000);',
  "window.addEventListener('pagehide',()=>{feedStopped=true;pollController?.abort();const source=feedStream;feedStream=null;source?.close();clearTimeout(streamRetry);streamRetry=null;stopPolling();});",
  "window.addEventListener('pageshow',()=>{if(!feedStopped)return;feedStopped=false;openStream();});",
  'window.agiwFeed=Object.freeze({snapshot:()=>snapshot,fresh:()=>fresh()});',
  "document.documentElement.dataset.svReady='1';",
].join('\n');

// Upstream now owns the stream in the monitor store, so the edition still supplies
// the reviewed EventSource helpers that its openStream replacement calls.
const TRANSPORT_HELPERS = [
  'const validSnapshot=data=>Boolean(data)&&data.schemaVersion===1&&Array.isArray(data.models)&&Array.isArray(data.sources)&&Number.isFinite(data.sampledAt);',
  'const streamBackoff=attempt=>Math.min(30000,5000*2**Math.min(3,Math.max(0,Math.floor(Number(attempt))||0)));',
  'let streamRetry=null,streamAttempt=0,pollActive=false,pollGeneration=0,pollTimer=null;',
  "function streamFailed(){if(feedStopped)return;const source=feedStream;feedStream=null;source?.close();startPolling();if(streamRetry===null)streamRetry=setTimeout(openStream,streamBackoff(streamAttempt++));}",
  'function startPolling(){if(feedStopped||pollActive)return;pollActive=true;poll(++pollGeneration);}',
  'function stopPolling(){pollActive=false;pollGeneration++;clearTimeout(pollTimer);pollTimer=null;pollController?.abort();pollController=null;}',
  "async function poll(generation=pollGeneration){if(feedStopped||generation!==pollGeneration||!pollActive)return;const started=performance.now(),c=new AbortController(),timer=setTimeout(()=>c.abort(),1800);pollController=c;try{const r=await fetch('/api/snapshot',{cache:'no-store',signal:c.signal});if(!r.ok)throw new Error('Unavailable');const data=await r.json();if(feedStopped||generation!==pollGeneration)return;if(!validSnapshot(data))throw new Error('Invalid snapshot');connected=true;if(!paused){acceptSnapshot(data);render();}}catch(_){if(!feedStopped&&generation===pollGeneration)connected=false;}finally{clearTimeout(timer);if(pollController===c)pollController=null;if(!feedStopped&&generation===pollGeneration&&pollActive){updateFreshness();pollTimer=setTimeout(()=>poll(generation),Math.max(100,1000-(performance.now()-started)));}}}",
].join('\n');

const FACTORY = [
  'export const FACTORY_STATION = Object.freeze({ width: 140, height: 64, column: 180, row: 96 });',
  'export function factoryLayout(runtimeCount, clients, { viewportWidth = 820, viewportHeight = 640, localOnly = true, sample = false } = {}) {',
  '  const width = Number.isFinite(viewportWidth) ? Math.max(416, viewportWidth) : 820;',
  '  const cols = width < 620 ? 2 : 3, portrait = cols === 2;',
  '  const left = 110, centerX = left + (cols - 1) * FACTORY_STATION.column / 2;',
  '  const at = (slot, top) => ({ x: left + (slot % cols) * FACTORY_STATION.column,',
  '    y: top + Math.floor(slot / cols) * FACTORY_STATION.row });',
  '  const runtime = localOnly ? { x: centerX, y: 70 } : at(0, 70);',
  '  const modelTop = localOnly ? 220 : 70 + Math.ceil(7 / cols) * FACTORY_STATION.row + 100;',
  '  const runtimeModels = Array.from({ length: runtimeCount }, (_, i) => at(i, modelTop));',
  '  const labels = [',
  '    { text: `${sample ? "SAMPLE MODELS" : "LOCAL MODELS"} · ${runtimeCount}`, x: centerX, y: modelTop - 62, align: "middle", kind: "local" },',
  '    { text: "OBSERVATION LINKS · NOT TASK ROUTES", x: centerX, y: 12, align: "middle", kind: "mac" },',
  '  ];',
  '  return { runtime, runtimeModels, labels, portrait };',
  '}',
  'export function observationRoute(from, to) {',
  '  return `M ${from.x} ${from.y} L ${to.x} ${to.y}`;',
  '}',
].join('\n');

const SCREENS = [
  '<section id="screenComponents" hidden>',
  '<p class="eyebrow">INCLUDED IN THIS EDITION</p>',
  '<h2>Local model server</h2>',
  '<p id="componentServer">Unknown until a snapshot arrives.</p>',
  '<p id="componentModels">Models unknown.</p>',
  '<p>This edition does not include a package self-check or a hosted connection. There is no control here for either one.</p>',
  '</section>',
  '<section id="screenIdentity" hidden>',
  '<h2 class="edition-word">AGIW</h2>',
  '<p>The name is the identity. There is no separate symbol.</p>',
  '<p class="edition-word">AGIW</p>',
  '<details><summary>Typeface notes</summary>',
  '<p>TYPE ONLY. The name AGIW is set in Inter when that font is installed. Provisional, not a chosen font. D4 Split is rejected. If Inter is absent, the stack is Liberation Sans, then Noto Sans. Weight 600. Tracking is 0.02em.</p>',
  '</details></section>',
].join('');

// The edition does not ship web/jaryo.mjs, so it carries the same display preference contract
// (docs/monitor-preferences.md): Theme and Text size, read from this page's storage, then from
// window.agiwPreferenceSeed, then the default; saved only when a person changes one; and one
// agiw:preferences event with both keys after each change. The zoom rules are in the style.css append.
export const PREFERENCE_RUNTIME = `
const EDITION_THEMES=['system','light','dark'],EDITION_TEXT_SIZES=['100','125','150','200'];
function editionPreferenceValid(key,value){
  if(typeof value!=='string')return null;
  if(key==='agiw-theme')return EDITION_THEMES.includes(value)?value:null;
  if(key==='agiw-text-size')return EDITION_TEXT_SIZES.includes(value)?value:null;
  return null;
}
function editionPreference(key){
  let stored=null;
  try{stored=window.localStorage?.getItem(key)??null;}catch(_){stored=null;}
  const saved=editionPreferenceValid(key,stored);
  if(saved)return saved;
  try{
    const seed=window.agiwPreferenceSeed;
    if(!seed||typeof seed!=='object'||Array.isArray(seed)||!Object.prototype.hasOwnProperty.call(seed,key))return null;
    return editionPreferenceValid(key,seed[key]);
  }catch(_){return null;}
}
function editionPublish(){
  const data=document.documentElement.dataset;
  const detail=Object.freeze({'agiw-theme':editionPreferenceValid('agiw-theme',data.themeChoice)||'system','agiw-text-size':editionPreferenceValid('agiw-text-size',data.textSize)||'100'});
  try{window.dispatchEvent(new window.CustomEvent('agiw:preferences',{detail}));}catch(_){}
  return detail;
}
function editionTheme(choice,{save=true}={}){
  const mode=EDITION_THEMES.includes(choice)?choice:'system';
  const light=window.matchMedia('(prefers-color-scheme: light)').matches===true;
  document.documentElement.dataset.theme=mode==='system'?(light?'light':'dark'):mode;
  document.documentElement.dataset.themeChoice=mode;
  if(save){try{window.localStorage?.setItem('agiw-theme',mode);}catch(_){}}
  const select=document.getElementById('jaryoTheme');
  if(select)select.value=mode;
  return mode;
}
function editionTextSize(value,{save=true}={}){
  const size=editionPreferenceValid('agiw-text-size',String(value))||'100';
  document.documentElement.dataset.textSize=size;
  if(save){try{window.localStorage?.setItem('agiw-text-size',size);}catch(_){}}
  return size;
}
function mountEditionTextSize(){
  const existing=document.getElementById('jaryoTextSize');
  if(existing)return existing;
  const theme=document.getElementById('jaryoTheme')?.closest?.('.j-theme');
  if(!theme?.after)return null;
  const label=document.createElement('label');
  label.className='j-theme j-text-size';
  label.append(document.createTextNode('Text size'));
  const select=document.createElement('select');
  select.id='jaryoTextSize';
  select.setAttribute('aria-label','Text size');
  for(const size of EDITION_TEXT_SIZES){const option=document.createElement('option');option.value=size;option.textContent=size+'%';select.append(option);}
  select.value=document.documentElement.dataset.textSize||'100';
  select.addEventListener('change',()=>{select.value=editionTextSize(select.value);editionPublish();});
  label.append(select);
  theme.after(label);
  return select;
}
{
  editionTextSize(editionPreference('agiw-text-size'),{save:false});
  editionTheme(editionPreference('agiw-theme')||'system',{save:false});
  const select=document.getElementById('jaryoTheme');
  select?.addEventListener('change',()=>{editionTheme(select.value);editionPublish();});
  const media=window.matchMedia('(prefers-color-scheme: light)');
  const onScheme=()=>{if(document.documentElement.dataset.themeChoice==='system')editionTheme('system',{save:false});};
  if(typeof media.addEventListener==='function')media.addEventListener('change',onScheme);
  mountEditionTextSize();
}
`.trim();

/** Zoom for the edition's Text size; simple-view.css keeps the overview layouts for 150 and 200 percent. */
export const TEXT_ZOOM = [
  'html[data-text-size="125"] body{zoom:1.25}',
  'html[data-text-size="150"] body{zoom:1.5}',
  'html[data-text-size="200"] body{zoom:2}',
].join('\n');

const SCREEN_RUNTIME = `
function editionScreenButtons(nav){
  const out=[];
  const walk=node=>{for(const child of node.children||[]){if(child.dataset&&child.dataset.screen)out.push(child);walk(child);}};
  if(nav)walk(nav);
  return out;
}
function showEditionScreen(name){
  const screens=['overview','map','components','identity'];
  if(!screens.includes(name))name='overview';
  document.documentElement.dataset.screen=name;
  const components=document.getElementById('screenComponents'),identity=document.getElementById('screenIdentity');
  if(components)components.hidden=name!=='components';
  if(identity)identity.hidden=name!=='identity';
  editionScreenButtons(document.querySelector('.j-nav')).forEach(button=>{
    const on=button.dataset.screen===name;
    if(on)button.setAttribute('aria-current','page');
    else button.removeAttribute('aria-current');
  });
  if(name==='components')paintEditionComponents();
  if(name==='map')window.dispatchEvent(new Event('resize'));
}
function paintEditionComponents(){
  const server=document.getElementById('componentServer'),models=document.getElementById('componentModels');
  if(!server||!models)return;
  const snap=window.agiwFeed?.snapshot?.()||null,fresh=window.agiwFeed?.fresh?.()===true;
  if(!snap){server.textContent='Unknown until a snapshot arrives.';models.textContent='Models unknown.';return;}
  const sources=Array.isArray(snap.sources)?snap.sources:[];
  const local=sources.find(item=>item&&(item.id==='lmstudio-api'||item.id==='lms-ps'));
  server.textContent=!local?'No local server is in this snapshot.':!fresh?'The last local server sample is stale.':\`\${local.label||'Local server'} · \${local.state||'unknown'}\`;
  const rows=Array.isArray(snap.models)?snap.models.filter(item=>item&&item.host!=='linux'):[];
  const counts=fresh&&typeof localModelCounts==='function'?localModelCounts(snap):null;
  models.textContent=counts?\`\${counts.installed} models in this snapshot · \${counts.loaded} loaded.\`:\`\${rows.length} models in this snapshot · loaded count unknown.\`;
}
{
  const nav=document.querySelector('.j-nav');
  nav?.addEventListener('click',event=>{
    const button=event.target.closest?.('[data-screen]');
    if(!button||!nav.contains(button))return;
    showEditionScreen(button.dataset.screen);
  });
  nav?.addEventListener('keydown',event=>{
    const buttons=editionScreenButtons(nav);
    const index=buttons.indexOf(document.activeElement);
    if(index<0)return;
    const next=event.key==='ArrowDown'||event.key==='ArrowRight'?buttons[index+1]:event.key==='ArrowUp'||event.key==='ArrowLeft'?buttons[index-1]:null;
    if(!next)return;
    event.preventDefault();
    next.focus();
    showEditionScreen(next.dataset.screen);
  });
  showEditionScreen(document.documentElement.dataset.screen||'overview');
  setInterval(()=>{if(document.documentElement.dataset.screen==='components')paintEditionComponents();},1000);
}
`.trim();

const occurrences = (text, needle) => text.split(needle).length - 1;

function statementMap(source) {
  if (!source) return new Map();
  return new Map(splitJs(source).statements.map(statement => [statement.key, statement]));
}

// The imported rule module is shared by every build in the process. Snapshot it once and
// install a fresh copy on each call so a filtered drop list cannot leak into the next build.
const ruleBaselines = new WeakMap();

function installFreshRules(rules) {
  if (!ruleBaselines.has(rules)) ruleBaselines.set(rules, structuredClone({ js: rules.js, html: rules.html, css: rules.css }));
  const fresh = structuredClone(ruleBaselines.get(rules));
  for (const bucket of ['js', 'html', 'css']) {
    const live = rules[bucket];
    const next = fresh[bucket];
    if (!live || !next) continue;
    for (const key of Object.keys(live)) if (!Object.hasOwn(next, key)) delete live[key];
    for (const [key, spec] of Object.entries(next)) live[key] = spec;
  }
}

// Legacy anchors the Jaryo sources replaced: statement, old anchor, new anchor, and a word that must
// be gone with the old one. Retire a rule only when all three hold, so a reworded copy of the removed
// logic still fails the build.
const SUPERSEDED_EDITS = [
  ['function:models', "(snapshot?.host==='windows'?3:m.host==='windows'?30:3)", 'const evidence=modelFreshness(m,elapsed);', '?30:3'],
  ['function:renderGlows', "['pipeline','jev'].includes(n.kind)?n.color:null", 'webGlows(graph.nodes,{fresh:fresh()&&!forcedColors()})', 'jev'],
  ['function:renderGraph', "const web=view==='runtime'?null:renderWeb();if(view==='runtime'){$('web').replaceChildren();webLayout=null;webMotion?.stop();}", 'const web=renderWeb();\n'],
  ['function:renderGraph', "view==='runtime'?observationRoute(a,b):edgeCurvePath(geometry)", 'edgeCurvePath(geometry)', 'observationRoute'],
  ['function:visibleMapArea', 'Math.max(74,heading.bottom-box.top+16,bannerBottom)', 'Math.max(74,heading.bottom-box.top+16,bannerBottom,tableBottom)'],
  ['function:updateFreshness', 'renderInferenceReceipts();', 'updateOnlineCodeMode();if(!fresh()&&!paused&&snapshot){renderSummary();', 'renderInferenceReceipts'],
  // bindMonitorTabs and renderMonitorTabs were inserted into the same startup line. Either
  // shape replaces the older anchor; both calls belong to dropped functions.
  ['new:ResizeObserver', 'setInterval(pollOnlineCodeAction,1000);pollOnlineCodeAction();', [
    'setInterval(pollOnlineCodeAction,1000);bindMonitorTabs();pollOnlineCodeAction();',
    'setInterval(pollOnlineCodeAction,1000);bindMonitorTabs();renderMonitorTabs();pollOnlineCodeAction();',
  ]],
];

function retireSuperseded(spec, map) {
  if (!spec?.edit) return;
  for (const [key, from, next, removed] of SUPERSEDED_EDITS) {
    const edits = spec.edit[key];
    const statement = map.get(key);
    if (!edits || !statement) continue;
    const legacy = edits.find(edit => edit[0] === from);
    if (!legacy) continue;
    const found = occurrences(statement.text, from);
    const nexts = Array.isArray(next) ? next : [next];
    const nextHit = nexts.some(anchor => occurrences(statement.text, anchor) === 1);
    // A duplicate or other unexpected count stays so transformJs can reject it.
    // Only an anchor that is gone is retired.
    if (found !== 0 || !nextHit || (removed && statement.text.includes(removed))) continue;
    const kept = edits.filter(edit => edit[0] !== from);
    if (kept.length) spec.edit[key] = kept;
    else delete spec.edit[key];
  }
}

function stripMissing(spec, map) {
  if (spec.drop) spec.drop = spec.drop.filter(key => map.has(key));
  for (const key of Object.keys(spec.replace || {})) if (!map.has(key)) delete spec.replace[key];
  for (const key of Object.keys(spec.edit || {})) {
    const statement = map.get(key);
    // A missing statement has nothing to edit. A present statement keeps a drifted anchor so
    // transformJs can record the wrong count and stop the build.
    if (!statement) delete spec.edit[key];
  }
  for (const key of Object.keys(spec.dropLines || {})) {
    const statement = map.get(key);
    if (!statement) { delete spec.dropLines[key]; continue; }
    const lines = statement.text.split('\n');
    spec.dropLines[key] = spec.dropLines[key].filter(range => {
      const found = lines.filter(line => line.startsWith(range.from)).length;
      return found === (range.count ?? 1);
    });
    if (!spec.dropLines[key].length) delete spec.dropLines[key];
  }
}

function ensureDrop(spec, map, key) {
  if (map.has(key) && !spec.drop.includes(key)) spec.drop.push(key);
}

function ensureReplace(spec, map, key, pin, text) {
  if (!map.has(key)) return;
  spec.replace[key] = { sha256: pin, text };
  if (spec.dropLines) delete spec.dropLines[key];
  if (spec.edit) delete spec.edit[key];
}

function ensureEdit(spec, map, key, from, to, expected = 1) {
  const statement = map.get(key);
  if (!statement || occurrences(statement.text, from) !== expected) return;
  const edits = spec.edit[key] ||= [];
  if (!edits.some(edit => edit[0] === from)) edits.push(expected === 1 ? [from, to] : [from, to, expected]);
}

/** Mutates the edition rules so the current Jaryo sources match the same removal policy. Idempotent. */
export function adaptEdition(rules, upstream) {
  installFreshRules(rules);
  const maps = new Map();
  for (const name of ['app.js', 'map-layout.mjs', 'model-control-view.mjs', 'usage-format.mjs', 'monitor-store.mjs', 'fleet-state.mjs']) {
    maps.set(name, statementMap(upstream.get(name)));
  }
  for (const [file, pins] of Object.entries(PINS)) {
    const spec = rules.js[file];
    const map = maps.get(file);
    if (!spec?.replace || !map) continue;
    for (const [key, pin] of Object.entries(pins)) {
      if (spec.replace[key] && map.has(key)) spec.replace[key].sha256 = pin;
    }
  }
  for (const [file, spec] of Object.entries(rules.js)) {
    if (file.endsWith('.mjs') || file.endsWith('.js')) stripMissing(spec, maps.get(file) || new Map());
  }
  retireSuperseded(rules.js['app.js'], maps.get('app.js') || new Map());
  const inspector = rules.js['app.js'].replace?.['function:inspectorBody'];
  if (inspector?.text.includes('workflowInspector')) {
    inspector.text = inspector.text.replace('if(workflowInspector(n,body))return;\n  ', '');
  }
  const app = rules.js['app.js'];
  const appMap = maps.get('app.js');
  for (const key of [
    'import:/monitor-tabs.mjs', 'import:/monitor-board.mjs', 'let:monitorDesk',
    'function:desk', 'function:demoRequested', 'function:renderMonitorTabs',
    'function:paintMonitorScope', 'function:bindMonitorTabs', 'function:selectMonitor',
  ]) ensureDrop(app, appMap, key);
  ensureEdit(app, appMap, 'function:render', 'renderMonitorTabs();', '', 2);
  ensureEdit(app, appMap, 'function:render', 'paintMonitorScope();', '');
  ensureEdit(app, appMap, 'function:render', "$('runsTab').hidden=snapshot.host==='windows';if(view==='runs'&&snapshot.host==='windows')view='runtime';", '');
  ensureEdit(app, appMap, 'import:/map-layout.mjs', 'import {constellationLayout,', 'import {factoryLayout,constellationLayout,');
  ensureEdit(app, appMap, 'new:ResizeObserver', 'setInterval(pollOnlineCodeAction,1000);bindMonitorTabs();pollOnlineCodeAction();', '');
  ensureEdit(app, appMap, 'new:ResizeObserver', 'setInterval(pollOnlineCodeAction,1000);bindMonitorTabs();renderMonitorTabs();pollOnlineCodeAction();', '');
  // The replacement openStream reads streamRetry, which the helpers below declare.
  ensureEdit(app, appMap, 'new:ResizeObserver', 'openStream();', '');
  ensureEdit(app, appMap, 'let:feedStream', 'feedStream=false', 'feedStream=null');
  ensureEdit(app, appMap, 'import:/monitor-store.mjs', "import {getMonitorStore} from '/monitor-store.mjs';",
    "import {getMonitorStore,localModelCounts} from '/monitor-store.mjs';");
  ensureEdit(app, appMap, 'function:localRuntimeCounts', "...(host==='windows'?['lane-inventory']:[])", '');
  ensureEdit(app, appMap, 'function:renderGraph', 'const web=renderWeb();\n', 'const web=null;\n');
  ensureEdit(app, appMap, 'function:renderGraph', "const windowsMatches=snapshot?.host==='windows'&&view==='runtime'&&query?new Set(windowsMapListEntries(graph.nodes,{host:'windows',query,hostname:snapshot.hostId}).flatMap(entry=>entry.clientId?[entry.key,`client:${entry.clientId}`]:[entry.key])):null;\n", '');
  ensureEdit(app, appMap, 'function:renderGraph', 'windowsMatches?.has(n.id)||', '');
  ensureEdit(app, appMap, 'function:renderGraph', 'edgeCurvePath(geometry)', "'M '+geometry.sx+' '+geometry.sy+' L '+geometry.ex+' '+geometry.ey");
  ensureEdit(app, appMap, 'function:visibleMapArea', 'Math.max(74,heading.bottom-box.top+16,bannerBottom,tableBottom)', 'Math.max(74,heading.bottom-box.top+16)');
  for (const key of [
    'const:currentPipeline', 'function:windowsLaneLiveRows', 'function:jobEvidence',
    'function:windowsJobsSource', 'function:windowsJobsCurrent', 'const:CHIPS_WINDOWS', 'function:traceGraph',
    'function:activityHistoryComplete', 'function:pcLiveRows', 'function:pcLinkLabel',
    'const:REPAIR_SCOPES', 'function:renderRecordedChecks', 'let:recordedChecksRead',
    'function:loadRecordedChecks', 'function:reviewOnlineCodeAction', 'let:cachedReadinessPolling',
    'function:showCachedReadiness', 'function:readCachedReadiness', 'const:LANE_COLORS',
    'function:fleetView', 'function:registryViews', 'function:registryPc', 'function:registryOverviewMachines',
    'function:registryGraph', 'function:renderRegistryTable', 'function:positionRegistryTable',
    'function:renderFleetAttention', 'function:renderFleetMap', 'function:legacyRuntimeGraph',
    'function:lanePcProcessText', 'const:DIAG_UNAVAILABLE', 'const:diagTime', 'const:diagCode',
    'function:diagnosticsView', 'let:diagnosticsRenderKey', 'function:renderDiagnostics',
    'function:activityPanelRows', 'function:appendRunEvidence', 'function:updateActivityCoverage',
    'function:renderRegistryChips', 'stmt:loadRecordedChecks();setInterval(loadRec',
  ]) ensureDrop(app, appMap, key);
  ensureEdit(app, appMap, 'function:models', ".filter(m=>!(snapshot?.host==='mac'&&registryPc()&&m.host==='windows'))", '');
  ensureReplace(app, appMap, 'function:hasRegistry', '2108e87747d6c76192736db43cca5ce444f6cf7aac7d4a3cb9663d52dc103cea',
    'function hasRegistry(){return false;}');
  ensureReplace(app, appMap, 'function:canonicalNodeId', '9b0d9059eebf3677485640a2241a5d2cf29ca3e7e4f6db15d6929f712cd5c23c',
    'function canonicalNodeId(id){return id;}');
  ensureEdit(app, appMap, 'function:requestModelAction', "${snapshot?.host==='windows'?'This PC':'This Mac'}", "'This Mac'");
  ensureEdit(app, appMap, 'function:updateFreshness', 'if(!snapshot)renderFleetAttention();', '');
  ensureEdit(app, appMap, 'function:fitMap', 'hasRegistry()?1:1.7', '1.7');
  ensureEdit(app, appMap, 'function:fitMap', 'hasRegistry()?.8:.08', '.08');
  ensureEdit(app, appMap, 'function:closeDrawer', "if(invoker?.classList?.contains('fleet-map-node')&&focusEvidenceTarget([...$('fleetMapList').querySelectorAll('button')].find(item=>item.dataset.node===invoker.dataset.node)))return;const map=$('fleetMap');if((!map||map.open)&&focusEvidenceTarget(nodeElements.get(previous)))return;", 'if(focusEvidenceTarget(nodeElements.get(previous)))return;');
  ensureEdit(app, appMap, 'function:closeDrawer', "if(!focusEvidenceTarget($('sidebarToggle')))focusEvidenceTarget($('fleetOverview'));", '');
  ensureEdit(app, appMap, 'function:evidenceTargetVisible', "const map=$('fleetMap');if(map&&!map.open&&map.contains(target))return false;", '');
  ensureEdit(app, appMap, 'function:visibleMapArea', "  const machineTable=$('machineLanes'),tableBottom=machineTable&&!machineTable.hidden?machineTable.getBoundingClientRect().bottom-box.top+18:0;\n", '');
  ensureReplace(app, appMap, 'function:modelFreshness', '9b4b1ec296870ff0003643afb1ca8355687678516966f4ed43948af52e8c12ed',
    "function modelFreshness(m,elapsed=snapshot?Math.max(0,Date.now()/1000-snapshot.sampledAt):0){const age=Number.isFinite(m.ageSeconds)?m.ageSeconds+elapsed:NaN;const expired=!fresh()||!Number.isFinite(age)||age<0||age>3;return{expired,current:!expired&&Number.isFinite(age),activityExpired:false};}");
  ensureReplace(app, appMap, 'function:localActivityKnown', '45fb4a3fbcb79cd7ee26a760cea5526d7c3a6eef01d73a9e8d4c05174d2cc852',
    "function localActivityKnown(rows){return snapshot?.activityKnown===true&&rows.every(m=>typeof m.loaded==='boolean');}");
  ensureReplace(app, appMap, 'function:setView', '62bfbd16e73b95a93ea5132d254407ff8c9c72257eab5a4d681ebee79f5d0b1d',
    "function setView(value){view=value;selected=null;runId=null;userCamera=false;$('drawer').hidden=true;document.querySelectorAll('[data-view]').forEach(b=>b.setAttribute('aria-pressed',String(b.dataset.view===view)));render();}");
  ensureReplace(app, appMap, 'const:CAPTIONED', '78605e9fdefe44ceb706ac3bb5ac6c151fc4ecb11a7b708e3844c1d84273a0e4',
    "const CAPTIONED=new Set(['runtime']);");
  ensureReplace(app, appMap, 'function:placeMacModelCaptions', 'ce79de5fa05c7a0e78acb37a81b9730de6f6bc84000afbc2e993d9fa10a5acd7',
    'function placeMacModelCaptions(){}');
  ensureReplace(app, appMap, 'function:activityComplete', '345738dc605085513f246f033b994eab0f46178090e08b497910981f548b631f',
    "function activityComplete(){const sampled=snapshot?.activity?.sampledAt,age=sampled===undefined?0:Date.now()/1000-sampled;return fresh()&&Number.isFinite(age)&&age>=-1&&age<=3&&snapshot?.activity?.complete===true;}");
  ensureReplace(app, appMap, 'function:runtimeGraph', 'e77373f85b3dd60c9f67ee3bbfed5f4e609283f57182db88d1ade73e82bb72a7',
    "function runtimeGraph(){const rows=models().filter(m=>m.host!=='linux');const region=$('graphRegion');const layout=factoryLayout(rows.length,[],{viewportWidth:region.clientWidth||820,viewportHeight:region.clientHeight||640,sample:snapshot?.demo===true});layout.labels.forEach(addLabel);const root=addNode('runtime',snapshot?.demo===true?'Sample Mac':'This Mac',layout.runtime.x,layout.runtime.y,{root:true,hub:true,r:18,color:'#d7d7d7',subtitle:snapshot?.demo===true?'SAMPLE HUB':'LOCAL HUB',kind:'runtime',factory:true});rows.forEach((m,i)=>{const pos=layout.runtimeModels[i];if(!pos)return;const activity=modelActivity(m);const visual=modelStarSize(m);const subtitle=paused&&ACTIVE.has(m.state)?`At pause: ${STATE[m.state]}`:STATE[m.state]||'Unknown';const n=addNode(`model:${m.host}:${m.id}`,shortName(m.id),pos.x,pos.y,{color:visual.color,r:visual.radius,subtitle,kind:'model',model:m,visual,active:activity.active===true,auraPeriodMs:activity.periodMs,unknown:['unloaded','unknown','stale','loaded'].includes(m.state),factory:true});edge(root.id,n.id,n.color,n.unknown,(i%2?1:-1)*22);});}");
  const poll = appMap.get('function:pollModelControl');
  if (poll) ensureReplace(app, appMap, poll.key, '826bba82a9612d11a31cbb5eeff9277c70c263b5b6965c9652738399dd5f8b61',
    poll.text.replace('if(modelControlPosting)', 'if(snapshot?.demo===true||modelControlPosting)'));
  ensureReplace(app, appMap, 'function:renderSummary', '4c164e7168de9e156d52acdd963c935b7580a27052122be34f8c34c00525bd4f',
    "function renderSummary(){const counts=localRuntimeCounts(),inventory=liveNow()?localModelCounts(snapshot):null,known=!!inventory&&counts.busyCount!==null,active=known?counts.busyCount:null,loadedCount=inventory?.loaded??null;$('activeCount').textContent=active??'—';$('loadedCount').textContent=loadedCount??'—';$('queuedCount').textContent='—';const copy=paused?{lead:'Local runtime',em:'view paused.',sub:'Resume to verify current activity.'}:clockMismatch()?{lead:'Local runtime',em:'clock mismatch.',sub:'Observer timestamp is ahead of this Mac clock.'}:runtimeCopy(fresh(),known,active,!!inventory,loadedCount,null);$('headline').replaceChildren(document.createTextNode(copy.lead),el('br'),el('em',null,copy.em));$('subline').textContent=copy.sub;if(!liveNow())$('subline').textContent+=` ${captureText()}.`;const sourcesLive=liveNow();$('feedFreshness').textContent=paused?'View paused':sourcesLive?'Feed fresh':'Feed stale';if(!snapshot?.sources)return;$('sources').replaceChildren();snapshot.sources.forEach(s=>{const row=el('div','source'),stale=!sourcesLive&&!['error','unavailable'].includes(s.state);row.append(el('strong',null,s.label),el('span',null,stale?'stale':s.state),el('small',null,stale?'Current state unknown':s.detail||''));$('sources').append(row);});const liveSources=snapshot.sources.filter(s=>s.state==='live').length;$('sourceCount').textContent=snapshot?.demo===true?`${snapshot.sources.filter(s=>s.state==='live').length} illustrative live · ${snapshot.sources.filter(s=>s.state==='recorded').length} illustrative recorded`:sourcesLive?`${liveSources} live`:'live unknown';}");
  if (!rules.js['monitor-store.mjs']) {
    rules.js['monitor-store.mjs'] = {
      stripComments: true,
      edit: { 'import:./fleet-state.mjs': [["from './fleet-state.mjs'", "from '/fleet-state.mjs'"]] },
    };
  }
  if (!rules.js['fleet-state.mjs']) rules.js['fleet-state.mjs'] = { stripComments: true, replace: {} };
  ensureReplace(rules.js['fleet-state.mjs'], maps.get('fleet-state.mjs'), 'function:localBusyCount',
    '450d06167c62f3723cbb10f36fa00717eaad96597c5e8c0a3089b021aae6368a',
    'export function localBusyCount(snapshot, machine) { return machine?.busyCount; }');
  const layout = rules.js['map-layout.mjs'];
  const layoutMap = maps.get('map-layout.mjs');
  for (const key of [
    'import:./fleet-state.mjs', 'function:windowsJobsEvidence', 'function:windowsLaneActivitySummary', 'function:windowsMacCaptionShift',
    'function:windowsMapListEntries', 'function:windowsMacListEntries', 'function:windowsSharePublishRow',
    'function:routeReviewCounts', 'function:constellationLayout', 'const:focusedLaneLayout',
    'function:activitySummaryAt', 'function:pcAdaptersView',
    'function:pcReportView', 'function:macReportView', 'function:macPeerView',
    'function:newestRunsFirst', 'function:registryMachineRows', 'function:registryMachineView',
    'function:registryModelName', 'function:registryMapLayout', 'function:machineStatusView',
    'function:agiwPeersRows', 'function:linuxPeerView',
  ]) ensureDrop(layout, layoutMap, key);
  ensureEdit(layout, layoutMap, 'function:machineStatusView', '{mac: 3, windows: 30, linux: 30}', '{mac: 3, linux: 30}');
  ensureEdit(layout, layoutMap, 'function:machineStatusView', "'share_unmounted', ", '');
  ensureEdit(layout, layoutMap, 'function:agiwPeersRows', "host !== 'windows' && ", '');
  ensureEdit(layout, layoutMap, 'function:agiwPeersRows', "${host === 'windows' && !current ? ' at last report' : ''}", '');
  if (!(app.append || []).some(line => String(line).includes('function checkStreamHealth()'))) {
    app.append = [...(app.append || []), TRANSPORT];
  }
  if (!(app.append || []).some(line => String(line).includes('function streamFailed()'))) {
    app.append = [...(app.append || []), TRANSPORT_HELPERS];
  }
  if (!(app.append || []).some(line => String(line).trim() === 'openStream();')) {
    app.append = [...(app.append || []), 'openStream();'];
  }
  if (!(layout.append || []).some(line => String(line).includes('export function factoryLayout'))) {
    layout.append = [...(layout.append || []), FACTORY];
  }
  const html = rules.html['index.html'];
  const index = upstream.get('index.html') || '';
  html.removeIds = html.removeIds.filter(id => occurrences(index, `id="${id}"`) === 1);
  for (const id of ['jaryoDemo', 'monitorTabHint', 'monitorTabs', 'monitorBoard',
    'recordedChecks', 'machineLanes', 'needsAttention']) {
    if (occurrences(index, `id="${id}"`) === 1 && !html.removeIds.includes(id)) html.removeIds.push(id);
  }
  html.removeElements = (html.removeElements || []).filter(start => occurrences(index, start) === 1);
  // The Mac origin serves only "/" as a document. Map, Components, and Identity are views in this
  // page, not links to files the engine would refuse and WebPath would 404.
  for (const start of ['<div class="j-chrome"']) {
    if (occurrences(index, start) === 1 && !html.removeElements.includes(start)) html.removeElements.push(start);
  }
  html.edit = html.edit.filter(edit => occurrences(index, edit[0]) === (edit[2] ?? 1));
  for (const edit of html.edit) {
    if (edit[1].includes('id="openRuntimeApp"') && !edit[1].includes('id="advancedSwitch"')) {
      edit[1] = edit[1].replace('<span id="connection"', '<button id="advancedSwitch" type="button">Simple</button><span id="connection"');
    }
  }
  const additions = [
    ['aria-label="Fleet ledger"', 'aria-label="Local runtime"'],
    ['Endpoint coverage unknown', 'Local runtime unknown'],
    ['Waiting for lane evidence.', 'Waiting for local model observations.'],
    ['aria-label="Lane counts"', 'role="group" aria-label="Local model counts"'],
    ['<span>lanes answering</span>', '<span>busy models</span>'],
    ['<span>configured lanes</span>', '<span>loaded models</span>'],
    ['<span>unknown / stale lanes</span>', '<span>queued requests</span>'],
    ['<link rel="icon" href="/jaryo/marks/favicon.svg" type="image/svg+xml">\n', ''],
    ['<link rel="stylesheet" href="/jaryo.css">\n', ''],
    ['<script src="/jaryo.mjs" type="module"></script>\n', ''],
    ['<a href="/eci-tuning">Model evaluation</a>\n', ''],
    ['<details id="fleetMap"><summary>Show map</summary>\n', ''],
    ['<div id="fleetMapList" role="region" aria-label="Machine and lane map" tabindex="0"></div>\n', ''],
    ['</section>\n</details>\n', '</section>\n'],
    ['Lane evidence above · Show map for machine and lane details', 'This Mac · local runtime'],
  ];
  for (const edit of additions) {
    if (occurrences(index, edit[0]) === 1 && !html.edit.some(item => item[0] === edit[0])) html.edit.push(edit);
  }
  const screenEdits = [
    ['<html lang="en">', '<html lang="en" data-screen="overview">'],
    ['<a href="/" aria-current="page">Overview</a>\n', '<button type="button" data-screen="overview" aria-current="page">Overview</button>\n'],
    ['<a href="/monitor">Map</a>\n', '<button type="button" data-screen="map">Map</button>\n'],
    ['<a href="/components">Components</a>\n', '<button type="button" data-screen="components">Components</button>\n'],
    ['<a href="/identity">Identity</a>\n', '<button type="button" data-screen="identity">Identity</button>\n'],
    ['</main>', `${SCREENS}</main>`],
  ];
  for (const edit of screenEdits) {
    if (occurrences(index, edit[0]) === 1 && !html.edit.some(item => item[0] === edit[0])) html.edit.push(edit);
  }
  if (!(app.append || []).some(line => String(line).includes('function mountEditionTextSize'))) {
    app.append = [...(app.append || []), PREFERENCE_RUNTIME];
  }
  if (!(app.append || []).some(line => String(line).includes('function showEditionScreen'))) {
    app.append = [...(app.append || []), SCREEN_RUNTIME];
  }
  const style = rules.css?.['style.css'];
  if (style && !String(style.append || '').includes('html[data-text-size="200"] body{zoom:2}')) {
    style.append = [style.append, '/* Text size (edition preference runtime in app.js) */', TEXT_ZOOM].filter(Boolean).join('\n');
  }
  const about = html.replaceContent?.aboutPanel;
  if (about?.includes('Jeview')) {
    html.replaceContent.aboutPanel = about.replace('<p>Visual direction inspired by Jeview, an independent MIT-licensed visualizer.</p>', '');
  }
}
