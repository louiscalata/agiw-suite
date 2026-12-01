/** Update a mounted state frame; its content and accessible state text belong to the caller. */
const frameMarks = Object.freeze({ queued: '', answering: '', done: '✓', error: '✕', paused: '‖' });

export function setStateFrame(frame, state) {
  if (!Object.hasOwn(frameMarks, state)) throw new RangeError(`Unknown frame state: ${state}`);
  if (frame.dataset.state === state) return;
  if (state === 'paused' && frame.dataset.state !== 'answering') {
    frame.setAttribute('data-jk-static-pause', '');
  } else {
    frame.removeAttribute('data-jk-static-pause');
  }
  frame.dataset.state = state;
  frame.querySelector('.jk-state-frame-mark').textContent = frameMarks[state];
}

/** Create a semantic definition-list row from plain text. */
export function createLedgerRow(document, { label, value }) {
  const row = document.createElement('div');
  row.className = 'jk-ledger-row';
  const term = document.createElement('dt');
  term.textContent = label;
  const definition = document.createElement('dd');
  definition.textContent = value;
  row.append(term, definition);
  return row;
}

/** Update the connection state independently of any frame state. */
export function setDeviceBand(band, { status, paused = false }) {
  band.dataset.transport = paused ? 'paused' : 'active';
  band.querySelector('[data-jk-band-status]').textContent = status;
}

/** Set the current item among the bar's native links or buttons. */
export function setThumbBarCurrent(bar, current) {
  for (const item of bar.querySelectorAll('a[href], button')) {
    if (item === current) item.setAttribute('aria-current', 'page');
    else item.removeAttribute('aria-current');
  }
}
