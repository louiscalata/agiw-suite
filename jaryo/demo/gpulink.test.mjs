import assert from 'node:assert/strict';
import test from 'node:test';
import { createGpuLinkState, GPU_LINK_FIXTURE, GPU_LINK_STATES, reduceGpuLinkState } from './gpulink.mjs';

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
  assert.deepEqual(GPU_LINK_FIXTURE.previews[0], { id: 'cover', label: 'Flip6 cover', width: 720, height: 748 });
});
