import assert from 'node:assert/strict';
import test from 'node:test';
import { createGpuLinkState, deriveGpuLinkView, GPU_LINK_FIXTURE, GPU_LINK_STATES, reduceGpuLinkState } from './gpulink.mjs';
import { readFile } from 'node:fs/promises';

test('one reducer accepts the five named GPU Link states', () => {
  let state = createGpuLinkState();
  assert.equal(state.status, 'idle');
  for (const next of GPU_LINK_STATES) {
    const previous = state;
    state = reduceGpuLinkState(state, { type: next });
    assert.equal(state.status, next);
    assert.notEqual(state, previous);
    assert.equal(state.fixture, GPU_LINK_FIXTURE);
  }
});

test('unknown actions preserve state and fixture dimensions cover three views', () => {
  const state = createGpuLinkState('answering');
  assert.equal(reduceGpuLinkState(state, { type: 'unknown' }), state);
  assert.deepEqual(GPU_LINK_FIXTURE.previews.map(({ id }) => id), ['cover', 'candybar', 'fold']);
  assert.deepEqual(GPU_LINK_FIXTURE.previews[0], { id: 'cover', label: 'Front Page', width: 555, height: 876 });
  assert.deepEqual(GPU_LINK_FIXTURE.previews[2], { id: 'fold', label: 'Fold 8 inner', width: 1088, height: 821 });
});

test('ledger, model frame, and paused USB-C segment derive from shared state', () => {
  const idle = deriveGpuLinkView(createGpuLinkState('idle'));
  assert.equal(idle.frameState, 'idle');
  assert.equal(idle.transport, 'connected');
  assert.equal(idle.ledger.length, 6);
  assert.deepEqual(idle.coverLedger.map(({ label }) => label), ['Model', 'Answer', 'Time', 'Rate']);
  const paused = deriveGpuLinkView(createGpuLinkState('paused'));
  assert.equal(paused.frameState, 'paused');
  assert.equal(paused.bandLabel, 'Paused');
  assert.equal(paused.cableClass, 'is-paused');
  for (const status of ['answering', 'done', 'error']) assert.equal(deriveGpuLinkView(createGpuLinkState(status)).frameState, status);
});

test('DOM composition keeps semantic ledger rows and state-specific visuals', async () => {
  const html = await readFile(new URL('./index.html', import.meta.url), 'utf8');
  const css = await readFile(new URL('./gpulink.css', import.meta.url), 'utf8');
  assert.match(html, /data-gl-layout="front-page"[\s\S]*data-gl-layout="bus"[\s\S]*data-gl-layout="mixed"/);
  assert.match(html, /data-gl-ledger="cover"/);
  assert.match(html, /data-gl-band-status/);
  assert.match(html, /data-gl-bus/);
  assert.match(css, /data-state="answering"/);
  assert.match(css, /data-state="done"/);
  assert.match(css, /data-state="paused"/);
  assert.match(css, /data-state="error"/);
  assert.match(css, /prefers-reduced-motion/);
  assert.match(css, /data-transport="paused"/);
});
