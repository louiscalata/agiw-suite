import { setThumbBarCurrent } from '../status-components.mjs';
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
    Object.freeze({ id: 'cover', label: 'Front Page', width: 720, height: 748, unit: 'px' }),
    Object.freeze({ id: 'candybar', label: 'Fold 8 outer', width: 555, height: 876, unit: 'dp' }),
    Object.freeze({ id: 'fold', label: 'Fold 8 inner', width: 1088, height: 821, unit: 'dp' }),
  ]),
});

export function reduceGpuLinkState(state, action) {
  if (!GPU_LINK_STATES.includes(action?.type)) return state;
  return Object.freeze({ ...state, status: action.type });
}

export function createGpuLinkState(status = 'idle') {
  const initial = Object.freeze({ status: 'idle', transport: 'connected', layout: 'mixed', fixture: GPU_LINK_FIXTURE, answer: null });
  return reduceGpuLinkState(initial, { type: status });
}

export function deriveGpuLinkView(state) {
  const transport = state.status === 'paused' ? 'paused' : state.transport;
  const frameLabel = state.status === 'answering' ? 'A · breathing' : state.status[0].toUpperCase() + state.status.slice(1);
  const fixtureAnswer = state.fixture.ledger.find(({ label }) => label === 'Answer')?.value ?? '';
  const replaced = typeof state.answer === 'string';
  const answer = replaced ? state.answer : fixtureAnswer;
  const ledger = replaced
    ? Object.freeze(state.fixture.ledger.map((row) => (row.label === 'Answer' ? Object.freeze({ ...row, value: answer }) : row)))
    : state.fixture.ledger;
  return Object.freeze({
    status: state.status,
    frameLabel,
    markLabel: replaced ? `${frameLabel} · Rewritten sample` : frameLabel,
    frameState: state.status === 'idle' ? 'queued' : state.status,
    transport,
    bandLabel: transport === 'paused' ? 'Paused' : 'Connected',
    answer,
    rewriteUndo: replaced,
    ledger,
    coverLedger: Object.freeze(ledger.filter(({ label }) => ['Model', 'Answer', 'Time', 'Rate'].includes(label))),
  });
}

