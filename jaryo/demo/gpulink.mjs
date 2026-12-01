import { renderGpuLinkView } from './gpulink-view.mjs';


export const GPU_LINK_STATES = Object.freeze(['idle', 'answering', 'done', 'paused', 'error']);

export const GPU_LINK_FIXTURE = Object.freeze({
  model: 'Local model',
  deviceBand: Object.freeze({ phone: 'Phone', transport: 'USB-C', computer: 'MacBook' }),
  ledger: Object.freeze([
    Object.freeze({ label: 'Model', value: 'Local model' }),
    Object.freeze({ label: 'Prompt', value: 'Compare local inference' }),
    Object.freeze({ label: 'Answer', value: 'A compact answer appears here.' }),
    Object.freeze({ label: 'Time', value: '1.42 s' }),
    Object.freeze({ label: 'Rate', value: '38 tok/s' }),
    Object.freeze({ label: 'Tokens', value: '54 in · 92 out' }),
  ]),
  previews: Object.freeze([
    Object.freeze({ id: 'cover', label: 'Front Page', width: 555, height: 876 }),
    Object.freeze({ id: 'candybar', label: 'Fold 8 outer', width: 555, height: 876 }),
    Object.freeze({ id: 'fold', label: 'Fold 8 inner', width: 1088, height: 821 }),
  ]),
});

export function reduceGpuLinkState(state, action) {
  if (!GPU_LINK_STATES.includes(action?.type)) return state;
  return Object.freeze({ ...state, status: action.type });
}

export function createGpuLinkState(status = 'idle') {
  const initial = Object.freeze({ status: 'idle', transport: 'connected', layout: 'mixed', fixture: GPU_LINK_FIXTURE });
  return reduceGpuLinkState(initial, { type: status });
}

export function deriveGpuLinkView(state) {
  const paused = state.status === 'paused';
  return Object.freeze({
    status: state.status,
    frameState: state.status,
    transport: paused ? 'paused' : state.transport,
    bandLabel: paused ? 'Paused' : 'Connected',
    cableClass: paused ? 'is-paused' : 'is-connected',
    ledger: state.fixture.ledger,
    coverLedger: Object.freeze(state.fixture.ledger.filter(({ label }) => ['Model', 'Answer', 'Time', 'Rate'].includes(label))),
  });
}

export function mountGpuLink(root = document.querySelector('[data-gpulink]')) {
  if (!root) return null;
  let state = createGpuLinkState();
  const buttons = [...root.querySelectorAll('[data-gl-state]')];
  const viewports = [...root.querySelectorAll('[data-gl-viewport]')];
  const status = root.querySelector('[data-gl-status]');
  const layoutButtons = [...root.querySelectorAll('[data-gl-layout]')];
  const transportButton = root.querySelector('[data-gl-cable-pull]');

  function render() {
    for (const button of buttons) {
      button.setAttribute('aria-pressed', String(button.dataset.glState === state.status));
    }
    for (const viewport of viewports) {
      const frame = viewport.querySelector('[data-gl-frame]');
      const label = viewport.querySelector('[data-gl-label]');
      if (!frame || !label) continue;
      frame.dataset.state = state.status;
      frame.setAttribute('aria-label', `${viewport.getAttribute('aria-labelledby') ? root.querySelector(`#${viewport.getAttribute('aria-labelledby')}`)?.textContent : 'Preview'} model frame, ${state.status}`);
      label.textContent = state.status[0].toUpperCase() + state.status.slice(1);
    }
    renderGpuLinkView(root, state);
    if (status) status.textContent = `Current state: ${state.status[0].toUpperCase()}${state.status.slice(1)}`;
    root.dataset.state = state.status;
  }

  root.addEventListener('click', (event) => {
    const layout = event.target.closest('[data-gl-layout]');
    if (layout && root.contains(layout)) {
      if (['front-page', 'bus', 'mixed'].includes(layout.dataset.glLayout)) state = Object.freeze({ ...state, layout: layout.dataset.glLayout });
      render();
      return;
    }
    if (event.target.closest('[data-gl-cable-pull]')) {
      state = Object.freeze({ ...state, status: state.status === 'paused' ? 'idle' : 'paused', transport: state.status === 'paused' ? 'connected' : 'paused' });
      render();
      return;
    }
    const button = event.target.closest('[data-gl-state]');
    if (!button || !root.contains(button)) return;
    state = reduceGpuLinkState(state, { type: button.dataset.glState });
    render();
  });
  root.addEventListener('keydown', (event) => {
    const current = event.target.closest('[data-gl-state]');
    if (!current || !['ArrowRight', 'ArrowLeft', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const index = buttons.indexOf(current);
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1
      : (index + (event.key === 'ArrowRight' ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
    buttons[next]?.click();
  });
  render();
  return { getState: () => state, dispatch: (action) => { state = reduceGpuLinkState(state, action); render(); return state; } };
}

if (typeof document !== 'undefined') mountGpuLink();
