import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { createGpuLinkState, deriveGpuLinkView, GPU_LINK_FIXTURE, GPU_LINK_STATES, reduceGpuLinkState } from './gpulink.mjs';
import { readFile } from 'node:fs/promises';
import { mountGpuLink } from './gpulink.mjs';

class Element {
  constructor(dataset = {}, text = '') { this.dataset = dataset; this.textContent = text; this.attrs = {}; this.listeners = {}; this.children = []; this.disabled = false; this.hidden = false; this.open = false; this.isConnected = true; this.parentElement = null; }
  setAttribute(k, v) { this.attrs[k] = v; }
  getAttribute(k) { return this.attrs[k] ?? null; }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(k, fn) { this.listeners[k] = fn; }
  contains(x) { return x === this || this.all().includes(x); }
  all() { return this.children.flatMap((c) => [c, ...c.all()]); }
  querySelectorAll(sel) { const all = this.all(); if (sel === '[data-gl-state]') return all.filter((x) => x.dataset.glState); if (sel === '[data-gl-viewport]') return all.filter((x) => x.dataset.glViewport); if (sel === '[data-gl-layout]') return all.filter((x) => x.dataset.glLayout); if (sel === '[data-gl-destination]') return all.filter((x) => x.dataset.glDestination); if (sel === '[data-gl-label]') return all.filter((x) => x.dataset.glLabel !== undefined); if (sel === '[data-gl-frame]') return all.filter((x) => x.dataset.glFrame !== undefined); if (sel === '[data-gl-sheet]') return all.filter((x) => x.dataset.glSheet); if (sel === '[data-gl-ledger]') return all.filter((x) => x.dataset.glLedger); if (sel === 'dialog') return all.filter((x) => x.isDialog); return []; }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
  closest(sel) { if (sel === '[data-gl-layout]' && this.dataset.glLayout) return this; if (sel === '[data-gl-state]' && this.dataset.glState) return this; if (sel === '[data-gl-destination]' && this.dataset.glDestination) return this; if (sel === '[data-gl-replace]' && this.dataset.glReplace !== undefined) return this; if (sel === '[data-gl-undo-rewrite]' && this.dataset.glUndoRewrite !== undefined) return this; if (sel === 'dialog[open]' && this.isDialog && this.open) return this; return null; }
  focus() { globalThis.document.activeElement = this; this.focused = true; }
  showModal() { this.open = true; }
  close() { this.open = false; }
  replaceChildren(...xs) { this.children = xs; }
  append(...xs) { this.children.push(...xs); }
  click() { this.listeners.click?.({ target: this, preventDefault() {} }); }
}

function fakeDom() {
  const root = new Element();
  const ask = new Element({ glAsk: '' }); ask.closest = (s) => s === '[data-gl-ask]' ? ask : null;
  const stop = new Element({ glStop: '' }); stop.closest = (s) => s === '[data-gl-stop]' ? stop : null;
  const replace = new Element({ glReplace: '' }); replace.closest = (s) => s === '[data-gl-replace]' ? replace : null;
  const undoRewrite = new Element({ glUndoRewrite: '' }); undoRewrite.closest = (s) => s === '[data-gl-undo-rewrite]' ? undoRewrite : null;
  const answer = new Element({ glAnswer: '' }, 'A compact answer appears here.');
  const proposed = new Element({ glProposed: '' }, 'A concise sample answer, ready to keep.');
  const label = new Element({ glLabel: '' }, 'Idle');
  const stateButton = new Element({ glState: 'idle' });
  const frame = new Element();
  frame.style = {};
  const mark = new Element();
  frame.querySelector = () => mark;
  const size = new Element();
  const view = new Element({ glViewport: 'cover' });
  view.querySelector = (s) => ({ '[data-gl-frame]': frame, '.gl-model-size': size, '[data-gl-label]': label })[s];
  const rewrite = new Element({ glSheet: 'rewrite' }); rewrite.isDialog = true; rewrite.querySelector = () => new Element();
  const undo = new Element({ glRewriteUndo: '' }); undo.hidden = true;
  const status = new Element({ glStatus: '' });
  const ledger = new Element({ glLedger: 'main' });
  root.children = [ask, stop, replace, undoRewrite, answer, proposed, label, stateButton, view, rewrite, undo, status, ledger];
  root.querySelector = (s) => ({ '[data-gl-ask]': ask, '[data-gl-stop]': stop, '[data-gl-answer]': answer, '[data-gl-proposed]': proposed, '[data-gl-rewrite-undo]': undo, '[data-gl-status]': status, '[data-gl-sheet="rewrite"]': rewrite }[s] || null);
  globalThis.document = { querySelector: () => root, activeElement: ask, createElement: () => new Element() };
  ledger.ownerDocument = globalThis.document;
  return { root, ask, stop, frame, mark, label, replace, undoRewrite, answer, proposed, rewrite, undo, status, ledger };
}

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
  assert.deepEqual(GPU_LINK_FIXTURE.previews[0], { id: 'cover', label: 'Front Page', width: 720, height: 748, unit: 'px' });
  assert.deepEqual(GPU_LINK_FIXTURE.previews[1], { id: 'candybar', label: 'Fold 8 outer', width: 555, height: 876, unit: 'dp' });
  assert.deepEqual(GPU_LINK_FIXTURE.previews[2], { id: 'fold', label: 'Fold 8 inner', width: 1088, height: 821, unit: 'dp' });
});

