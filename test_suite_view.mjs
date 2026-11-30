import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {renderModel, formatRetry} from './web/suite.mjs';

const fixture = JSON.parse(readFileSync(new URL('./test_support/suite-fixture.json', import.meta.url), 'utf8'));
const now = Date.parse('2026-11-30T20:00:05Z');

test('missing values render unknown and preserves observed zero', () => {
  const view = renderModel(fixture, now);
  const lane = view.lanes.find(item => item.id === 'agiw-suite');
  assert.equal(lane.model, 'suite'); assert.equal(lane.queue, '0'); assert.equal(lane.p95, '0.1');
  const absent = view.lanes.find(item => item.id === 'nisi');
  assert.equal(absent.model, 'unknown'); assert.equal(absent.tok, 'unknown');
});

test('retry countdown uses observed_at and clamps at zero', () => {
  assert.equal(formatRetry({limited:true, retry_after_s:60, observed_at:'2026-11-30T20:00:00Z'}, now), 'limited; retry in 55s');
  assert.equal(formatRetry({limited:true, retry_after_s:2, observed_at:'2026-11-30T20:00:00Z'}, now), 'limited; retry in 0s');
});

test('tiers follow pipeline order and missing or stale readings are unknown', () => {
  const view = renderModel(fixture, now);
  assert.deepEqual(view.tiers.map(tier => tier.tier), [0,1,2,3]);
  assert.equal(view.tiers[0].lanes[0].id, 'agiw-suite');
  assert.equal(view.tiers[3].onlyIfNeeded, true);
  assert.equal(view.lanes.find(item => item.id === 'mbp-muse').state, 'unknown');
  assert.equal(renderModel(fixture, now + 20_000).lanes.find(item => item.id === 'agiw-suite').state, 'unknown');
});

test('routes cap at twenty and strings remain data for textContent rendering', () => {
  const malicious = {...fixture, pipeline:{...fixture.pipeline, routes:Array.from({length:24}, (_, i) => ({at:`<img ${i}>`,task:'<script>x</script>',lane:'<b>',tier:1,outcome:'ok'}))}};
  const view = renderModel(malicious, now);
  assert.equal(view.routes.length, 20);
  assert.equal(view.routes[0][0], '<img 23>');
  const source = readFileSync(new URL('./web/suite.mjs', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /innerHTML/);
  assert.match(source, /textContent\s*=/);
});
