import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { transformJs } from './engine.mjs';
import * as rules from './appstore-rules.mjs';
import { adaptEdition } from './jaryo-adapt.mjs';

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
  assert.match(text, /Math\.max\(74,heading\.bottom-box\.top\+16,tableBottom\)/);
  assert.doesNotMatch(text, /bannerBottom/);
  assert.match(text, /setInterval\(updateFreshness,1000\);openStream\(\)/);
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

test('override hashes for pinned keys are not described as the sync stop', () => {
  const header = readFileSync(new URL('./appstore-overrides.mjs', import.meta.url), 'utf8').split('export const overrides')[0];
  assert.match(header, /jaryo-adapt\.mjs PINS/);
  assert.match(header, /replaces the sha256 below before the sync check/);
});