test('ledger, model frame, and paused USB-C segment derive from shared state', () => {
  const idle = deriveGpuLinkView(createGpuLinkState('idle'));
  assert.equal(idle.frameState, 'queued');
  assert.equal(idle.transport, 'connected');
  assert.equal(idle.ledger.length, 6);
  assert.deepEqual(idle.coverLedger.map(({ label }) => label), ['Model', 'Answer', 'Time', 'Rate']);
  const paused = deriveGpuLinkView(createGpuLinkState('paused'));
  assert.equal(paused.frameState, 'paused');
  assert.equal(paused.bandLabel, 'Paused');
  for (const status of ['answering', 'done', 'error']) assert.equal(deriveGpuLinkView(createGpuLinkState(status)).frameState, status);
});

test('DOM composition keeps semantic ledger rows and state-specific visuals', async () => {
  const html = await readFile(new URL('./index.html', import.meta.url), 'utf8');
  const css = await readFile(new URL('./gpulink.css', import.meta.url), 'utf8');
  assert.match(html, /data-gl-layout="front-page"[\s\S]*data-gl-layout="bus"[\s\S]*data-gl-layout="mixed"/);
  assert.match(html, /data-gl-ledger="cover"/);
  assert.match(html, /data-gl-band-status/);
  assert.match(html, /data-gl-bus/);
  assert.equal((html.match(/class="jk-state-frame gl-model"/g) || []).length, 3);
  assert.match(html, /class="jk-device-band"/);
  assert.match(html, /class="jk-thumb-bar"/);
  assert.match(css, /data-transport="paused"/);
  assert.match(css, /var\(--j-muted\)/);
  assert.match(css, /var\(--jaryo-surface-2\)/);
  assert.doesNotMatch(css, /--j-text-muted|--j-surface-2/);
  assert.match(html, />Answer replaced</);
  assert.doesNotMatch(html, /Original answer restored/);
});

test('Ask and Stop mock actions move between answering and paused states', () => {
  const d = fakeDom();
  const app = mountGpuLink(d.root);
  const click = (target) => d.root.listeners.click({ target, preventDefault() {} });
  click(d.ask);
  assert.equal(app.getState().status, 'answering');
  assert.equal(d.stop.disabled, false);
  assert.equal(d.frame.dataset.state, 'answering');
  assert.equal(d.label.textContent, 'A · breathing');
  assert.equal(d.mark.textContent, '');
  assert.equal(d.status.textContent, 'Current state: A · breathing');
  click(d.stop);
  assert.equal(app.getState().status, 'paused');
  assert.equal(d.ask.disabled, false);
  assert.equal(d.frame.dataset.state, 'paused');
  assert.equal(d.label.textContent, 'Paused');
  assert.equal(d.mark.textContent, '‖');
});

function ledgerAnswer(ledger) {
  const row = ledger.children.find((item) => item.children.some((child) => child.textContent === 'Answer'));
  return row.children.find((child) => child.textContent !== 'Answer').textContent;
}

test('Replace keeps the new answer through the next render and Undo restores it', () => {
  const d = fakeDom();
  const app = mountGpuLink(d.root);
  const click = (target) => d.root.listeners.click({ target, preventDefault() {} });
  click(d.replace);
  const proposed = d.proposed.textContent;
  assert.equal(d.answer.textContent, proposed);
  assert.equal(ledgerAnswer(d.ledger), proposed);
  assert.equal(d.label.textContent, 'Idle · Rewritten sample');
  assert.equal(d.undo.hidden, false);
  click(d.root.children.find((item) => item.dataset.glState === 'idle'));
  assert.equal(app.getState().answer, proposed);
  assert.equal(d.answer.textContent, proposed);
  assert.equal(ledgerAnswer(d.ledger), proposed);
  assert.equal(d.label.textContent, 'Idle · Rewritten sample');
  click(d.undoRewrite);
  assert.equal(app.getState().answer, null);
  assert.equal(d.answer.textContent, 'A compact answer appears here.');
  assert.equal(ledgerAnswer(d.ledger), 'A compact answer appears here.');
  assert.equal(d.label.textContent, 'Idle');
  assert.equal(d.undo.hidden, true);
});