export function mountGpuLink(root = document.querySelector('[data-gpulink]')) {
  if (!root) return null;
  let state = createGpuLinkState();
  const buttons = [...root.querySelectorAll('[data-gl-state]')];
  const status = root.querySelector('[data-gl-status]');
  const askButton = root.querySelector('[data-gl-ask]');
  const stopButton = root.querySelector('[data-gl-stop]');
  let pendingNote = null;
  let noteTimer = null;
  let returnFocus = null;

  function openSheet(name, opener) {
    const dialog = root.querySelector(`[data-gl-sheet="${name}"]`);
    if (!dialog) return;
    returnFocus = opener || document.activeElement;
    if (!dialog.open) dialog.showModal();
    dialog.querySelector('button, [href], input, select, textarea')?.focus();
  }
  function closeSheet(dialog) {
    if (dialog?.open) dialog.close();
    if (returnFocus?.isConnected) returnFocus.focus();
  }

  function render() {
    for (const button of buttons) {
      button.setAttribute('aria-pressed', String(button.dataset.glState === state.status));
    }
    const view = renderGpuLinkView(root, state);
    if (status) status.textContent = `Current state: ${view.frameLabel}`;
    if (askButton) askButton.disabled = state.status === 'answering';
    if (stopButton) stopButton.disabled = state.status !== 'answering';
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
      // The cable follows transport. A later model state stays put when the cable is plugged back in.
      const pulled = state.transport === 'paused';
      state = Object.freeze({
        ...state,
        transport: pulled ? 'connected' : 'paused',
        status: pulled ? (state.status === 'paused' ? 'idle' : state.status) : 'paused',
      });
      render();
      return;
    }
    if (event.target.closest('[data-gl-ask]')) {
      state = reduceGpuLinkState(state, { type: 'answering' });
      render();
      return;
    }
    if (event.target.closest('[data-gl-stop]')) {
      state = reduceGpuLinkState(state, { type: 'paused' });
      render();
      return;
    }
    const destination = event.target.closest('[data-gl-destination]');
    if (destination && root.contains(destination)) {
      setThumbBarCurrent(destination.closest('[data-gl-thumb-bar]'), destination);
      if (destination.dataset.glDestination === 'notes' || destination.dataset.glDestination === 'info') openSheet(destination.dataset.glDestination, destination);
      return;
    }
    const opener = event.target.closest('[data-gl-rewrite-open], [data-gl-pair-open]');
    if (opener && root.contains(opener)) { openSheet(opener.hasAttribute('data-gl-pair-open') ? 'pairing' : 'rewrite', opener); return; }
    const closer = event.target.closest('[data-gl-close], [data-gl-not-now], [data-gl-discard]');
    if (closer) { closeSheet(closer.closest('dialog')); return; }
    if (event.target.closest('[data-gl-allow]')) {
      root.querySelector('[data-gl-pair-status]').textContent = 'Pairing allowed for this fictional preview.';
      return;
    }
    const deleteButton = event.target.closest('[data-gl-delete]');
    if (deleteButton) {
      const item = deleteButton.closest('[data-gl-note]');
      pendingNote = { item, next: item.nextElementSibling, parent: item.parentElement };
      item.remove();
      const undo = root.querySelector('[data-gl-note-undo]'); undo.hidden = false;
      clearTimeout(noteTimer);
      noteTimer = setTimeout(() => {
        if (pendingNote) {
          const { item, next, parent } = pendingNote;
          item.remove();
          pendingNote = null;
        }
        undo.hidden = true;
      }, 5000);
      return;
    }
    if (event.target.closest('[data-gl-undo-note]') && pendingNote) {
      clearTimeout(noteTimer);
      const { item, next, parent } = pendingNote;
      parent.insertBefore(item, next?.parentElement === parent ? next : null);
      pendingNote = null;
      root.querySelector('[data-gl-note-undo]').hidden = true;
      root.querySelector('[data-gl-notes]')?.focus();
      return;
    }
    if (event.target.closest('[data-gl-replace]')) {
      const proposedText = root.querySelector('[data-gl-proposed]')?.textContent || 'A concise sample answer, ready to keep.';
      state = Object.freeze({ ...state, answer: proposedText });
      render();
      return;
    }
    if (event.target.closest('[data-gl-undo-rewrite]')) {
      state = Object.freeze({ ...state, answer: null });
      render();
      return;
    }
    const button = event.target.closest('[data-gl-state]');
    if (!button || !root.contains(button)) return;
    state = reduceGpuLinkState(state, { type: button.dataset.glState });
    render();
  });
  let swipeStart = null;
  root.addEventListener('pointerdown', (event) => {
    swipeStart = null;
    const item = event.target.closest('[data-gl-note]');
    if (item) swipeStart = { item, x: event.clientX, y: event.clientY, pointerId: event.pointerId };
  });
  root.addEventListener('pointerup', (event) => {
    if (!swipeStart || event.pointerId !== swipeStart.pointerId) return;
    const dx = event.clientX - swipeStart.x;
    const dy = Math.abs(event.clientY - swipeStart.y);
    if (dx < -48 && dy < 36) swipeStart.item.querySelector('[data-gl-delete]')?.click();
    swipeStart = null;
  });
  root.addEventListener('pointercancel', (event) => {
    if (!swipeStart || event.pointerId !== swipeStart.pointerId) return;
    swipeStart = null;
  });
  root.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      const dialog = event.target.closest('dialog[open]');
      if (dialog) { event.preventDefault(); closeSheet(dialog); }
      return;
    }
    if (event.key === 'Enter' && event.target.matches('[data-gl-note]')) {
      event.preventDefault();
      const deleteButton = event.target.querySelector('[data-gl-delete]');
      deleteButton?.click();
      return;
    }
    if (event.key === 'Enter' && event.target.closest('[data-gl-destination="ask"]')) {
      event.preventDefault();
      askButton?.click();
      return;
    }
    const current = event.target.closest('[data-gl-state]');
    if (!current || !['ArrowRight', 'ArrowLeft', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const index = buttons.indexOf(current);
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1
      : (index + (event.key === 'ArrowRight' ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
    buttons[next]?.click();
  });
  root.querySelectorAll('dialog').forEach((dialog) => dialog.addEventListener('close', () => {
    if (returnFocus?.isConnected) returnFocus.focus();
  }));
  render();
  return { getState: () => state, dispatch: (action) => { state = reduceGpuLinkState(state, action); render(); return state; } };
}

if (typeof document !== 'undefined') mountGpuLink();
