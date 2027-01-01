export const UNKNOWN = 'unknown';
const FRESH_SECONDS = 15;
const finite = value => typeof value === 'number' && Number.isFinite(value);
const timeMs = stamp => typeof stamp === 'number' ? stamp * 1000 : Date.parse(stamp || '');
// Same 2 s future-clock lead as monitor-store.mjs; suite.mjs stays a standalone page module.
const FUTURE_CLOCK_TOLERANCE_SECONDS = 2;
const dateAge = (stamp, now) => {
  const time = timeMs(stamp);
  if (!Number.isFinite(time)) return null;
  const age = (now - time) / 1000;
  // Up to 2 s ahead counts as age 0; a larger lead is unknown.
  return age < -FUTURE_CLOCK_TOLERANCE_SECONDS ? null : Math.max(0, age);
};
const humanAge = seconds => seconds == null ? UNKNOWN : seconds < 60 ? `${seconds}s` : seconds < 3600 ? `${Math.floor(seconds / 60)}m` : seconds < 86400 ? `${Math.floor(seconds / 3600)}h` : `${Math.floor(seconds / 86400)}d`;
const humanDuration = seconds => seconds < 60 ? `${seconds}s` : seconds < 3600 ? `${Math.floor(seconds / 60)}m` : seconds < 86400 ? `${Math.floor(seconds / 3600)}h ${Math.floor(seconds % 3600 / 60)}m` : `${Math.floor(seconds / 86400)}d ${Math.floor(seconds % 86400 / 3600)}h`;
const value = (input, stale) => stale || input == null || (typeof input === 'number' && !finite(input)) ? UNKNOWN : String(input);
const localTime = stamp => {
  const date = new Date(stamp || '');
  return Number.isFinite(date.getTime()) ? new Intl.DateTimeFormat(undefined, {hour:'2-digit',minute:'2-digit',second:'2-digit',hour12:false}).format(date) : UNKNOWN;
};
export function formatRetry(rateLimit, now, observedAt) {
  if (!rateLimit || rateLimit.limited == null) return UNKNOWN;
  const stamp = rateLimit.observed_at;
  const observed = timeMs(finite(stamp) ? stamp : stamp || observedAt);
  if (rateLimit.limited && rateLimit.resets_at) {
    const reset = Date.parse(rateLimit.resets_at);
    if (Number.isFinite(reset)) {
      const seconds = Math.max(0, Math.ceil((reset - now) / 1000));
      return `429 retry ${humanDuration(seconds)}`;
    }
  }
  if (finite(rateLimit.retry_after_s)) {
    const start = Number.isFinite(observed) ? observed : now;
    const seconds = Math.max(0, Math.ceil((start + rateLimit.retry_after_s * 1000 - now) / 1000));
    if (rateLimit.limited) return `429 retry ${humanDuration(seconds)}`;
  }
  if (!rateLimit.limited && rateLimit.used_percent != null) {
    const used = finite(rateLimit.used_percent) ? rateLimit.used_percent : UNKNOWN;
    if (rateLimit.resets_at) {
      const seconds = Math.max(0, Math.floor((Date.parse(rateLimit.resets_at) - now) / 1000));
      return `ok ${used}% (resets ${Math.floor(seconds / 86400)}d ${Math.floor(seconds % 86400 / 3600)}h)`;
    }
    return `ok ${used}%`;
  }
  return rateLimit.limited ? '429' : UNKNOWN;
}
export function renderModel(json, now = Date.now(), feedStale = false) {
  const lanes = Array.isArray(json?.lanes) ? json.lanes : [];
  const rawOrder = Array.isArray(json?.pipeline?.order) ? json.pipeline.order : [];
  const labels = Array.isArray(json?.pipeline?.tier_labels) ? json.pipeline.tier_labels : [];
  const elapsed = dateAge(json?.generated_at, now);
  const laneRows = lanes.map(lane => {
    const observed = dateAge(lane.observed_at, now);
    const age = finite(lane.age_s) && lane.age_s >= 0 && elapsed != null ? Math.max(observed ?? 0, lane.age_s + elapsed) : observed;
    // Each collector already judged its own evidence; a ledger lane stays valid between runs.
    const stale = feedStale || elapsed == null || elapsed > FRESH_SECONDS;
    const metrics = lane.metrics || {};
    const pair = (a, b) => a == null && b == null ? UNKNOWN : `${value(a, stale)}/${value(b, stale)}`;
    const orderedTier = rawOrder.findIndex(ids => Array.isArray(ids) && ids.includes(lane.id));
    return {id: String(lane.id || UNKNOWN), tier: Number.isInteger(lane.tier) ? lane.tier : (orderedTier < 0 ? 'unassigned' : orderedTier), reason: value(lane.reason, stale),
      label: String(lane.label || lane.id || UNKNOWN), model: value(lane.model, stale), state: stale ? UNKNOWN : value(lane.state, false),
      tok: value(metrics.tok_s, stale), slots: pair(metrics.slots_busy, metrics.slots_total), queue: value(metrics.queue, stale),
      counts: pair(metrics.requests, metrics.errors), p95: value(metrics.p95_latency_s, stale),
      rate: stale ? UNKNOWN : formatRetry(lane.rate_limit, now, lane.observed_at),
      usage: stale || lane.usage == null ? UNKNOWN : [lane.usage.runs_started_24h == null ? null : `${lane.usage.runs_started_24h} runs/24h`, lane.usage.calls_24h == null ? null : `${lane.usage.calls_24h} calls/24h`, lane.usage.used_percent == null ? null : `${lane.usage.used_percent}% used`].filter(Boolean).join(' · ') || UNKNOWN,
      age: humanAge(age == null ? null : Math.floor(age)), stale,
      recent: Array.isArray(lane.recent) ? lane.recent : []};
  });
  const tiers = rawOrder.map((ids, tier) => ({tier, label: labels[tier] || `Tier ${tier}`, onlyIfNeeded: tier === 3,
    lanes: (Array.isArray(ids) ? ids : []).map(id => laneRows.find(lane => lane.id === id)).filter(Boolean)
      .map(({id, label, reason, state}) => ({id, label, reason, state}))}));
  const routes = Array.isArray(json?.pipeline?.routes) ? json.pipeline.routes.slice(0, 20).map(route => [localTime(route.at), route.task, route.lane, route.tier, route.outcome, route.escalated_from].map(v => v == null ? UNKNOWN : String(v))) : [];
  const assignedTiers = [...new Set(laneRows.filter(lane => lane.tier !== 'unassigned').map(lane => lane.tier))].sort((a,b) => a-b);
  const laneGroups = assignedTiers.map(tier => ({tier, label:labels[tier] ? labels[tier].replace(/\s*\(only if needed\)\s*/i, '') : `Tier ${tier}`, lanes:laneRows.filter(lane => lane.tier === tier)}));
  if (laneRows.some(lane => lane.tier === 'unassigned')) laneGroups.push({tier:'unassigned', label:'Unassigned', lanes:laneRows.filter(lane => lane.tier === 'unassigned')});
  return {tiers, lanes: laneRows, laneGroups, routes,
    errors: Array.isArray(json?.errors) ? json.errors.map(item => `${item.lane || UNKNOWN}: ${item.error || UNKNOWN}`) : []};
}

