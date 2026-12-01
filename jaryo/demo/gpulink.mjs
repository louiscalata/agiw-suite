export const GPU_LINK_STATES = Object.freeze(['idle', 'answering', 'done', 'paused', 'error']);

export const GPU_LINK_FIXTURE = Object.freeze({
  model: 'Local model',
  previews: Object.freeze([
    Object.freeze({ id: 'cover', label: 'Flip6 cover', width: 720, height: 748 }),
    Object.freeze({ id: 'candybar', label: 'Candybar', width: 412, height: 892 }),
    Object.freeze({ id: 'fold', label: 'Fold 8 unfolded', width: 1812, height: 1272 }),
  ]),
});

export function reduceGpuLinkState(state, action) {
  if (!GPU_LINK_STATES.includes(action?.type)) return state;
  return Object.freeze({ ...state, status: action.type });
}

export function createGpuLinkState(status = 'idle') {
  const initial = Object.freeze({ status: 'idle', fixture: GPU_LINK_FIXTURE });
  return reduceGpuLinkState(initial, { type: status });
}

export function mountGpuLink(root = document.querySelector('[data-gpulink]')) {
  if (!root) return null;
  let state = createGpuLinkState();
  const buttons = [...root.querySelectorAll('[data-gl-state]')];
  const viewports = [...root.querySelectorAll('[data-gl-viewport]')];
  const status = root.querySelector('[data-gl-status]');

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
    if (status) status.textContent = `Current state: ${state.status[0].toUpperCase()}${state.status.slice(1)}`;
    root.dataset.state = state.status;
  }

  root.addEventListener('click', (event) => {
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
