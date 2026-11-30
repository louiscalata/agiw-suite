export const UNKNOWN = 'unknown';
const finite = value => typeof value === 'number' && Number.isFinite(value) ? String(value) : UNKNOWN;
const dateAge = (stamp, now) => {
  const time = typeof stamp === 'number' ? stamp * 1000 : Date.parse(stamp || '');
  return Number.isFinite(time) ? Math.max(0, Math.floor((now - time) / 1000)) : null;
};
export function formatRetry(rateLimit, now) {
  if (!rateLimit || rateLimit.limited == null) return UNKNOWN;
  const parts = [rateLimit.limited ? 'limited' : 'not limited'];
  const observed = Date.parse(rateLimit.observed_at || '');
  if (rateLimit.retry_after_s != null && Number.isFinite(Number(rateLimit.retry_after_s))) {
    const start = Number.isFinite(observed) ? observed : now;
    parts.push(`retry in ${Math.max(0, Math.ceil((start + Number(rateLimit.retry_after_s) * 1000 - now) / 1000))}s`);
  } else if (rateLimit.resets_at) parts.push(`resets ${String(rateLimit.resets_at)}`);
  return parts.join('; ');
}
const visible = (value, age, staleAfter) => age == null || age > staleAfter ? UNKNOWN : value == null ? UNKNOWN : String(value);
export function renderModel(json, now = Date.now(), staleAfter = 15) {
  const lanes = Array.isArray(json?.lanes) ? json.lanes : [];
  const rawOrder = Array.isArray(json?.pipeline?.order) ? json.pipeline.order : [];
  const labels = Array.isArray(json?.pipeline?.tier_labels) ? json.pipeline.tier_labels : [];
  const tiers = rawOrder.map((ids, tier) => ({tier, label: labels[tier] || `Tier ${tier}`, onlyIfNeeded: tier === 3,
    lanes: (Array.isArray(ids) ? ids : []).map(id => lanes.find(lane => lane.id === id)).filter(Boolean).map(lane => ({id: lane.id, label: lane.label || lane.id, state: lane.state || UNKNOWN}))}));
  const laneRows = lanes.map(lane => {
    const age = dateAge(lane.observed_at, now), stale = age == null || age > staleAfter;
    const metrics = lane.metrics || {};
    const pair = (a, b) => a == null && b == null ? UNKNOWN : `${visible(a, age, staleAfter)}/${visible(b, age, staleAfter)}`;
    return {id: String(lane.id || UNKNOWN), label: String(lane.label || lane.id || UNKNOWN), model: visible(lane.model, age, staleAfter), state: stale ? UNKNOWN : String(lane.state || UNKNOWN),
      tok: visible(metrics.tok_s, age, staleAfter), slots: pair(metrics.slots_busy, metrics.slots_total), queue: visible(metrics.queue, age, staleAfter),
      counts: pair(metrics.requests, metrics.errors), p95: visible(metrics.p95_latency_s, age, staleAfter), rate: stale ? UNKNOWN : formatRetry(lane.rate_limit, now),
      usage: stale || lane.usage == null ? UNKNOWN : JSON.stringify(lane.usage), age: age == null ? UNKNOWN : `${age}s`, stale,
      recent: Array.isArray(lane.recent) ? lane.recent : []};
  });
  const routes = Array.isArray(json?.pipeline?.routes) ? json.pipeline.routes.slice(-20).reverse().map(route => [route.at, route.task, route.lane, route.tier, route.outcome, route.escalated_from].map(v => v == null ? UNKNOWN : String(v))) : [];
  return {tiers, lanes: laneRows, routes, errors: Array.isArray(json?.errors) ? json.errors.map(item => `${item.lane || UNKNOWN}: ${item.error || UNKNOWN}`) : []};
}

function el(doc, tag, text, cls = '') { const node = doc.createElement(tag); if (cls) node.className = cls; node.textContent = text; return node; }
function tableRow(doc, values) { const row = doc.createElement('tr'); for (const value of values) row.append(el(doc, 'td', value)); return row; }
export function mountSuite({document: doc = document, window: win = window, fetch: request = fetch, now = Date.now, setInterval: every = setInterval, clearInterval: clear = clearInterval} = {}) {
  const ids = ['pipeline', 'lanes', 'routes', 'errors', 'freshness'];
  const nodes = Object.fromEntries(ids.map(id => [id, doc.getElementById(id)]));
  let data = null, lastSuccess = null, failed = false, expanded = null, timer = null;
  const render = () => {
    const age = lastSuccess == null ? null : Math.max(0, Math.floor((now() - lastSuccess) / 1000));
    nodes.freshness.textContent = `${failed ? 'Stale · ' : ''}Last update ${age == null ? UNKNOWN : `${age}s ago`}`;
    if (!data) return;
    const view = renderModel(data, now()); nodes.pipeline.replaceChildren();
    view.tiers.forEach((tier, i) => {
      const col = el(doc, 'div', '', 'pipeline-tier'); col.append(el(doc, 'h3', `${tier.label}${tier.onlyIfNeeded ? ' · only if needed' : ''}`));
      for (const lane of tier.lanes) { const chip = el(doc, 'span', `${lane.label} · ${lane.state}`, `lane-chip state-${lane.state}`); chip.dataset.lane = lane.id; col.append(chip); }
      nodes.pipeline.append(col); if (i < view.tiers.length - 1) nodes.pipeline.append(el(doc, 'span', '→', 'pipeline-arrow'));
    });
    nodes.lanes.replaceChildren();
    view.lanes.forEach(lane => { const tr = tableRow(doc, [lane.label, lane.model, lane.state, lane.tok, lane.slots, lane.queue, lane.counts, lane.p95, lane.rate, lane.usage, lane.age]);
      const button = el(doc, 'button', lane.label, 'lane-expand'); button.type = 'button'; button.setAttribute('aria-expanded', String(expanded === lane.id));
      tr.children[0].replaceChildren(button); button.addEventListener('click', () => { expanded = expanded === lane.id ? null : lane.id; render(); }); nodes.lanes.append(tr);
      if (expanded === lane.id) { const detail = doc.createElement('tr'), cell = doc.createElement('td'); cell.colSpan = 11; cell.append(el(doc, 'strong', 'Recent calls')); const list = doc.createElement('ul');
        for (const call of lane.recent) list.append(el(doc, 'li', [call.at, call.task, call.outcome, call.duration_s == null ? UNKNOWN : `${call.duration_s}s`].map(v => v == null ? UNKNOWN : String(v)).join(' · ')));
        if (!lane.recent.length) list.append(el(doc, 'li', UNKNOWN)); cell.append(list); detail.append(cell); nodes.lanes.append(detail); }
    });
    nodes.routes.replaceChildren(...view.routes.map(route => tableRow(doc, route)));
    nodes.errors.replaceChildren(...view.errors.map(error => el(doc, 'li', error)));
  };
  const poll = async () => { if (doc.hidden) return; try { const reply = await request('/api/suite'); if (!reply.ok) throw new Error('unavailable'); const next = await reply.json(); if (!next || !Array.isArray(next.lanes)) throw new Error('invalid feed'); data = next; lastSuccess = now(); failed = false; } catch (_) { failed = true; } render(); };
  const start = () => { if (!timer) timer = every(poll, 3000); poll(); };
  const stop = () => { if (timer) clear(timer); timer = null; };
  doc.addEventListener('visibilitychange', () => { if (doc.hidden) stop(); else start(); });
  if (!doc.hidden) start();
  return {poll, render, stop};
}
if (typeof document !== 'undefined' && document.getElementById('pipeline')) mountSuite();