function el(doc, tag, text, cls = '') { const node = doc.createElement(tag); if (cls) node.className = cls; node.textContent = text; return node; }
function tableRow(doc, values) { const row = doc.createElement('tr'); for (const item of values) row.append(el(doc, 'td', item)); return row; }
export function mountSuite({document: doc = document, window: win = window, fetch: request = fetch, now = Date.now, setInterval: every = setInterval, clearInterval: clear = clearInterval} = {}) {
  const nodes = Object.fromEntries(['pipeline','lanes','routes','errors','freshness'].map(id => [id, doc.getElementById(id)]));
  const laneButtons = new Map();
  let data = null, failed = false, expanded = null, timer = null, ageTimer = null, pollTask = null;
  const render = () => {
    const currentTime = now();
    if (pollTask && currentTime - pollTask.started >= FRESH_SECONDS * 1000) cancelPoll();
    const age = dateAge(data?.generated_at, currentTime);
    const stale = failed || (data && (age == null || age > FRESH_SECONDS));
    nodes.freshness.textContent = `${stale ? 'Stale · ' : ''}Last update ${age == null ? UNKNOWN : `${Math.floor(age)}s ago`}`;
    if (!data) return;
    const view = renderModel(data, currentTime, stale); nodes.pipeline.replaceChildren();
    view.tiers.forEach((tier, i) => {
      const col = el(doc, 'div', '', 'pipeline-tier'); col.append(el(doc, 'h3', tier.label));
      for (const lane of tier.lanes) { const chip = el(doc, 'span', `${lane.label} — ${lane.state}`, `lane-chip state-${lane.state}`); chip.setAttribute('aria-label', `${lane.label}: State: ${lane.state}`); if(lane.reason !== UNKNOWN)chip.title=lane.reason; col.append(chip); }
      nodes.pipeline.append(col); if (i < view.tiers.length - 1) nodes.pipeline.append(el(doc, 'span', '→', 'pipeline-arrow'));
    });
    const focusedLane = [...laneButtons].find(([,button]) => button === doc.activeElement)?.[0];
    laneButtons.clear();
    nodes.lanes.replaceChildren();
    for (const group of view.laneGroups) {
      const heading = doc.createElement('tr'), title = doc.createElement('th'); title.colSpan = 11; title.scope = 'rowgroup'; title.textContent = group.label; heading.append(title); nodes.lanes.append(heading);
      group.lanes.forEach(lane => {
        const tr = tableRow(doc, [lane.label,lane.model,lane.state,lane.tok,lane.slots,lane.queue,lane.counts,lane.p95,lane.rate,lane.usage,lane.age]);
        tr.children[0].title=lane.reason;
        const button = el(doc,'button',lane.label,'lane-expand'); button.type='button'; button.setAttribute('aria-expanded',String(expanded===lane.id)); tr.children[0].replaceChildren(button);
        laneButtons.set(lane.id, button);
        if(lane.reason !== UNKNOWN) tr.children[0].append(el(doc,'span',lane.reason,'lane-reason'));
        button.addEventListener('click',()=>{expanded=expanded===lane.id?null:lane.id;render();}); nodes.lanes.append(tr);
        if (expanded===lane.id) { const detail=doc.createElement('tr'), cell=doc.createElement('td'), list=doc.createElement('ul'); cell.colSpan=11; cell.append(el(doc,'strong','Recent calls'));
          for (const call of lane.recent) list.append(el(doc,'li',[call.at,call.task,call.outcome,call.duration_s==null?UNKNOWN:`${call.duration_s}s`].map(v=>v==null?UNKNOWN:String(v)).join(' ·')));
          if (!lane.recent.length) list.append(el(doc,'li',UNKNOWN)); cell.append(list); detail.append(cell); nodes.lanes.append(detail); }
      });
    }
    laneButtons.get(focusedLane)?.focus({preventScroll: true});
    nodes.routes.replaceChildren(...view.routes.map(route=>tableRow(doc,route))); nodes.errors.replaceChildren(...view.errors.map(error=>el(doc,'li',error)));
  };
  const cancelPoll = () => {
    if (!pollTask) return;
    const task = pollTask;
    pollTask = null;
    task.controller.abort();
    task.finish();
  };
  const poll = () => {
    if (doc.hidden) return Promise.resolve();
    if (pollTask) return pollTask.promise;
    const task = {started: now(), controller: new AbortController()};
    task.promise = new Promise(resolve => { task.finish = resolve; });
    pollTask = task;
    (async () => {
      try {
        const reply = await request('/api/suite', {signal: task.controller.signal});
        if (pollTask !== task) return;
        if (!reply.ok) throw new Error('unavailable');
        const next = await reply.json();
        if (pollTask !== task) return;
        if (!Array.isArray(next?.lanes)) throw new Error('invalid feed');
        data = next;
        failed = false;
      } catch (_) {
        if (pollTask === task) failed = true;
      } finally {
        if (pollTask === task) {
          pollTask = null;
          task.finish();
          render();
        }
      }
    })();
    return task.promise;
  };
  const start = () => { if(!timer)timer=every(poll,3000); if(!ageTimer)ageTimer=every(render,1000); render(); poll(); };
  const stop = () => { if(timer)clear(timer); if(ageTimer)clear(ageTimer); timer=null; ageTimer=null; cancelPoll(); };
  doc.addEventListener('visibilitychange',()=>{if(doc.hidden)stop();else start();}); if(!doc.hidden)start();
  return {poll,render,stop};
}
if (typeof document !== 'undefined' && document.getElementById('pipeline')) mountSuite();
