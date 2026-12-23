import { createLedgerRow, setDeviceBand, setStateFrame } from '../status-components.mjs';
import { deriveGpuLinkView } from './gpulink.mjs';

/** Re-render the lab composition from the shared reducer state. */
export function renderGpuLinkView(root, state) {
  if (!root || !state) return null;
  const view = deriveGpuLinkView(state);
  root.dataset.layout = state.layout;
  for (const pane of root.querySelectorAll('[data-gl-viewport]')) {
    const preset = state.fixture.previews.find(({ id }) => id === pane.dataset.glViewport);
    const frame = pane.querySelector('[data-gl-frame]');
    frame.style.aspectRatio = `${preset.width} / ${preset.height}`;
    pane.querySelector('.gl-model-size').textContent = `${preset.width} × ${preset.height} ${preset.unit}`;
    pane.querySelector('[data-gl-label]').textContent = view.markLabel;
    setStateFrame(frame, view.frameState);
  }
  for (const band of root.querySelectorAll('[data-gl-band]')) {
    const { phone, transport, computer } = state.fixture.deviceBand;
    band.querySelector('[data-gl-phone]').textContent = phone;
    band.querySelector('[data-gl-cable]').textContent = transport;
    band.querySelector('[data-gl-computer]').textContent = computer;
    setDeviceBand(band, { status: view.bandLabel, paused: view.transport === 'paused' });
  }
  for (const ledger of root.querySelectorAll('[data-gl-ledger]')) {
    const rows = ledger.dataset.glLedger === 'cover' ? view.coverLedger : view.ledger;
    ledger.replaceChildren(...rows.map((row) => createLedgerRow(ledger.ownerDocument, row)));
  }
  const answerNode = root.querySelector('[data-gl-answer]');
  if (answerNode) answerNode.textContent = view.answer;
  const rewriteUndo = root.querySelector('[data-gl-rewrite-undo]');
  if (rewriteUndo) rewriteUndo.hidden = !view.rewriteUndo;
  for (const bus of root.querySelectorAll('[data-gl-bus]')) bus.dataset.transport = view.transport;
  for (const button of root.querySelectorAll('[data-gl-layout]')) button.setAttribute('aria-pressed', String(button.dataset.glLayout === state.layout));
  return view;
}