function cssRules(css) {
  const rules = [];
  let i = 0;
  while (i < css.length) {
    const open = css.indexOf('{', i);
    if (open < 0) break;
    const selector = css.slice(i, open).trim();
    let depth = 1;
    let j = open + 1;
    while (j < css.length && depth) {
      if (css[j] === '{') depth += 1;
      else if (css[j] === '}') depth -= 1;
      j += 1;
    }
    const body = css.slice(open + 1, j - 1);
    if (selector.startsWith('@media')) rules.push(...cssRules(body));
    else if (selector && !selector.startsWith('@')) rules.push({ selector, body });
    i = j;
  }
  return rules;
}

// Author display beats the user-agent [hidden] { display: none } rule. A hidden
// banner stays undisplayed only when no matching author rule sets display.
function bannerDisplay(css, hidden) {
  let best = null;
  let order = 0;
  for (const rule of cssRules(css)) {
    for (const part of rule.selector.split(',')) {
      const sel = part.trim();
      const kind = sel === '.gl-undo' ? 'class' : sel === '.gl-undo:not([hidden])' ? 'open' : sel === '.gl-undo[hidden]' ? 'hidden' : null;
      if (!kind || (kind === 'open' && hidden) || (kind === 'hidden' && !hidden)) continue;
      const found = /(?:^|;)\s*display\s*:\s*([^;]+)/.exec(rule.body);
      if (!found) continue;
      const important = found[1].includes('!important');
      const rank = (important ? 100 : 0) + (kind === 'class' ? 1 : 2);
      order += 1;
      if (!best || rank > best.rank || (rank === best.rank && order > best.order)) best = { display: found[1].replace(/!important/g, '').trim(), rank, order };
    }
  }
  if (best) return best.display;
  return hidden ? 'none' : 'block';
}

test('a hidden rewrite banner is not displayed before Replace or after Undo', () => {
  const css = readFileSync(new URL('./gpulink.css', import.meta.url), 'utf8');
  assert.equal(bannerDisplay(css, true), 'none');
  assert.equal(bannerDisplay(css, false), 'flex');
  const overridden = css.replace('.gl-undo:not([hidden]) { display: flex; }', '.gl-undo { display: flex; }');
  assert.notEqual(overridden, css);
  assert.equal(bannerDisplay(overridden, true), 'flex');
});

test('a pulled cable reconnects without forcing the model status back to paused', () => {
  const d = fakeDom();
  const app = mountGpuLink(d.root);
  const click = (target) => d.root.listeners.click({ target, preventDefault() {} });
  const cable = new Element();
  cable.closest = (sel) => (sel === '[data-gl-cable-pull]' ? cable : null);
  click(cable);
  assert.equal(app.getState().transport, 'paused');
  assert.equal(app.getState().status, 'paused');
  const done = new Element({ glState: 'done' });
  d.root.children.push(done);
  click(done);
  assert.equal(app.getState().status, 'done');
  assert.equal(app.getState().transport, 'paused');
  assert.equal(deriveGpuLinkView(app.getState()).bandLabel, 'Paused');
  click(cable);
  assert.equal(app.getState().transport, 'connected');
  assert.equal(app.getState().status, 'done');
  assert.equal(deriveGpuLinkView(app.getState()).bandLabel, 'Connected');
});

test('a cancelled swipe does not delete a note on a later unrelated tap', () => {
  const d = fakeDom();
  const notes = new Element({ glNotes: '' });
  const note = new Element({ glNote: 'n1' });
  note.parentElement = notes;
  const del = new Element({ glDelete: '' });
  del.closest = (sel) => (sel === '[data-gl-delete]' ? del : sel === '[data-gl-note]' ? note : null);
  note.querySelector = (sel) => (sel === '[data-gl-delete]' ? del : null);
  note.closest = (sel) => (sel === '[data-gl-note]' ? note : null);
  notes.children = [note];
  const undo = new Element({ glNoteUndo: '' });
  undo.hidden = true;
  d.root.children.push(notes, note, del, undo);
  const previous = d.root.querySelector;
  d.root.querySelector = (sel) => ({ '[data-gl-note-undo]': undo, '[data-gl-notes]': notes }[sel] || previous(sel));
  del.click = () => { del.clicks = (del.clicks || 0) + 1; };
  mountGpuLink(d.root);
  d.root.listeners.pointerdown({ target: note, clientX: 120, clientY: 40, pointerId: 1 });
  d.root.listeners.pointercancel({ target: note, clientX: 120, clientY: 40, pointerId: 1 });
  d.root.listeners.pointerdown({ target: d.root, clientX: 40, clientY: 42, pointerId: 2 });
  d.root.listeners.pointerup({ target: d.root, clientX: 40, clientY: 42, pointerId: 2 });
  assert.equal(del.clicks || 0, 0);
  d.root.listeners.pointerdown({ target: note, clientX: 120, clientY: 40, pointerId: 3 });
  d.root.listeners.pointerup({ target: note, clientX: 60, clientY: 40, pointerId: 3 });
  assert.equal(del.clicks, 1);
});
