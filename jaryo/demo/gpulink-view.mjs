import { deriveGpuLinkView } from './gpulink.mjs';

/** Re-render all GPU Link display primitives from the shared reducer state. */
export function renderGpuLinkView(root, state) {
  if (!root || !state) return null;
  const view = deriveGpuLinkView(state);
  root.dataset.layout = state.layout;
  for (const frame of root.querySelectorAll('[data-gl-frame]')) frame.dataset.state = view.frameState;
  for (const band of root.querySelectorAll('[data-gl-band]')) {
    const cable = band.querySelector('[data-gl-cable]');
    const label = band.querySelector('[data-gl-band-status]');
    if (cable) cable.className = `gl-cable ${view.cableClass}`;
    if (label) label.textContent = view.bandLabel;
  }
  for (const ledger of root.querySelectorAll('[data-gl-ledger]')) {
    const rows = ledger.dataset.glLedger === 'cover' ? view.coverLedger : view.ledger;
    ledger.replaceChildren(...rows.map(({ label, value }) => {
      const row = document.createElement('div');
      row.className = 'gl-ledger-row';
      const key = document.createElement('dt');
      key.textContent = label;
      const data = document.createElement('dd');
      data.textContent = value;
      row.append(key, data);
      return row;
    }));
  }
  for (const bus of root.querySelectorAll('[data-gl-bus]')) bus.dataset.transport = view.transport;
  for (const button of root.querySelectorAll('[data-gl-layout]')) button.setAttribute('aria-pressed', String(button.dataset.glLayout === state.layout));
  return view;
}
