import {slotCurrent} from './fleet-state.mjs';

/** Stable, responsive coordinates for the monitor's constellation map. */
const ACTIVE_STATES = new Set(['busy', 'generating']);

/** Shared display spelling for model IDs; preserve the full ID in evidence. */
export function friendlyModelName(id) {
  return String(id).split('/').pop().replaceAll('-', ' ')
    .replace(/\b(gemma|qwen)\b/gi, s => s[0].toUpperCase() + s.slice(1))
    .replace(/\bgpt\b/gi, 'GPT').replace(/\boss\b/gi, 'OSS').replace(/^./, s => s.toUpperCase());
}

/** A presentation choice for this Mac; telemetry and model control keep the full feed. */
export const CORE_MODEL_IDS = Object.freeze([
  'openai/gpt-oss-20b',
  'qwen/qwen3.8-27b',
  'google/gemma-4-26b-a4b-qat',
  'qwen/qwen3.6-35b-a3b',
  'google/gemma-3-4b',
  'text-embedding-nomic-embed-text-v1.5',
]);
const CORE_MODEL_SET = new Set(CORE_MODEL_IDS);
const modelRowKey = row => `${row?.host}\n${row?.id}`;
const lastObservedInUse = row => row?.loaded === true || ACTIVE_STATES.has(row?.state)
  || (Number.isSafeInteger(row?.queued) && row.queued > 0);

/** Keep a non-core Mac model visible when it was last reported loaded or in use. */
export function runtimeModelRoster(rows, { scope = 'core', observedRows = rows } = {}) {
  const input = Array.isArray(rows) ? rows : [];
  const observations = new Map((Array.isArray(observedRows) ? observedRows : [])
    .filter(row => row && typeof row === 'object').map(row => [modelRowKey(row), row]));
  const visible = [], hidden = [], operationalExtras = [];
  const discovered = new Set(), core = new Set(), instances = new Set();
  for (const row of input) {
    if (!row || typeof row !== 'object') continue;
    const canonical = row.modelKey || row.id;
    if (row.host === 'mac') {
      discovered.add(canonical);
      if (CORE_MODEL_SET.has(canonical)) core.add(canonical);
    }
    const identity = modelRowKey(row);
    if (row.representedByInstances === true || instances.has(identity)) continue;
    instances.add(identity);
    if (row.host !== 'mac') { visible.push(row); continue; }
    if (CORE_MODEL_SET.has(canonical)) { visible.push(row); continue; }
    if (scope === 'all') { visible.push(row); continue; }
    if (lastObservedInUse(observations.get(modelRowKey(row)) || row)) {
      visible.push(row);
      operationalExtras.push(row);
    } else hidden.push(row);
  }
  return { visible, hidden, operationalExtras, coreDiscovered: core.size, macDiscovered: discovered.size };
}

export function prioritizeRuntimeModels(models, visibleLimit = Infinity) {
  const ordered = [...models].sort((a, b) => Number(ACTIVE_STATES.has(b.state)) - Number(ACTIVE_STATES.has(a.state))
    || Number(b.loaded === true) - Number(a.loaded === true)
    || String(a.id).localeCompare(String(b.id)));
  const active = ordered.filter(model => ACTIVE_STATES.has(model.state));
  const inactive = ordered.filter(model => !ACTIVE_STATES.has(model.state));
  const visible = [...active, ...inactive.slice(0, Math.max(0, visibleLimit - active.length))];
  const visibleSet = new Set(visible);
  return { visible, overflow: inactive.filter(model => !visibleSet.has(model)) };
}

/** A Windows host node is inventory-only and requires a recent advertised worker heartbeat. */
export function hasAdvertisedWindowsWorker(worker, { feedFresh, snapshotAge = 0, maxAge = 60 } = {}) {
  return Boolean(feedFresh && worker?.state === 'advertised'
    && Number.isFinite(worker.ageSeconds) && worker.ageSeconds >= 0
    && worker.ageSeconds + Math.max(0, snapshotAge) <= maxAge);
}

/** AFM is a separate Mac adapter lane, never part of the LM Studio Core 6 count. */
export function afmView(status, { feedFresh = false, host = 'mac' } = {}) {
  if (host !== 'mac') return { visible: false, state: 'unknown', label: 'Unavailable', tone: 'muted' };
  const allowed = ['executable', 'missing', 'untrusted', 'not-executable', 'unknown'];
  const state = feedFresh && status?.schemaVersion === 1 && status?.host === 'mac'
    && allowed.includes(status.state) ? status.state : 'unknown';
  const labels = {
    executable: 'Adapter executable',
    missing: 'Adapter missing',
    untrusted: 'Adapter untrusted',
    'not-executable': 'No execute permission',
    unknown: 'Adapter status unknown',
  };
  return { visible: true, state, label: labels[state], tone: state === 'executable' ? 'ok' : state === 'unknown' ? 'muted' : 'warn',
    inference: 'Not tested by passive feed' };
}

/** Jev's opt-in and archived judgment are passive metadata, never live health or generation. */
export function jevView(component, { feedFresh = false, snapshotAge = 0 } = {}) {
  const state = feedFresh && ['configured', 'unavailable'].includes(component?.state) ? component.state : 'unknown';
  const recordedAge = component?.lastJudgedAgeSeconds;
  const lastJudgedAgeSeconds = Number.isFinite(recordedAge) && recordedAge >= 0
    ? recordedAge + Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0) : null;
  return { state, lastJudgedAgeSeconds,
    detail: typeof component?.detail === 'string' ? component.detail : null };
}

/** Integrity and observation freshness, separate from the last event's timestamp. */
export function windowsJobsEvidence(jobs, source, {feedFresh = false, snapshotAge = 0} = {}) {
  const clocks=['observedAgeSeconds','observationAgeSeconds'].filter(key=>Object.hasOwn(source||{},key)).map(key=>source[key]);
  const observed=clocks.length?clocks.every(age=>Number.isFinite(age)&&age>=0)?Math.max(...clocks):null:source?.ageSeconds;
  const current = Boolean(feedFresh) && jobs?.schemaVersion === 1 && jobs.journal === 'recorded'
    && ['live', 'recorded'].includes(source?.state)
    && Number.isFinite(observed) && observed >= 0 && Number.isFinite(snapshotAge)
    && snapshotAge >= 0 && observed + snapshotAge <= 30;
  const complete = current && jobs?.schemaVersion === 1 && jobs.journal === 'recorded'
    && jobs.complete === true && Array.isArray(jobs.inFlight) && Array.isArray(jobs.recent);
  // A departed waiting client does not establish that its remote work stopped.
  const allWaitersObserved = Number.isSafeInteger(jobs?.unsettled) && jobs.unsettled >= 0
    && jobs.unsettled === jobs.inFlight?.length;
  return {current, complete, inFlightComplete: complete && allWaitersObserved && jobs.inFlightTruncated !== true,
    recentComplete: complete && jobs.recentTruncated !== true};
}

/** Windows jobs from the Mac dispatcher journal, aged by the snapshot's own age. */
export function windowsJobsView(jobs, { feedFresh, snapshotAge = 0, source = null } = {}) {
  const extra = Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0);
  const valid = Boolean(jobs && typeof jobs === 'object' && !Array.isArray(jobs) && jobs.schemaVersion === 1
    && Array.isArray(jobs.inFlight) && Array.isArray(jobs.recent));
  const aged = row => ({ ...row, ageSeconds: row.ageSeconds + extra });
  const inFlight = valid && Array.isArray(jobs.inFlight)
    ? jobs.inFlight.filter(row => row && Number.isFinite(row.ageSeconds) && row.ageSeconds >= 0 && Number.isFinite(row.timeoutSeconds) && row.timeoutSeconds >= 0)
      .map(aged).filter(row => row.ageSeconds <= row.timeoutSeconds + 30)
    : [];
  const recent = valid && Array.isArray(jobs.recent)
    ? jobs.recent.filter(row => row && Number.isFinite(row.ageSeconds) && row.ageSeconds >= 0 && typeof row.state === 'string').map(aged)
    : [];
  const last = valid ? jobs.lastSuccess : null;
  const lastVerified = last && typeof last.model === 'string' && Number.isFinite(last.elapsedSeconds)
    && Number.isFinite(last.ageSeconds) && last.ageSeconds >= 0 ? aged(last) : null;
  // "Current" only while the feed is fresh, the success is recent and no newer
  // job has settled differently; an old success stays history in the inspector.
  const newest = [...recent].sort((a, b) => a.ageSeconds - b.ageSeconds)[0];
  const complete = valid && jobs.complete === true && !['absent', 'invalid'].includes(jobs.journal);
  const jobObservedAge = jobs?.observationAgeSeconds === undefined ? 0 : jobs.observationAgeSeconds;
  const jobObservationCurrent = Number.isFinite(jobObservedAge) && jobObservedAge >= 0 && jobObservedAge + extra <= (jobs?.journal === 'codemode-runs' ? 10 : 3);
  const current = valid && jobs.complete !== false && jobObservationCurrent && Boolean(feedFresh) && Boolean(lastVerified) && lastVerified.ageSeconds <= 1800
    && (!newest || newest.ageSeconds > lastVerified.ageSeconds || (newest.state === 'success' && newest.id === lastVerified.id));
  const knownSource = source && ['windows-jobs', 'codemode-runs'].includes(source.id);
  const observedAge = Object.hasOwn(source || {}, 'observationAgeSeconds') ? source.observationAgeSeconds : source?.observedAgeSeconds;
  const observationCurrent = knownSource && jobs?.journal === 'recorded'
    ? windowsJobsEvidence(jobs, source, {feedFresh: true, snapshotAge}).current
    : (!Object.hasOwn(source || {}, 'observationAgeSeconds') && !Object.hasOwn(source || {}, 'observedAgeSeconds'))
    || Number.isFinite(observedAge) && observedAge >= 0 && observedAge + extra <= 30;
  const sourceUnavailable = knownSource && (!['live', 'recorded'].includes(source.state)
    || !observationCurrent || source.complete === false || source.truncated === true);
  const availabilityKnown = valid && complete && jobObservationCurrent && (!Object.prototype.hasOwnProperty.call(jobs, 'availability')
    || jobs.availability?.state === 'available');
  const availability = !availabilityKnown || sourceUnavailable ? 'unknown' : 'available';
  const feedAvailable = Boolean(feedFresh) && availability === 'available';
  // Recorded history and completed manifests cannot establish whether a job is currently running.
  const liveSourceAvailable = availability === 'available' && jobs?.liveAvailable !== false && source?.id !== 'codemode-runs'
    && (!knownSource || source.state === 'live'
      || jobs.liveAvailable === true && Object.hasOwn(source, 'observationAgeSeconds') || jobs.journal === 'recorded' && jobs.liveAvailable !== false && (Object.hasOwn(source, 'observationAgeSeconds') || Object.hasOwn(source, 'observedAgeSeconds') || Object.hasOwn(source, 'ageSeconds')) && observationCurrent);
  const liveAvailable = feedAvailable && liveSourceAvailable;
  return { currentEvidence: feedAvailable, inFlightTruncated: jobs?.inFlightTruncated === true, recentTruncated: jobs?.recentTruncated === true, running: liveAvailable && inFlight.length > 0, inFlight: (valid && jobs?.liveAvailable !== false && source?.id !== 'codemode-runs' && (!knownSource || source.state === 'live' || jobs.liveAvailable === true || jobs.journal === 'recorded' && (Object.hasOwn(source,'observedAgeSeconds') || Object.hasOwn(source,'ageSeconds') || Object.hasOwn(source,'observationAgeSeconds')))) ? inFlight : [], recent, lastVerified, current: current && feedAvailable,
    complete, observationCurrent: observationCurrent && jobObservationCurrent, availability, feedAvailable, liveAvailable, liveSourceAvailable: valid && complete && (!Object.hasOwn(jobs,'availability') || jobs.availability?.state==='available') && jobs?.liveAvailable !== false && source?.id !== 'codemode-runs' && (!knownSource || source.state==='live' || jobs.journal==='recorded' && ['observationAgeSeconds','observedAgeSeconds','ageSeconds'].some(key=>Object.hasOwn(source,key))),
    reason: typeof jobs?.availability?.reason === 'string' ? jobs.availability.reason : null };
}

const LANE_IDS = ['fast', 'deep'];
const CLIENT_LABEL = /^[a-z0-9][a-z0-9._-]{0,39}$/i;
const slotCount = value => Number.isSafeInteger(value) && value >= 0 ? value : null;

/** Windows headless lanes and the clients journaled against them; nothing is inferred beyond the snapshot. */
export function windowsLaneView(worker, jobs, { feedFresh, snapshotAge = 0 } = {}) {
  const fresh = Boolean(feedFresh), raw = worker?.lanes, extra = Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0);
  const beat = ['advertised', 'degraded', 'stopped', 'unknown'].includes(worker?.state) && Number.isFinite(worker?.ageSeconds)
    && worker.ageSeconds >= 0 && worker.ageSeconds + extra <= 60;
  const visible = fresh && beat && worker.complete !== false && Boolean(raw) && typeof raw === 'object' && !Array.isArray(raw);
  const lanes = visible ? LANE_IDS.map(id => [id, raw[id]])
    .filter(([, lane]) => lane && typeof lane === 'object'
      && (typeof lane.up === 'boolean' || lane.up === null || ['up', 'down', 'unknown'].includes(lane.health?.state)
        || ['unknown', 'stale', 'undeclared', 'unreachable', 'no_identity', 'no-identity'].includes(lane.status))
      && typeof lane.model === 'string' && lane.model.trim() && lane.model.length <= 80)
    .map(([id, lane]) => {
      const busy = slotCount(lane.slotsBusy), total = slotCount(lane.slotsTotal), slots = busy !== null && total !== null && busy <= total;
      const health = ['up', 'down', 'unknown'].includes(lane.health?.state) ? lane.health.state
        : lane.up === null || ['unknown', 'stale', 'undeclared', 'unreachable', 'no_identity', 'no-identity'].includes(lane.status)
          ? 'unknown' : lane.up === true ? 'up' : lane.up === false ? 'down' : 'unknown';
      const knownSlots = health !== 'unknown' && slots;
      const healthReason = typeof lane.health?.reason === 'string' && lane.health.reason.trim()
        ? lane.health.reason.trim().slice(0, 120) : null;
      return { id, label: `${id} · ${lane.model.trim().split('/').pop()}`, up: health === 'up' ? true : health === 'down' ? false : null,
        busy: knownSlots ? busy : null, total: knownSlots ? total : null, ...(healthReason ? { healthReason } : {}) };
    }) : [];
  const h = worker?.headless, left = Number.isSafeInteger(h?.expiresInSeconds) ? h.expiresInSeconds - extra : null;
  const headlessFresh = fresh && beat;
  const on = headlessFresh && h?.state === 'on' && left !== null && left > 0;
  const label = on ? `Headless on · ${Math.floor(left / 3600)}h ${Math.floor(left % 3600 / 60)}m left`
    : headlessFresh && (h?.state === 'off' || h?.state === 'on' && left !== null && left <= 0) ? 'Headless off' : 'Headless unknown';
  const laneIds = new Set(lanes.map(lane => lane.id)), edges = new Map();
  const projected = Array.isArray(jobs?.recent) && Object.hasOwn(jobs, 'currentEvidence');
  const journal = projected ? jobs : windowsJobsView(jobs, {feedFresh: fresh, snapshotAge: extra});
  const recent = projected || jobs?.schemaVersion === 1 ? journal.recent
    : Array.isArray(jobs?.recent) ? jobs.recent.filter(row => Number.isFinite(row?.ageSeconds) && row.ageSeconds >= 0)
      .map(row => ({...row, ageSeconds: row.ageSeconds + extra})) : [];
  const liveRows = fresh && jobs?.currentEvidence !== false && journal.running && journal.liveAvailable !== false ? journal.inFlight : [];
  const liveLanes = new Set(liveRows.filter(row => laneIds.has(row.lane)).map(row => row.lane));
  lanes.forEach(lane => {
    lane.live = liveLanes.has(lane.id);
    // Last measured generation speed on this lane, from the newest successful journaled job.
    const done = recent.filter(row => row && row.lane === lane.id && row.state === 'success'
      && Number.isFinite(row.predictedPerSecond) && row.predictedPerSecond > 0 && Number.isFinite(row.ageSeconds))
      .sort((a, b) => a.ageSeconds - b.ageSeconds)[0];
    lane.rate = done ? done.predictedPerSecond : null;
    lane.rateAgeSeconds = done ? done.ageSeconds : null;
  });
  // Use each validated row's lane/client, never join liveness by job ID: duplicate
  // IDs on different lanes must not promote an expired or malformed row.
  const rows = [...liveRows.map(row => [row, true]),
    ...(Array.isArray(jobs?.inFlight) ? jobs.inFlight.map(row => [row, false]) : []),
    ...(Array.isArray(jobs?.recent) ? jobs.recent.map(row => [row, false]) : [])];
  for (const [row, live] of rows) {
    if (!row || typeof row.client !== 'string' || !CLIENT_LABEL.test(row.client) || !laneIds.has(row.lane)) continue;
    const client = row.client.toLowerCase(), key = `${client}\n${row.lane}`;
    if (!edges.has(key) || (live && !edges.get(key).live)) edges.set(key, { client, lane: row.lane, live });
  }
  // The Mac observer (or the dispatcher) rejected the heartbeat's lane detail: say so, not "absent".
  const lanesError = fresh && beat && typeof worker?.lanesError === 'string' && worker.lanesError.trim() !== '';
  // fresh and beat say why lanes are hidden: a stale feed, or a missing or old worker heartbeat.
  return { visible, fresh, beat, headlessFresh, lanesError, headless: { on, label }, lanes, edges: [...edges.values()] };
}

/** Inspector rows for the PC lanes; a hidden lane list names its actual reason. */
export function windowsLaneRows(view) {
  if (view?.visible) {
    return view.lanes.length ? view.lanes.map(lane => [`Lane ${lane.label}`,
      [lane.up === true ? 'Up' : lane.up === false ? 'Down' : 'Unknown', lane.total !== null ? `${lane.busy}/${lane.total} slots busy` : 'Slots unknown',
        lane.up === null ? lane.healthReason : null].filter(Boolean).join(' · ')])
      : [['Lanes', 'Lane detail malformed']];
  }
  if (!view?.fresh) return [['Lanes', 'Not reported (live feed stale)']];
  if (!view.beat) return [['Lanes', 'Not reported (worker heartbeat not fresh)']];
  return [['Lanes', view.lanesError ? 'Lane detail malformed' : 'Heartbeat has no lane detail']];
}


/** Activity headline shared by the Windows lane inspector and focused regressions. */
export function windowsLaneActivitySummary(lane) {
  const known = lane?.total !== null && lane?.total !== undefined && lane?.busy !== null && lane?.busy !== undefined;
  const title = lane?.up === false ? 'Lane down' : lane?.up === null || !lane ? 'Lane unknown'
    : lane.live ? 'Job in flight now' : known && lane.busy > 0 ? `${lane.busy} of ${lane.total} slots busy`
      : known ? 'Up · idle' : 'Up · activity unknown';
  const tone = lane?.up === false ? 'bad' : lane?.live ? 'live' : lane?.up === true && known && lane.busy > 0 ? 'ok' : 'muted';
  return { title, tone };
}

/**
 * Caption positions for one map node, in node-local layout units. `scale` grows as the map zooms
 * out (captions keep a readable size), so fixed layout gaps shrink relative to them. Side captions
 * (PC lanes) read outward. The PC hub's subtitle moves above the hub whenever, at this zoom, it would
 * reach the captions of the lanes hanging `laneGap` units below it. Above the hub it shares the band
 * with the Mac hub's captions and the nearest client branch, so it switches to the node's short
 * `subtitleAbove` (status and time only; the inspector keeps the full line). `subText` is the text to show.
 */
export function nodeCaptionLayout(node, scale, { laneGap = Infinity } = {}) {
  const r = node.r;
  if (node.captionSide) {
    const x = (r + 7) * (node.captionSide === 'left' ? -1 : 1), anchor = node.captionSide === 'left' ? 'end' : 'start';
    return { label: { x, y: 4 * scale, anchor }, sub: { x, y: 16 * scale, anchor }, subAbove: false, subText: node.subtitle };
  }
  const label = { x: 0, y: node.captionAbove ? -(r + 9 * scale) : r + (node.hub ? 30 : node.root ? 25 : 19) * scale, anchor: 'middle' };
  const below = r + (node.hub ? 44 : node.root ? 39 : 32) * scale;
  // Subtitle bottom (baseline + 2*scale descent) plus a 3-unit margin against a lane label's top
  // (baseline 4*scale, 12*scale font, about 10*scale above its baseline).
  const subAbove = node.kind === 'windows-worker' && below + 2 * scale + 3 > laneGap - 6 * scale;
  const subText = subAbove && typeof node.subtitleAbove === 'string' ? node.subtitleAbove : node.subtitle;
  return { label, sub: { x: 0, y: subAbove ? -(r + 9 * scale) : below, anchor: 'middle' }, subAbove, subText };
}

// Keep Windows Mac satellites below their parent's status at readable zooms.
// One offset preserves the separation between portrait satellites.
export function windowsMacCaptionShift(peerBottom, modelTops, { gap = 4 } = {}) {
  if (!Number.isFinite(peerBottom) || !Array.isArray(modelTops) || !Number.isFinite(gap) || gap < 0) return 0;
  const tops = modelTops.filter(Number.isFinite);
  if (!tops.length) return 0;
  const shift = Math.max(0, peerBottom + gap - Math.min(...tops));
  return Number.isFinite(shift) ? shift : 0;
}

export function parseParameterCount(value) {
  if (typeof value === 'number') return Number.isFinite(value) && value > 0 && value <= 1e15 ? value : null;
  if (typeof value !== 'string') return null;
  const match = value.trim().match(/^([\d,]+(?:\.\d+)?)\s*([KMBT])?(?:\s+parameters?)?$/i);
  if (!match) return null;
  const amount = Number(match[1].replaceAll(',', ''));
  const multiplier = ({ K: 1e3, M: 1e6, B: 1e9, T: 1e12 })[String(match[2] || '').toUpperCase()] || 1;
  const count = amount * multiplier;
  return Number.isFinite(count) && count > 0 && count <= 1e15 ? count : null;
}

export function modelStarSize(model) {
  const parameters = parseParameterCount(model?.metadata?.parameters ?? model?.parameters);
  const bytes = Number.isSafeInteger(model?.sizeBytes) && model.sizeBytes > 0 && model.sizeBytes <= 1e16 ? model.sizeBytes : null;
  const basis = parameters ? 'parameter count' : bytes ? 'installed size proxy' : 'unknown';
  const amount = parameters || bytes;
  const lower = basis === 'parameter count' ? 1e8 : 1e8;
  const upper = basis === 'parameter count' ? 1e12 : 1e12;
  const fraction = amount ? Math.max(0, Math.min(1, (Math.log10(amount) - Math.log10(lower)) / (Math.log10(upper) - Math.log10(lower)))) : 0;
  const radius = amount ? 10 + fraction * 12 : 11;
  const metadata = model?.metadata || {}, capabilities = metadata.capabilities || {};
  const type = typeof metadata.type === 'string' ? metadata.type.toLowerCase() : '';
  const color = 'currentColor';
  const labels = [['vision',capabilities.vision],['tool use',capabilities.toolUse],['reasoning',capabilities.reasoning],['reasoning options',capabilities.reasoningOptions]]
    .filter(([,enabled]) => enabled === true).map(([label]) => label);
  if (/embed/.test(type)) labels.unshift('embedding');
  const capabilityKnown = ['vision','toolUse','reasoning','reasoningOptions'].some(key => typeof capabilities[key] === 'boolean');
  const value = parameters ? `${parameters.toLocaleString('en-US')} parameters`
    : bytes ? `${(bytes / 1e9).toFixed(2)} GB installed-size proxy` : 'Unknown';
  return { radius, basis, amount, value, parameters, bytes, color, capabilityLabel: labels.length ? labels.join(' · ') : capabilityKnown ? 'No listed capabilities' : 'Capabilities unknown' };
}

export function constellationLayout(runtimeCount, clients, { viewportWidth = 820, viewportHeight = 640, host = 'mac' } = {}) {
  const width = Math.max(320, viewportWidth), height = Math.max(420, viewportHeight);
  const portrait = width < 600 || height > width * 1.2;
  const compactLandscape = !portrait && width < 900;
  const hostLabel = host === 'windows' ? 'PC' : 'MAC';
  const center = portrait
    ? { x: width / 2, y: Math.max(92, height * .22) }
    : compactLandscape ? { x: width * .52, y: height / 2 }
      : { x: width / 2 + 105, y: height / 2 };
  const cols = Math.min(3, Math.max(1, runtimeCount));
  const rows = Math.ceil(runtimeCount / cols);
  const cellX = compactLandscape ? 60 : portrait ? Math.min(72, width * .17) : 86;
  const cellY = compactLandscape ? 70 : 76;
  // Models retain a compact, ordered group next to the Mac hub. This restores
  // the legibility of the original 3x3 inventory while preserving direct spokes.
  const modelCenter = portrait
    ? { x: center.x, y: center.y + 228 }
    : { x: center.x - (compactLandscape ? width * .25 : 245), y: center.y };
  const runtimeModels = Array.from({ length: runtimeCount }, (_, index) => {
    const col = index % cols, row = Math.floor(index / cols);
    return {
      x: modelCenter.x + (col - (Math.min(cols, runtimeCount) - 1) / 2) * cellX,
      y: modelCenter.y + (row - (rows - 1) / 2) * cellY,
    };
  });
  const clientLanes = clients.map((client, index) => {
    const count = Math.max(1, client.modelCount);
    if (portrait) {
      const x = width * ((index + 1) / (clients.length + 1));
      // Keep the client branches close enough to read as one constellation,
      // while leaving room for the last model row and its captions.
      const y = Math.max(height * .60, modelCenter.y + (rows - 1) * cellY / 2 + 116);
      const offsets = Array.from({ length: count }, (_, i) => (i - (count - 1) / 2) * 30);
      return { x, y, models: offsets.map((offset, i) => ({ x, y: y + 44 + i * 34 + offset * .25 })) };
    }
    const spreadStep = compactLandscape
      ? Math.min(110, height * .28 / Math.max(1, (clients.length - 1) / 2))
      : Math.min(150, height * .25);
    const spread = clients.length <= 1 ? 0 : (index - (clients.length - 1) / 2) * spreadStep;
    const x = center.x + (compactLandscape ? width * .24 : Math.min(width * .27, 225)), y = center.y + spread;
    const modelCols = Math.min(2, count), modelRows = Math.ceil(count / modelCols);
    return { x, y, models: Array.from({ length: count }, (_, i) => ({
      x: x + (compactLandscape ? 52 : 78) + (i % modelCols) * (compactLandscape ? 38 : 44),
      y: y + (Math.floor(i / modelCols) - (modelRows - 1) / 2) * 34,
    })) };
  });
  const pipeline = portrait
    ? { x: Math.max(40, center.x - Math.min(width * .35, 175)), y: center.y - 12 }
    : { x: center.x, y: Math.max(55, center.y - Math.min(height * .34, 210)) };
  // Jev is a child of Nisi Inference, offset from AFM and the Mac hub in both layouts.
  const jev = portrait
    ? { x: pipeline.x + 60, y: pipeline.y + 65 }
    : { x: pipeline.x + 10, y: pipeline.y + 70 };
  const afm = portrait
    ? { x: pipeline.x, y: center.y + 110 }
    : { x: center.x + (compactLandscape ? 100 : 125), y: pipeline.y + 65 };
  // The Windows PC is its own constellation: below the Mac hub in wide views,
  // beside it in portrait. Its lanes fan out under the PC hub, clear of clients.
  const windows = portrait
    ? { x: Math.min(width - 40, center.x + Math.min(width * .35, 175)), y: center.y - 12 }
    : { x: center.x, y: center.y + (compactLandscape ? 170 : Math.max(180, Math.min(height * .36, 240))) };
  const windowsLanes = portrait
    ? [0, 1].map(i => ({ x: windows.x, y: windows.y + 58 + i * 54 }))
    : [-1, 1].map(side => ({ x: windows.x + side * (compactLandscape ? 62 : 74), y: windows.y + 64 }));
  const labels = portrait ? [
    { text: 'NISI INFERENCE', x: pipeline.x, y: pipeline.y - 26, align: 'middle', kind: 'pipeline' },
    { text: hostLabel, x: center.x, y: center.y - 38, align: 'middle', kind: 'mac' },
    { text: `LOCAL MODELS · ${runtimeCount}`, x: modelCenter.x, y: modelCenter.y - rows * cellY / 2 - 26, align: 'middle', kind: 'local' },
    { text: 'CLIENTS', x: width / 2, y: clientLanes.length ? clientLanes[0].y - 34 : height * .69 - 34, align: 'middle', kind: 'clients' },
  ] : [
    { text: `LOCAL MODELS · ${runtimeCount}`, x: modelCenter.x, y: modelCenter.y - rows * cellY / 2 - 27, align: 'middle', kind: 'local' },
    { text: hostLabel, x: center.x, y: center.y - 38, align: 'middle', kind: 'mac' },
    { text: 'CLIENTS', x: clientLanes[0]?.x ?? center.x, y: clientLanes.length ? clientLanes[0].y - 42 : center.y - Math.min(height * .42, 260), align: 'middle', kind: 'clients' },
    { text: 'NISI INFERENCE', x: pipeline.x, y: pipeline.y - 27, align: 'middle', kind: 'pipeline' },
  ];
  return { runtime: center, runtimeModels, pipeline, jev, afm, windows, windowsLanes, windowsLabel: { x: windows.x, y: windows.y - 28 }, clientLanes, labels, radiusX: width * .38, radiusY: height * .42, portrait };
}

// Retain the old export name for older dashboard smoke checks while changing
// its geometry to the constellation layout.
export const focusedLaneLayout = constellationLayout;

/** Fit actual graph geometry into the map's currently visible viewport area. */
export function fitGraph(nodes, area, { horizontalPadding = 32, verticalPadding = 40, maxScale = 1.6, minScale = 0.08 } = {}) {
  if (!nodes.length || area.width <= 0 || area.height <= 0) return null;
  const xs = nodes.map(node => node.x);
  const ys = nodes.map(node => node.y);
  const minX = Math.min(...xs) - horizontalPadding;
  const maxX = Math.max(...xs) + horizontalPadding;
  const minY = Math.min(...ys) - verticalPadding;
  const maxY = Math.max(...ys) + verticalPadding;
  const scale = Math.max(minScale, Math.min(maxScale, area.width / (maxX - minX), area.height / (maxY - minY)));
  return {
    scale,
    x: area.left + area.width / 2 - (minX + maxX) / 2 * scale,
    y: area.top + area.height / 2 - (minY + maxY) / 2 * scale,
  };
}

const overlaps = (a, b) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
const labelBox = (label, y) => {
  const half = label.width / 2, left = label.align === 'start' ? label.x : label.align === 'end' ? label.x - label.width : label.x - half;
  return { left, right: left + label.width, top: y - label.height, bottom: y + label.height * .25 };
};

/**
 * Moves cluster labels off nodes, node captions and earlier labels. Labels try
 * upward first, then downward, in fixed steps; a label that cannot clear keeps
 * its original place rather than jumping far from its group.
 */
export function resolveLabelCollisions(labels, obstacles, { step = 4, maxShift = 64 } = {}) {
  const placed = [...obstacles];
  return labels.map(label => {
    let y = label.y;
    const clear = candidate => !placed.some(box => overlaps(labelBox(label, candidate), box));
    if (!clear(y)) {
      for (let shift = step; shift <= maxShift; shift += step) {
        if (clear(label.y - shift)) { y = label.y - shift; break; }
        if (clear(label.y + shift)) { y = label.y + shift; break; }
      }
    }
    placed.push(labelBox(label, y));
    return { ...label, y };
  });
}

/** Keeps at least `keep` screen pixels of the graph inside the visible area while panning or zooming. */
export function clampCamera(camera, bounds, area, { keep = 80 } = {}) {
  if (!bounds || ![camera.x, camera.y, camera.z].every(Number.isFinite)) return camera;
  const left = camera.x + bounds.minX * camera.z, right = camera.x + bounds.maxX * camera.z;
  const top = camera.y + bounds.minY * camera.z, bottom = camera.y + bounds.maxY * camera.z;
  const keepX = Math.min(keep, (right - left) / 2, (area.right - area.left) / 2);
  const keepY = Math.min(keep, (bottom - top) / 2, (area.bottom - area.top) / 2);
  let x = camera.x, y = camera.y;
  if (right < area.left + keepX) x += area.left + keepX - right;
  else if (left > area.right - keepX) x -= left - (area.right - keepX);
  if (bottom < area.top + keepY) y += area.top + keepY - bottom;
  else if (top > area.bottom - keepY) y -= top - (area.bottom - keepY);
  return { ...camera, x, y };
}

const DIRECTIONS = { ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1] };

/** The nearest node in an arrow key's direction, within a 60-degree cone; null when none. */
export function nextNodeInDirection(nodes, fromId, key) {
  const from = nodes.find(node => node.id === fromId), direction = DIRECTIONS[key];
  if (!from || !direction) return null;
  let best = null, bestScore = Infinity;
  for (const node of nodes) {
    if (node.id === from.id) continue;
    const dx = node.x - from.x, dy = node.y - from.y, distance = Math.hypot(dx, dy);
    if (!distance) continue;
    const along = (dx * direction[0] + dy * direction[1]) / distance;
    if (along < Math.cos(Math.PI / 3)) continue;
    const score = distance * (2 - along);
    if (score < bestScore || (score === bestScore && String(node.id) < String(best.id))) { best = node; bestScore = score; }
  }
  return best ? best.id : null;
}

/** The router's review-summary consistency, as a badge; a legacy contradiction flag reads as a warning. */
export function reviewConsistencyView(run) {
  const record = run?.reviewConsistency;
  if (record && typeof record === 'object' && ['SUMMARY_REPORTS_DEFECT', 'SUMMARY_MAY_REPORT_DEFECT'].includes(record.status)) {
    const block = record.status === 'SUMMARY_REPORTS_DEFECT';
    const rule = typeof record.rule === 'string' && /^[A-Za-z0-9_.:-]{1,64}$/.test(record.rule) ? record.rule : null;
    const evidence = typeof record.evidence === 'string' && record.evidence.trim() ? record.evidence.trim().slice(0, 160) : null;
    return { level: block ? 'block' : 'warn', badge: block ? 'Review defect' : 'Review warning',
      text: block ? 'The reviewer found no structured findings, but its summary states a defect. The route was stopped.'
        : 'The reviewer found no structured findings, but its summary may describe a defect. Recorded for the owner; the route was not stopped.',
      rule, evidence, stage: record.stage === 'macReturn' ? 'Mac return review' : record.stage === 'backend' ? 'Mac edit review' : null };
  }
  if (run?.reviewSummaryContradiction === true) {
    return { level: 'warn', badge: 'Review warning', text: 'Review inconsistency recorded: the summary contradicts the empty findings.', rule: null, evidence: null, stage: null };
  }
  return { level: null, badge: null, text: null, rule: null, evidence: null, stage: null };
}

/** Top-bar PC headless switch: a checked state only from a fresh "on" lease, never while a request is pending. */
export function headlessSwitchView(headless, { macOwner = true, feedFresh = false, pending = false, busy = false } = {}) {
  const known = Boolean(headless) && headless.label !== 'Headless unknown';
  const state = pending ? 'pending' : !known ? 'unknown' : headless.on ? 'on' : 'off';
  const time = state === 'on' ? headless.label.replace(/^Headless on · /, '') : null;
  return {
    state, checked: state === 'on', hidden: !macOwner,
    disabled: !macOwner || !feedFresh || !known || pending || busy,
    short: state === 'pending' ? 'Switching…' : state === 'on' ? time : state === 'off' ? 'Off' : 'Unknown',
    title: state === 'on' ? 'The Windows PC is held as a headless LLM. Click to release it.'
      : state === 'off' ? 'Hold the Windows PC as a headless LLM for 4 hours. Sends one short probe request to the PC.'
        : state === 'pending' ? 'A PC headless request is in progress.' : 'PC headless state is unknown until a fresh worker heartbeat arrives.',
  };
}

const LANE_TARGET = { fast: 'PC fast', deep: 'PC deep' };
const CLIENT_NAMES = { codex: 'Codex', claude: 'Claude', opencode: 'OpenCode', cursor: 'Cursor', grok: 'Grok' };
const capitalize = text => String(text).replace(/^./, c => c.toUpperCase());
// Who sent a feed row, in words: a known client's name, the PC LLM switch probe, or the journaled label.
const who = row => row.probe ? 'the PC LLM switch probe' : CLIENT_NAMES[row.client] || row.client || 'an unknown client';
const rateText = value => Number.isFinite(value) ? `${value >= 20 ? Math.round(value) : value.toFixed(1)} tok/s` : null;
const measuredAgeText = seconds => seconds < 60 ? `${Math.round(seconds)}s ago` : seconds < 3600 ? `${Math.round(seconds / 60)}m ago`
  : seconds < 86400 ? `${Math.round(seconds / 3600)}h ago` : `${Math.round(seconds / 86400)}d ago`;
const JOB_FLAGS = new Set(['hit-token-limit']);
const FAILED_STATE = /error|timeout|fail|reject|invalid/i;

/** The known flags a journaled job carries; anything else is dropped. */
export function jobFlags(row) {
  return Array.isArray(row?.flags) ? [...new Set(row.flags.filter(flag => JOB_FLAGS.has(flag)))] : [];
}

/** Prompt (read) and generation (write) speed as one phrase; a missing or non-positive speed is left out. */
export function speedsText(readPerSecond, writePerSecond) {
  const speed = value => Number.isFinite(value) && value > 0 ? rateText(value) : null;
  const read = speed(readPerSecond), write = speed(writePerSecond);
  return [read ? `reads ${read}` : null, write ? `writes ${write}` : null].filter(Boolean).join(' · ') || null;
}

/** Both speeds of a lane's newest measured success (the job `windowsLaneView` takes its rate from). */
export function laneSpeeds(jobs, laneId) {
  const done = Array.isArray(jobs?.recent) ? jobs.recent.filter(row => row && row.lane === laneId && row.state === 'success'
    && Number.isFinite(row.predictedPerSecond) && row.predictedPerSecond > 0 && Number.isFinite(row.ageSeconds))
    .sort((a, b) => a.ageSeconds - b.ageSeconds)[0] : null;
  return done ? { text: speedsText(done.promptPerSecond, done.predictedPerSecond), ageSeconds: done.ageSeconds,
    limitHit: jobFlags(done).includes('hit-token-limit') } : { text: null, ageSeconds: null, limitHit: false };
}

const percent = value => Number.isInteger(value) && value >= 0 && value <= 100 ? value : null;
const byteCount = value => Number.isSafeInteger(value) && value >= 0 && value <= 2 ** 50 ? value : null;
// Memory amounts are binary gigabytes labelled "GB", as Activity Monitor and the memory guard write them, so the Mac GPU
// tile and the Memory section of one inspector read the same bytes as the same number (27 Sep: they showed 40.5 and 38).
const gigabytes = value => `${(value / 2 ** 30).toFixed(1)} GB`;

/** Fresh-feed Metal ceiling; ioreg statistics additionally need a sample at most 5 s old. */
export function macGpuView(gpu, { feedFresh = false, snapshotAge = 0 } = {}) {
  const extra = Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0);
  const available = Boolean(feedFresh) && Boolean(gpu) && typeof gpu === 'object' && !Array.isArray(gpu) && gpu.complete !== false;
  const ceiling = available ? byteCount(gpu.unifiedMemoryCeilingBytes) : null;
  // Metal is read once by the app shell, independently of ioreg's availability and sample age.
  const ceilingRows = feedFresh ? [['Unified-memory ceiling', ceiling !== null && ceiling >= 2 ** 30
    ? `${gigabytes(ceiling)} · Metal recommendedMaxWorkingSetSize (read by the app shell)` : 'Unknown']] : [];
  const sampled = available && Number.isFinite(gpu.ageSeconds) && gpu.ageSeconds >= 0 && gpu.ageSeconds + extra <= 5;
  if (!sampled) return { known: false, percent: null, chip: null, tile: 'Unknown', rows: ceilingRows };
  const busy = percent(gpu.utilizationPercent), allocated = byteCount(gpu.allocatedBytes), inUse = byteCount(gpu.inUseBytes);
  const model = typeof gpu.model === 'string' && /^[A-Za-z0-9 ._()+-]{1,64}$/.test(gpu.model) ? gpu.model : null;
  const cores = Number.isSafeInteger(gpu.cores) && gpu.cores > 0 && gpu.cores <= 1024 ? gpu.cores : null;
  const renderer = percent(gpu.rendererPercent), tiler = percent(gpu.tilerPercent);
  // The sample is the whole Mac GPU (every app), so the tile says "busy" and "GPU memory", never a model's share.
  return { known: busy !== null, percent: busy, chip: busy !== null ? `GPU ${busy}%` : null,
    tile: [busy !== null ? `${busy}% busy` : null, allocated !== null ? `${gigabytes(allocated)} GPU memory` : null].filter(Boolean).join(' · ') || 'Unknown',
    rows: [['GPU', [model, cores !== null ? `${cores} cores` : null].filter(Boolean).join(' · ') || null],
      ['GPU utilisation', busy !== null ? `${busy}%` : null], ['Renderer · tiler', renderer !== null && tiler !== null ? `${renderer}% · ${tiler}%` : null],
      ['GPU memory allocated', allocated !== null ? gigabytes(allocated) : null], ['GPU memory in use', inUse !== null ? gigabytes(inUse) : null],
      ...ceilingRows] };
}

const CALLER_NAME = /^[^\x00-\x1f\x7f]{1,64}$/;

/** Local processes connected to the Mac model server, names only. null from the server means not checked. */
export function localCallersView(callers, { feedFresh = false, ageSeconds = 0, snapshotAge = 0, source = undefined } = {}) {
  if (source !== undefined) ageSeconds = source?.state === 'live' ? source.ageSeconds : NaN;
  if (!feedFresh || !Number.isFinite(ageSeconds) || ageSeconds < 0 || !Number.isFinite(snapshotAge) || snapshotAge < 0
      || ageSeconds + snapshotAge > 3 || !Array.isArray(callers)) return { checked: false, names: [], count: null, remaining: null, summary: null, text: null };
  const validNames=callers.map(caller=>typeof caller?.name==='string'&&CALLER_NAME.test(caller.name)&&!/[\/\\]/.test(caller.name)&&caller.name.trim()?caller.name.trim():null);
  const names=validNames.slice(0,6).map(name=>name||'unknown process'),count=callers.length,remaining=Math.max(0,count-names.length);
  const unnamedOverflow=validNames.slice(6).filter(name=>name===null).length,namedOverflow=remaining-unnamedOverflow;
  const summary=count?`${names.join(', ')}${namedOverflow?` +${namedOverflow} more`:''}${unnamedOverflow?` · ${unnamedOverflow} unnamed caller${unnamedOverflow===1?'':'s'}`:''}`:'None connected';
  return {checked:true,names,count,remaining,summary,text:count?`Connected to the model server: ${summary}`:'No local process is connected to the model server'};
}

const WORKER_VERSION = /^[0-9A-Za-z._+-]{1,16}$/;
const GPU_NAME = /^[\x20-\x7e]{1,64}$/;
const inRange = (value, low, high) => typeof value === 'number' && Number.isFinite(value) && value >= low && value <= high;
const gib = mib => (mib / 1024).toFixed(1);

/**
 * The PC's GPUs and worker version from the worker heartbeat (worker 1.2, relayed by chami-dispatch and
 * checked again by telemetry). Read only from a fresh feed and a heartbeat at most 60 s old; every row is
 * checked a third time here, and one bad row makes the whole sample unknown. A GPU reading is load on the
 * card, not proof that a job is running.
 */
export function pcGpuView(worker, { feedFresh = false, snapshotAge = 0 } = {}) {
  const extra = Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0);
  const beat = Boolean(feedFresh) && ['advertised', 'degraded', 'stopped', 'unknown'].includes(worker?.state)
    && Number.isFinite(worker?.ageSeconds) && worker.ageSeconds >= 0 && worker.ageSeconds + extra <= 60;
  const version = beat && typeof worker.workerVersion === 'string' && WORKER_VERSION.test(worker.workerVersion) ? worker.workerVersion : null;
  const raw = beat && Array.isArray(worker.gpus) && worker.gpus.length >= 1 && worker.gpus.length <= 4 ? worker.gpus : [];
  const valid = raw.every(g => g && Number.isInteger(g.index) && g.index >= 0 && g.index <= 63 && typeof g.name === 'string'
    && GPU_NAME.test(g.name) && g.name.trim() === g.name && inRange(g.utilizationPercent, 0, 100) && inRange(g.memoryUsedMiB, 0, 1048576)
    && inRange(g.memoryTotalMiB, 1, 1048576) && g.memoryUsedMiB <= g.memoryTotalMiB && inRange(g.temperatureC, 0, 150) && inRange(g.powerW, 0, 2000))
    && new Set(raw.map(g => g.index)).size === raw.length;
  const gpus = valid ? [...raw].sort((a, b) => a.index - b.index) : [];
  const reading = g => `${Math.round(g.utilizationPercent)}% · ${gib(g.memoryUsedMiB)}/${gib(g.memoryTotalMiB)} GB · ${Math.round(g.temperatureC)} °C`;
  const first = gpus[0];
  return { known: Boolean(first), version, chip: first ? `GPU ${Math.round(first.utilizationPercent)}%` : null,
    text: first ? `GPU ${reading(first)}` : null, tile: first ? reading(first) : 'Unknown',
    rows: [['Worker version', version || 'Not reported'],
      ...(gpus.length ? gpus.map(g => [`GPU ${g.index}`, `${g.name} · ${Math.round(g.utilizationPercent)}% busy · ${gib(g.memoryUsedMiB)} of ${gib(g.memoryTotalMiB)} GB · ${Math.round(g.temperatureC)} °C · ${Math.round(g.powerW)} W`])
        : [['PC GPU', beat ? 'Not reported by the worker heartbeat' : 'Unknown (no fresh worker heartbeat)']])] };
}

const REPORT_BUSY = new Set(['generating', 'busy', 'processing']);

/**
 * The PC's own report (snapshot.windowsLive: the paired LAN link or status files in the shared folder), which the PC chip
 * and node lead with: "Reports 2 loaded · idle". Read through exactly the gate of the inspector's PC report rows (a
 * fresh, unpaused feed and a report at most 30 s old, both ages finite and non-negative); unknown otherwise. Only the
 * first 8 models count, as there; a truncated or partly unknown list is presented as a lower bound. Every phrase starts "Reports" (the node drops it after its REPORTED / LINKED word),
 * so it reads as the PC's word, never as the dispatcher's: a report never pulses live. A word outside the known set
 * (activity or loadedState) counts as unknown, and a busy slot outranks an "idle" word.
 * The PC's own bad news is never cut: a "down" or "degraded" health stays in the tiny form ("Reports degraded"), and
 * the node names its subject ("PC REPORTS DOWN"), so after "LINKED VIA LAN" it never reads as the link's state.
 * `health` is the PC's word (ok, degraded or down; anything else is null), for the chip's tone.
 */
export function pcReportView(live, { feedFresh = false, snapshotAge = 0, maxModels = 8, subject = 'PC', now = Date.now() / 1000 } = {}) {
  if (!feedFresh || !live || typeof live !== 'object' || !Array.isArray(live.models) || !Number.isFinite(live.ageSeconds) || live.ageSeconds < 0
    || !Number.isFinite(snapshotAge) || snapshotAge < 0 || !['lan', 'share'].includes(live.via)) return { known: false };
  const ageSeconds = live.ageSeconds + snapshotAge;
  if (ageSeconds > 30) return { known: false };
  const models = live.models.slice(0, Number.isSafeInteger(maxModels) && maxModels > 0 ? maxModels : 8);
  const loaded = models.filter(m => m?.loadedState === 'loaded')
    .map(m => slotCurrent(m, now) ? m : {...m, activity: 'unknown', slotsBusy: null});
  const busy = loaded.filter(m => REPORT_BUSY.has(m.activity) || (Number.isInteger(m.slotsBusy) && m.slotsBusy > 0));
  // A reader that flags its list incomplete (modelsComplete false: rows dropped or cut) gives only a lower bound.
  const partial = (live.modelsComplete !== true && live.loadedListComplete !== true) || live.models.length > models.length || models.some(m => !['loaded', 'inactive'].includes(m?.loadedState));
  const busyPartial = partial || loaded.some(m => !REPORT_BUSY.has(m.activity) && m.activity !== 'idle' && !(Number.isInteger(m.slotsBusy) && m.slotsBusy > 0));
  const activity = busy.length ? `${busyPartial ? 'at least ' : ''}${busy.length} busy` : !partial && loaded.length && loaded.every(m => m.activity === 'idle') ? 'idle' : 'activity unknown';
  const residency = models.some(m => m?.loadedState === 'loaded' || m?.loadedState === 'inactive');
  const health = ['ok', 'degraded', 'down'].includes(live.health) ? live.health : null;
  const detail = !models.length ? ((live.modelsComplete === true || live.loadedListComplete === true) ? 'no model loaded' : 'loaded unknown') : !residency ? 'loaded unknown'
    : partial ? `${loaded.length ? `at least ${loaded.length} loaded` : 'loaded unknown'} · ${activity}` : `${loaded.length} loaded · ${activity}`;
  const state = health === 'down' ? 'down' : health === 'degraded' ? `degraded · ${detail}` : detail;
  const bad = health === 'down' || health === 'degraded';
  return { known: true, via: live.via, ageSeconds, loaded: loaded.length, busy: busyPartial && !busy.length ? null : busy.length, health,
    words: `Reports ${state}`, tiny: bad ? `Reports ${health}` : `Reports ${activity}`, node: `${bad ? `${subject === 'Mac' ? 'MAC' : 'PC'} REPORTS ` : ''}${state.toUpperCase()}` };
}

/**
 * The Mac's own report, as the PC edition leads its Mac chip and node with it: the PC snapshot's fresh AGIW peer row
 * for the Mac (its --publish-status presence in the shared folder; unsigned, so the words stay "Reports"). A legacy
 * mac-status.json row is someone else's summary, not the Mac's own report, and never counts. The same gate and words as
 * pcReportView, except that the whole list the PC reader keeps (32 models) counts: the Mac lists every inventory
 * model and its loaded ones can sit past the eighth. A bad health names the Mac ("MAC REPORTS DOWN"). Only a complete
 * list counts (below); a missing, empty or partly rejected one is not "no model loaded". `name` is the configured Mac's.
 */
export function macReportView(peers, { feedFresh = false, snapshotAge = 0, name = null } = {}) {
  // The report must be the configured Mac's (macPeerView's name, from hosts.json), so it never stands beside another
  // Mac's LAN evidence. Without a configured name there is no safe attribution.
  const rows = feedFresh && Array.isArray(peers) ? peers.slice(0, 16).filter(row =>
    row?.platform === 'macos' && row.source === 'agiw-peers' && row.fresh === true && typeof row.host === 'string') : [];
  const want = typeof name === 'string' && PEER_NAME.test(name) && name.trim() ? name.trim().split('.')[0].toLowerCase() : null;
  const peer = want ? rows.find(row => row.host.split('.')[0].toLowerCase() === want) || null : null;
  // The loaded list can be complete even when the downloaded inventory was not observed.
  // An older reader without either flag, or any gap, leaves the chip on the PC's own LAN view.
  const complete = (peer?.modelsComplete === true || peer?.loadedListComplete === true) && Array.isArray(peer.models)
    && (peer.models.length > 0 || peer.loadedListComplete === true) && peer.models.length <= 32
    && peer.models.every(m => m && ['loaded', 'inactive'].includes(m.loadedState));
  return peer && complete ? pcReportView({ ...peer, via: 'share' }, { feedFresh, snapshotAge, maxModels: 32, subject: 'Mac' }) : { known: false };
}

/* Memory (mem_guard's snapshot.memory, 26-27 Sep). Level ok / watch / tight / critical, or unknown when macOS
 * pressure and availability are unreadable. Read only from a fresh feed, and every field is checked again here: a
 * level outside the set reads unknown, a bad number is left out, a bad consumer or suggestion row is dropped. The
 * consumers are grouped processes with approximate resident sizes (shared pages counted once per process), and the
 * guard measures them only when memory is not ok. The local LLM server's row also carries its loaded models' count and
 * LM Studio inventory file sizes (not measured memory); an older guard's row carried the Mac-wide GPU allocation
 * instead, which is every app's and is labelled so. Suggestions are text only: the guard never quits an app or
 * unloads a model. Sizes use the guard's own binary gigabytes, so they match its reasons and suggestions. */
export const MEMORY_RANK = Object.freeze({ ok: 0, watch: 1, tight: 2, critical: 3 });
const MEMORY_LABEL = { ok: 'OK', watch: 'Watch', tight: 'Tight', critical: 'Critical', unknown: 'Unknown' };
const MEMORY_TEXT = /^[^\x00-\x1f\x7f]{1,240}$/;
const GIB = 2 ** 30, MIB = 2 ** 20;
const memoryBytes = value => Number.isSafeInteger(value) && value >= 0 && value <= 2 ** 52 ? value : null;
/** A count of loaded models (mem_guard's loadedModelCount): an integer from 0 to 256, else null. */
const modelCount = value => Number.isSafeInteger(value) && value >= 0 && value <= 256 ? value : null;
const memoryText = value => typeof value === 'string' && MEMORY_TEXT.test(value) ? value.replaceAll('`', '').trim() || null : null;
/** A closed reading: only one of the four level strings counts (an array, an inherited key or any other value does not). */
const isMemoryLevel = value => typeof value === 'string' && Object.hasOwn(MEMORY_RANK, value);
const isAlertLevel = value => value === 'tight' || value === 'critical';

/** A byte count as an approximate size ("12 GB", "3.4 GB", "512 MB", "under 1 MB"); null when it is not a sane count. */
export function memorySize(bytes) {
  if (memoryBytes(bytes) === null) return null;
  const gib = bytes / GIB;
  return gib >= 10 ? `${Math.round(gib)} GB` : gib >= 1 ? `${gib.toFixed(1)} GB` : bytes < MIB ? 'under 1 MB' : `${Math.round(bytes / MIB)} MB`;
}
/** A measured amount, one decimal ("37.7 GB", "512 MB"): the Memory rows and tile, which sit beside the GPU tile's figure. */
const memoryAmount = bytes => bytes >= GIB ? gigabytes(bytes) : memorySize(bytes);
/** "about 3.2 GB", or "under 1 MB" (never "about under 1 MB"). */
const approximately = bytes => { const size = memorySize(bytes); return size.startsWith('under') ? size : `about ${size}`; };
// The guard (mem_guard.decorate_consumers) emits its users as a short list (named groups plus the top three others),
// sorted by its own weight. Only a bounded prefix is sorted again here, by the view's weight; past it the producer's
// order is trusted.
const CONSUMER_PREFIX = 256;

export function memoryView(memory, { feedFresh = false, host = 'mac', snapshotAge = 0 } = {}) {
  const block = feedFresh && memory && typeof memory === 'object' && !Array.isArray(memory)
    && memory.complete !== false && (memory.ageSeconds === undefined
      || Number.isFinite(memory.ageSeconds) && memory.ageSeconds >= 0 && Number.isFinite(snapshotAge) && snapshotAge >= 0 && memory.ageSeconds + snapshotAge <= 3) ? memory : null;
  const level = block && isMemoryLevel(block.level) ? block.level : 'unknown';
  const known = level !== 'unknown';
  const available = known && typeof block.availablePercent === 'number' && Number.isFinite(block.availablePercent)
    && block.availablePercent >= 0 && block.availablePercent <= 100 ? block.availablePercent : null;
  const swap = known ? memoryBytes(block.swapUsedBytes) : null, compressed = known ? memoryBytes(block.compressedBytes) : null;
  const gpu = known ? memoryBytes(block.gpuAllocBytes) : null;
  // Ranked by the larger of a user's resident memory and its loaded models' file sizes (the local LLM server). An older
  // guard's row may carry the Mac-wide GPU allocation; that figure is every app's, so it never ranks one user (it would
  // put a server using under 1 GB above 33 GB of simulators). It is shown only as the Mac's figure beside the row.
  const weight = row => Math.max(row.residentBytes, row.loadedModelBytes || 0);
  const absent = value => value === undefined || value === null;
  const consumers = (known && Array.isArray(block.consumers) ? block.consumers.slice(0, CONSUMER_PREFIX) : [])
    .filter(row => row && typeof row === 'object' && memoryText(row.label) && memoryBytes(row.residentBytes) !== null
      && Number.isSafeInteger(row.processCount) && row.processCount >= 0 && row.processCount <= 1e6
      && (absent(row.gpuAllocBytes) || memoryBytes(row.gpuAllocBytes) !== null)
      && (absent(row.loadedModelBytes) || memoryBytes(row.loadedModelBytes) !== null)
      && (absent(row.loadedModelCount) || modelCount(row.loadedModelCount) !== null))
    .map(row => {
      const loadedModelCount = modelCount(row.loadedModelCount);
      // A model size counts only beside a count of loaded models that says what it is the size of.
      return { label: memoryText(row.label).slice(0, 80), residentBytes: row.residentBytes, processCount: row.processCount,
        gpuAllocBytes: memoryBytes(row.gpuAllocBytes), loadedModelCount,
        loadedModelBytes: loadedModelCount ? memoryBytes(row.loadedModelBytes) : null };
    })
    .sort((a, b) => weight(b) - weight(a)).slice(0, 3)
    .map(row => {
      const n = row.loadedModelCount || 0, models = `${n} loaded model${n === 1 ? '' : 's'}`;
      // The banner states the figure the ranking used. The loaded models' file sizes lead when they are the larger
      // figure; they are inventory sizes, never measured memory, and the claim says so. The GPU allocation (an older
      // guard's row) is the whole Mac's, every app's, so it is never credited to this user.
      const modelLed = n > 0 && row.loadedModelBytes !== null && row.loadedModelBytes > row.residentBytes;
      const gpuLed = row.gpuAllocBytes !== null && row.gpuAllocBytes > row.residentBytes;
      const uses = `uses ${approximately(row.residentBytes)}`;
      const claim = modelLed ? `holds ${approximately(row.loadedModelBytes)} in ${models} (file size)`
        : n > 0 && row.loadedModelBytes === null ? `${uses} · loaded model size unknown`
          : gpuLed ? `${uses} · Mac GPU allocation ${approximately(row.gpuAllocBytes)} (all apps)` : uses;
      return { ...row, weightBytes: weight(row), modelLed, gpuLed, size: approximately(row.residentBytes), claim,
        text: [approximately(row.residentBytes), `${row.processCount} process${row.processCount === 1 ? '' : 'es'}`,
          n > 0 ? (row.loadedModelBytes !== null ? `${models} ${approximately(row.loadedModelBytes)} (file size)` : `${models}, size unknown`) : null,
          row.gpuAllocBytes ? `Mac GPU allocation ${approximately(row.gpuAllocBytes)} (all apps)` : null].filter(Boolean).join(' · ') };
    });
  const suggestions = (known && Array.isArray(block.suggestions) ? block.suggestions.slice(0, 16) : []).map(memoryText).filter(Boolean).slice(0, 3);
  const reasons = (known && Array.isArray(block.reasons) ? block.reasons.slice(0, 16) : []).map(memoryText).filter(Boolean).slice(0, 4);
  const paused = known && Array.isArray(block.paused) ? Math.min(block.paused.length, 256) : 0;
  const alert = isAlertLevel(level);
  const percent = available === null ? null : `${Math.round(available)}% available`;
  return { known, consumersKnown: known && block.consumersKnown !== false, level, label: MEMORY_LABEL[level], alert, word: alert ? `Memory ${level}` : null, available, swap, compressed, gpu,
    consumers, suggestions, reasons, paused,
    tile: known ? [MEMORY_LABEL[level], percent, swap === null ? null : swap === 0 ? 'no swap' : `swap ${memoryAmount(swap)}`].filter(Boolean).join(' · ') : 'Unknown',
    rows: known ? [['Level', [MEMORY_LABEL[level], ...reasons].join(' · ')], ['Available', percent], ['Swap used', swap === null ? null : memoryAmount(swap)],
      ['Compressed', compressed === null ? null : memoryAmount(compressed)], ['GPU allocation (all apps)', gpu === null ? null : memoryAmount(gpu)],
      ...(paused ? [['Paused jobs', `${paused} paused by the memory guard`]] : [])]
      : [['Level', block ? `Unknown: ${host === 'windows' ? 'Windows memory status' : 'macOS memory pressure'} is unreadable` : 'Unknown (no fresh sample)']] };
}

/* The guard classifies each once-a-second sample against fixed thresholds with no hysteresis, so a Mac sitting on a
 * threshold flaps (tight, watch, tight...). The banner's dismissal and its announcer each hold a level instead, as
 * { level, below, at } (below: when the level first fell under the held one; at: the last fresh sample's time, seconds):
 *  - a worse level releases the hold (the banner comes back and is announced);
 *  - ok releases it too (a later tight is a new episode);
 *  - a lower level lowers the hold only after MEMORY_EASE_SECONDS of consecutive fresh samples under it; a gap in the
 *    samples longer than MEMORY_SAMPLE_GAP_SECONDS (a stale feed, a paused view) restarts that clock;
 *  - an unknown level, a stale sample or a bad time changes nothing. */
export const MEMORY_EASE_SECONDS = 60, MEMORY_SAMPLE_GAP_SECONDS = 5;
const validHold = held => Boolean(held) && typeof held === 'object' && isAlertLevel(held.level) && Number.isFinite(held.at)
  && (held.below === null || Number.isFinite(held.below));

/** A new hold at a tight or critical level (dismissing the banner, or announcing it); null for any other level. */
export function memoryHoldAt(level, at) {
  return isAlertLevel(level) && Number.isFinite(at) ? { level, below: null, at } : null;
}

/** The next hold after one fresh sample at `level`, taken at `at` seconds (see above). */
export function memoryHold(held, level, at) {
  const kept = validHold(held) ? held : null;
  if (!isMemoryLevel(level) || !Number.isFinite(at)) return kept;
  if (kept === null || level === 'ok' || MEMORY_RANK[level] > MEMORY_RANK[kept.level]) return null;
  if (level === kept.level) return { level: kept.level, below: null, at };
  const since = kept.below !== null && at >= kept.at && at - kept.at <= MEMORY_SAMPLE_GAP_SECONDS ? kept.below : at;
  if (at - since >= MEMORY_EASE_SECONDS) return memoryHoldAt(level, at);
  return { level: kept.level, below: since, at };
}

/** Banner dismissal: the level the viewer dismissed, held as above. */
export const memoryDismissal = (dismissed, level, at) => memoryHold(dismissed, level, at);

/**
 * The polite announcer: it speaks when the banner appears after ok (or after a hold eased away) and when the level rises
 * in rank; a flap back to a level already announced, or a stale spell, says nothing again. Returns the next hold and
 * whether to speak.
 */
export function memoryAnnouncement(announced, view, { at, shown = false } = {}) {
  const kept = validHold(announced) ? announced : null;
  if (!view?.known) return { announced: kept, speak: false };
  const next = memoryHold(kept, view.level, at);
  if (shown && next === null && view.alert) return { announced: memoryHoldAt(view.level, at), speak: true };
  return { announced: next, speak: false };
}

// The banner keeps a user's label short so the level, the size and the suggestion stay in view; the Memory section
// keeps the full label (up to 80 characters).
const BANNER_LABEL = 32;
const bannerLabel = label => label.length > BANNER_LABEL ? `${label.slice(0, BANNER_LABEL - 1)}…` : label;
// The guard tags a tip that would take a model from the Nisi edit pair, or unload one while a route runs, with a caveat
// at its end ("… from the monitor (Nisi reviewer: Mac edit routes stop until it is reloaded)"). The banner is clipped at
// its end, so there the caveat leads ("Try (Nisi reviewer: …): Unload idle model …"): wherever the banner is cut, the
// action is never visible without its caveat. The Memory section lists the tips as the guard wrote them.
const NISI_CAVEAT = /^(.+) \(((?:Nisi (?:author|reviewer|pair)|a Nisi route is running): [^()]+)\)$/;
const tryText = suggestion => {
  const tagged = NISI_CAVEAT.exec(suggestion);
  return tagged ? `Try (${tagged[2]}): ${tagged[1]}` : `Try: ${suggestion}`;
};

/**
 * The slim map banner: only for tight (amber) or critical (red, with "!") memory that has not been dismissed at this
 * level. It names the largest consumer with the figure the ranking used, and the first suggestion; the words always
 * say the level, so colour is never the only signal. Unknown, ok and watch show nothing.
 */
export function memoryBannerView(view, { dismissed = null } = {}) {
  const level = isMemoryLevel(view?.level) ? view.level : 'unknown';
  const held = validHold(dismissed) ? dismissed.level : null;
  if (!view?.alert || !isAlertLevel(level) || (held !== null && MEMORY_RANK[level] <= MEMORY_RANK[held])) return { show: false, level };
  const top = view.consumers[0], suggestion = view.suggestions[0], tip = suggestion ? tryText(suggestion) : null;
  const detail = [top ? `${bannerLabel(top.label)} ${top.claim}` : view.reasons[0] || null, tip].filter(Boolean);
  const full = [top ? `${top.label} ${top.claim}` : view.reasons[0] || null, tip].filter(Boolean);
  return { show: true, level, mark: level === 'critical' ? '!' : null, title: view.word,
    text: detail.join(' · ') || 'Close apps you are not using.', full: full.join(' · ') || 'Close apps you are not using.',
    announce: `${view.word}.${top ? ` ${top.label} ${top.claim}.` : ''}${tip ? ` ${tip}.` : ''}` };
}

/**
 * Routes newest first, whatever order the observer sent them in (an older observer listed saved
 * receipts before router archives, so a weeks-old receipt opened as the default trace). Rows the
 * router lists as running or queued lead; then the router's other current-checkpoint rows (unresolved,
 * stale, unreadable or changing records, which the observer also lists first) in the observer's order;
 * then the history by ascending recorded age, and a row whose age is unknown goes last. Stable (equal
 * ages keep their order); returns a new array.
 */
const currentCheckpoint = run => run?.source === 'router-active' || (typeof run?.traceKey === 'string' && run.traceKey.startsWith('router-active:'));
export function newestRunsFirst(runs) {
  if (!Array.isArray(runs)) return [];
  const rank = run => run?.activity === 'running' || run?.activity === 'queued' ? 0 : currentCheckpoint(run) ? 1
    : Number.isFinite(run?.ageSeconds) ? 2 : 3;
  return runs.map((run, index) => ({ run, index, rank: rank(run) })).sort((a, b) => a.rank - b.rank
    || (a.rank === 2 ? a.run.ageSeconds - b.run.ageSeconds : 0) || a.index - b.index).map(entry => entry.run);
}

/**
 * Current running/queued work first, then history by age: Windows lane jobs from
 * the dispatcher journal and shared-router runs. Unknown duration cannot hide live work.
 * On a stale or paused feed an open job is only 'in-flight-stale': in flight at the last sample.
 * Route liveness has its own reader clock; losing it must not age healthy PC jobs.
 */
export function activityFeed(jobs, runs, { limit = 8, feedFresh = true, routesFresh = feedFresh } = {}) {
  const rows = [];
  const pcRows = [...(jobs?.liveSourceAvailable === false ? [] : Array.isArray(jobs?.inFlight) ? jobs.inFlight.map(row => [row, true]) : []),
    ...(Array.isArray(jobs?.recent) ? jobs.recent.map(row => [row, false]) : [])];
  for (const [row, open] of pcRows) {
    if (!row || !Number.isFinite(row.ageSeconds)) continue;
    const client = typeof row.client === 'string' && CLIENT_LABEL.test(row.client) ? row.client.toLowerCase() : null;
    // Only the in-flight list is running; a settled row keeps its recorded state (e.g. an invalid result).
    const state = open ? (jobs?.complete === false || (feedFresh && jobs?.observationCurrent === false) ? 'unknown' : feedFresh && jobs?.currentEvidence !== false ? 'in-flight' : 'in-flight-stale')
      : typeof row.state === 'string' && /^[a-z-]{1,24}$/.test(row.state) ? row.state : 'unknown';
    rows.push({ key: `job:${row.id}`, kind: 'pc-job', client, probe: client === 'pc-llm-probe',
      target: LANE_TARGET[row.lane] || 'Windows PC', lane: LANE_TARGET[row.lane] ? row.lane : null, state,
      rate: state === 'success' ? rateText(row.predictedPerSecond) : null,
      speeds: state === 'success' ? speedsText(row.promptPerSecond, row.predictedPerSecond) : null,
      limitHit: !open && jobFlags(row).includes('hit-token-limit'), cancelRequested: open && row.cancelRequested === true,
      elapsed: Number.isFinite(row.elapsedSeconds) ? row.elapsedSeconds : null, ageSeconds: row.ageSeconds });
  }
  for (const run of Array.isArray(runs) ? runs : []) {
    if (!run || typeof run.runId !== 'string'
      || !Number.isFinite(run.ageSeconds) && !['running', 'queued'].includes(run.activity)) continue;
    const client = typeof run.client === 'string' && CLIENT_LABEL.test(run.client) ? run.client.toLowerCase() : null;
    const review = reviewConsistencyView(run);
    const target = run.host === 'windows' ? 'Nisi Inference → PC' : run.host === 'mac' ? 'Nisi Inference → Mac' : 'Nisi Inference route';
    // A route the router lists as live (its run lock held, verified in the same sample) runs now, like
    // an in-flight PC job; a queued one waits for a lane. Everything else keeps its recorded status.
    const state = run.activity === 'running' ? (feedFresh && routesFresh ? 'in-flight' : 'in-flight-stale')
      : run.activity === 'queued' ? (feedFresh && routesFresh ? 'queued' : 'queued-stale') : typeof run.status === 'string' ? run.status : 'unknown';
    rows.push({ key: `run:${run.source || 'route'}:${run.runId}`, kind: 'route', client, probe: false, target,
      lane: null, state, rate: null, speeds: null, limitHit: false,
      elapsed: null, ageSeconds: run.ageSeconds, runId: run.runId, review: review.level });
  }
  const seen = new Set();
  const activeRank = row => ['in-flight', 'queued', 'in-flight-stale', 'queued-stale'].includes(row.state) ? 0 : 1;
  const unique = rows.sort((a, b) => activeRank(a) - activeRank(b)
    || (Number.isFinite(a.ageSeconds) ? a.ageSeconds : Infinity) - (Number.isFinite(b.ageSeconds) ? b.ageSeconds : Infinity)).filter(row => !seen.has(row.key) && seen.add(row.key));
  const visible = unique.slice(0, limit);
  Object.defineProperty(visible, 'truncated', {value: unique.length > visible.length || jobs?.inFlightTruncated === true || jobs?.recentTruncated === true});
  return visible;
}

/**
 * Four glanceable vitals for the status strip; every value is from the snapshot or marked unknown.
 * `activityLive` (fresh and not paused) is the only thing that lets the activity chip say "running".
 */
/** How a queued primary route reads: "queued for a lane" only when its note says it waits for a known lane;
 * a run in admission reads "being admitted"; anything else is just "queued" (never a guessed lane). */
export function routeQueuedWords(pipeline) {
  const lane = pipeline?.queuePhase === 'waiting'
    && ['mac-pair', 'pc-route', 'pc-lane-deep', 'pc-lane-fast'].includes(pipeline?.queueResource);
  return lane ? 'queued for a lane' : pipeline?.queuePhase === 'admitting' ? 'being admitted' : 'queued';
}

/** The Route chip's review window: only routes recorded this recently count toward its review words and tone. */
export const ROUTE_REVIEW_WINDOW_SECONDS = 86400;

/** Machine evidence leads the headline; transport loss never turns yesterday's idle count into today's zero. */
/** Registry rows have a bounded lane inventory, not a complete machine model inventory. */
export function registryMachineRows(snapshot) {
  return Array.isArray(snapshot?.machines) ? snapshot.machines.filter(row => row && row.observationSource === 'registry') : [];
}

/** Keep repository model IDs intact; only filesystem identities lose their directory in visible text. */
export function registryModelName(value) {
  const title = typeof value === 'string' && value.trim() ? value : '';
  const path = /^(?:[A-Za-z]:[\\/]|[\\/]|~[\\/])/.test(title) || /[\\/].*\.(?:gguf|bin|safetensors)$/i.test(title);
  return {label: title ? path ? title.split(/[\\/]/).filter(Boolean).pop() || title : title : 'Unknown', title};
}

export function registryMachineView(row, {fresh = true, snapshotAge = 0, now = Date.now() / 1000} = {}) {
  const lanes = (Array.isArray(row?.lanes) ? row.lanes : []).filter(lane => lane && typeof lane === 'object').map(lane => {
    const interval = lane.probeIntervalSeconds ?? row.probeIntervalSeconds;
    const limit = lane.freshForSeconds ?? row.freshForSeconds ?? (Number.isFinite(interval) ? interval * 2 : 6);
    const elapsed = Number.isFinite(snapshotAge) && snapshotAge >= -1 ? Math.max(0, snapshotAge) : NaN;
    const age = Number.isFinite(lane.ageSeconds) && lane.ageSeconds >= 0 ? lane.ageSeconds + elapsed : NaN;
    const stamp = typeof lane.observedAt === 'string' ? Date.parse(lane.observedAt) / 1000 : NaN;
    const clockAge = Number.isFinite(stamp) ? now - stamp : age;
    const current = fresh && Number.isFinite(age) && Number.isFinite(clockAge) && clockAge >= -1
      && Number.isFinite(limit) && limit > 0 && age <= Math.min(limit, 120) && clockAge <= Math.min(limit, 120);
    const health = current && lane.health === 'ok' ? 'ok' : current && lane.health === 'degraded' ? 'degraded' : 'unknown';
    return {...lane, label: typeof lane.label === 'string' ? lane.label : 'Lane', health,
      ageSeconds: Number.isFinite(age) ? age : null,
      reason: !current ? lane.reason || 'observation_stale' : health === 'ok' ? null : lane.reason || 'not_observed'};
  });
  const up = lanes.filter(lane => lane.health === 'ok').length, total = lanes.length;
  const degraded = lanes.filter(lane => lane.health === 'degraded').length;
  const health = total > 0 && up === total ? 'ok' : up > 0 || degraded > 0 ? 'degraded' : 'unknown';
  const word = health === 'ok' ? 'UP' : health === 'degraded' ? 'DEGRADED' : 'UNKNOWN';
  const detail = health === 'ok' ? `${up} lane${up === 1 ? '' : 's'} up` : degraded
    ? [up && `${up} up`, `${degraded} lane${degraded === 1 ? '' : 's'} degraded`, total > up + degraded && `${total - up - degraded} unknown`].filter(Boolean).join(' · ')
    : up ? `${up}/${total} lanes up · others unknown` : `${total} lane${total === 1 ? '' : 's'} · unknown`;
  return {label: typeof row?.label === 'string' ? row.label : 'Machine', word, glyph: health === 'ok' ? '●' : health === 'degraded' ? '◐' : '?',
    health, lanes, up, total, detail, tone: health === 'ok' ? 'ok' : health === 'degraded' ? 'warn' : 'muted'};
}

/** A compact machine overview: each lane sits below its own machine, with a dedicated caption band. */
export function registryMapLayout(machines) {
  const columns = Math.min(3, Math.max(1, machines.length));
  const rowHeights = [];
  machines.forEach((machine, index) => {
    const row = Math.floor(index / columns), count = Array.isArray(machine.lanes) ? machine.lanes.length : 0;
    rowHeights[row] = Math.max(rowHeights[row] || 0, 76 + Math.max(1, count) * 52);
  });
  return machines.map((machine, index) => {
    const column = index % columns, row = Math.floor(index / columns), top = rowHeights.slice(0, row).reduce((sum, height) => sum + height + 26, 0);
    const x = 26 + column * 214, y = top + 12;
    return {machine, x, y, lanes: (machine.lanes || []).map((lane, laneIndex) => ({lane, x: x + 8, y: y + 64 + laneIndex * 52}))};
  });
}

export function machineStatusView(machine, {snapshotAge = 0, fresh = true, now = Date.now() / 1000} = {}) {
  if (machine?.observationSource === 'registry') {
    const view = registryMachineView(machine, {fresh, snapshotAge, now}), detail = `${view.glyph} ${view.detail}`;
    return {tone: view.tone, detail, short: detail, tiny: detail};
  }
  const thresholds = {mac: 3, windows: 30, linux: 30};
  // The PC's own rows call the Mac 'macos'; the shared rows call it 'mac'.
  const platform = machine?.platform === 'macos' ? 'mac' : machine?.platform;
  const platformLimit = Object.prototype.hasOwnProperty.call(thresholds, platform) ? thresholds[platform] : undefined;
  // The row says how long its own report stays fresh (3 s for a machine's own row, 30 s for a peer's report). That
  // window is used when it is a sensible number; it is clamped, because a row must not be able to keep itself current.
  const claimed = machine?.freshForSeconds;
  const limit = Number.isFinite(platformLimit) && typeof claimed === 'number' && Number.isFinite(claimed) && claimed >= 1
    ? Math.min(claimed, 60) : platformLimit;
  const stamp = machine?.observedAt;
  const observed = typeof stamp === 'string'
    && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/.test(stamp)
    ? Date.parse(stamp) / 1000 : NaN;
  const age = stamp == null ? machine?.ageSeconds + Math.max(0, snapshotAge) : now - observed;
  const current = fresh && Number.isFinite(snapshotAge) && snapshotAge >= -2
    && Number.isFinite(machine?.ageSeconds) && machine.ageSeconds >= 0
    && Number.isFinite(age) && age >= -2 && Number.isFinite(limit) && age <= limit;
  const trusted = ['local', 'authenticated', 'share-reported'].includes(machine?.trust);
  const reasons = ['not_observed', 'unavailable', 'timeout', 'refused', 'non_json', 'oversize', 'schema_invalid',
    'stale', 'clock_skew', 'host_key_mismatch', 'share_unmounted', 'asleep', 'untrusted', 'unverified',
    'not_connected', 'not_configured', 'identity_mismatch', 'read_error'];
  const reason = reasons.includes(machine?.reasonCode) ? machine.reasonCode.replaceAll('_', ' ') : 'not observed';
  if (!current || !trusted || !['up', 'down'].includes(machine?.state)) {
    // Say which condition failed: a report nobody vouches for (relayed, legacy-share, unverified) is not an old one.
    const why = machine?.state === 'unknown' ? reason : !trusted ? 'report not verified' : 'observation stale';
    const detail = `? Unknown · ${why}`;
    return {tone: 'muted', detail, short: '? Unknown', tiny: '? Unknown'};
  }
  if (machine.state === 'down') return {tone: 'warn', detail: '■ Down · reported not serving', short: '■ Down', tiny: '■ Down'};
  // A machine that is up but reports itself degraded is not plainly Up: the chip says so before any count.
  const degraded = machine.reasonCode !== undefined && machine.reasonCode !== null ? machine.reasonCode === 'reported_degraded' : machine.reason === 'partly-serving';
  if (degraded) return {tone: 'warn', detail: '◐ Degraded · reported degraded', short: '◐ Degraded', tiny: '◐ Degraded'};
  const count = value => Number.isSafeInteger(value) && value >= 0;
  const complete = machine.modelsComplete === true;
  const loaded = complete && count(machine.loadedCount) ? `${machine.loadedCount} loaded` : 'loaded unknown';
  const busy = complete && slotCurrent(machine, now) && count(machine.busyCount) ? `${machine.busyCount} busy` : 'activity unknown';
  const handsOff = machine.handsOff === true ? ' · hands off' : '';
  // Keep the caution ahead of optional counts when narrow chips step down through their forms.
  return {tone: 'ok', detail: `● Up · ${loaded} · ${busy}${handsOff}`,
    short: `● Up${handsOff} · ${busy}`, tiny: `● Up${handsOff}`};
}

/**
 * The Route chip's review counts over the window, from the snapshot's whole route list (never the Activity feed,
 * whose 12 rows PC jobs share). `complete` only when the observer's `historyBound` says no route recorded within the
 * window can be missing from the list (nothing was cut, or only routes older than the window); otherwise, and for an
 * observer that sends no bound, the counts are lower bounds. Rows without a finite age are never counted.
 */
export function routeReviewCounts(runs, bound, windowSeconds = ROUTE_REVIEW_WINDOW_SECONDS) {
  const seen = new Set();
  let defects = 0, warnings = 0;
  for (const run of Array.isArray(runs) ? runs : []) {
    if (!run || typeof run.runId !== 'string' || !Number.isFinite(run.ageSeconds) || run.ageSeconds > windowSeconds) continue;
    const key = `${run.source || 'route'}:${run.runId}`;   // the Activity feed's row key: one count per listed row
    if (seen.has(key)) continue;
    seen.add(key);
    const level = reviewConsistencyView(run).level;
    if (level === 'block') defects += 1;
    else if (level === 'warn') warnings += 1;
  }
  const missing = bound?.missingFromAgeSeconds;
  const complete = bound?.truncated === false
    || (bound?.truncated === true && (missing === null || (Number.isFinite(missing) && missing > windowSeconds)));
  return { defects, warnings, complete };
}

export function vitalsView({fresh = false, pcFresh = fresh, models = [], activityKnown = false, loadedKnown = false, lanes = null, worker = null,
  jobs = null, pipeline = null, nisi = null, feed = [], gpu = null, pcGpu = null, memory = null, activityLive = fresh, activityAvailable = jobs ? jobs.feedAvailable !== false : true, routeReviews = null, pcReport = null,
  loadedCount = undefined, busyCount = undefined } = {}) {
  const knownNow = activityKnown && activityLive && loadedKnown;
  const activeModels = fresh && knownNow ? models.filter(m => m.representedByInstances !== true && m.loaded === true && ACTIVE_STATES.has(m.state)) : [];
  const active = knownNow && Number.isSafeInteger(busyCount) && busyCount >= 0 ? busyCount : activeModels.length;
  const loaded = Number.isSafeInteger(loadedCount) && loadedCount >= 0 ? loadedCount : models.filter(m => m.representedByInstances !== true && m.loaded === true).length;
  const activityLabel = active ? `${active} ${activeModels.length === active && activeModels.every(m => m.state === 'generating') ? 'generating' : activeModels.length === active && activeModels.every(m => m.state === 'busy') ? 'busy' : 'working'}` : null;
  const mac = !fresh ? { tone: 'muted', detail: 'Signal stale' }
    : active ? { tone: 'live', detail: activityLabel }
      : { tone: knownNow ? 'ok' : 'muted', detail: `${loadedKnown ? `${loaded} loaded` : 'Loaded unknown'} · ${knownNow ? 'idle' : 'activity unknown'}` };
  // A fresh GPU sample joins the Mac chip after what the models are doing ("1 loaded · idle · GPU 46%"), so a
  // whole-GPU figure never reads as a model at work. The short chip keeps the state and the GPU ("Idle · GPU 46%").
  if (fresh && gpu?.known) {
    mac.short = `${activityLabel || (knownNow ? 'Idle' : 'Activity unknown')} · ${gpu.chip}`;
    mac.detail = `${mac.detail} · ${gpu.chip}`;
  }
  // Tight or critical memory (memoryView) adds its word: last in the long form, first in the short and tiny ones so an
  // ellipsis never cuts it. The chip turns warn unless a model is working; the word, not the colour, says why.
  const memoryWord = fresh && memory?.alert && typeof memory.word === 'string' ? memory.word : null;
  if (memoryWord) {
    if (mac.tone !== 'live') mac.tone = 'warn';
    mac.short = `${memoryWord} · ${activityLabel || (knownNow ? 'Idle' : 'Activity unknown')}${gpu?.known ? ` · ${gpu.chip}` : ''}`;
    mac.detail = `${mac.detail} · ${memoryWord}`;
  }
  const laneUp = lanes?.visible ? lanes.lanes.filter(lane => lane.up === true) : [];
  const laneUnknown = lanes?.visible ? lanes.lanes.filter(lane => typeof lane.up !== 'boolean').length : 0;
  const fast = lanes?.visible ? lanes.lanes.find(lane => lane.id === 'fast') : null;
  // The PC's own fresh report (pcReportView) leads the chip: "Reports 2 loaded · idle · Headless off", so a narrow
  // chip no longer reads "PC · Headless off" as "the PC is off". It never raises the tone (only a dispatcher job is
  // live), but its own bad news lowers an OK chip: a report of "down" or "degraded" turns 'ok' to 'warn'.
  const report = fresh && pcReport?.known === true && typeof pcReport.words === 'string' && typeof pcReport.tiny === 'string' ? pcReport : null;
  const reportBad = report?.health === 'down' || report?.health === 'degraded';
  // Like the Activity chip, only a live (fresh, unpaused) view pulses for a running job.
  const pcTone = !fresh || !pcFresh ? 'muted' : jobs?.running && activityLive ? 'live' : ['degraded', 'stopped'].includes(worker?.state) ? 'warn'
    : worker?.state === 'advertised' ? 'ok' : 'muted';
  const pcState = pcTone === 'ok' && reportBad ? 'warn' : pcTone;
  const pcDetail = !fresh ? 'Signal stale' : !pcFresh ? ['Worker heartbeat stale or unknown', report?.words].filter(Boolean).join(' · ')
    : worker?.state === 'degraded' ? ['Worker degraded · no lane answers', report?.words].filter(Boolean).join(' · ')
    : worker?.state === 'stopped' ? ['Worker stopped', report?.words].filter(Boolean).join(' · ')
      : [report?.words, lanes?.headless?.on ? `Headless ${lanes.headless.label.replace(/^Headless on · /, '').replace(/ left$/, '')}` : lanes?.headless?.label === 'Headless off' ? 'Headless off' : 'Headless unknown',
        lanes?.visible ? laneUnknown ? `${laneUnknown} lane${laneUnknown === 1 ? '' : 's'} unknown` : `${laneUp.length}/${lanes.lanes.length} lanes` : null,
        fast && Number.isFinite(fast.rate) && Number.isFinite(fast.rateAgeSeconds) ? `fast last ${rateText(fast.rate)} · ${measuredAgeText(fast.rateAgeSeconds)}` : null, pcGpu?.known ? pcGpu.text : null].filter(Boolean).join(' · ');
  // A 'block' review stopped its route (a defect); a 'warn' was only recorded for the owner. The chip says what
  // holds now, so it counts only routes recorded in the last 24 h (routeReviewCounts over the whole route list, not
  // the shared feed); older flagged routes keep their badges and ages wherever they are listed. When the observer
  // may have left a route of the window out of its bounded list, the counts read 'at least'. No counts, no words.
  const count = value => Number.isSafeInteger(value) && value >= 0 ? value : 0;
  const reviewDefects = count(routeReviews?.defects), reviewWarnings = count(routeReviews?.warnings);
  const atLeast = routeReviews?.complete === true ? '' : 'at least ';
  // Several routed tasks may run at once (router concurrency): the chip counts them.
  const runningRoutes = Array.isArray(pipeline?.pipelines) ? pipeline.pipelines.filter(p => p && p.live === true && p.status === 'running').length : 0;
  const route = !fresh ? { tone: 'muted', detail: 'Route age unknown' }
    : pipeline?.status === 'installing' ? { tone: 'warn', detail: 'Router install in progress' }
    : pipeline?.status === 'running' && runningRoutes > 1 ? { tone: 'live', detail: `${pipeline.pipelinesComplete === false ? 'At least ' : ''}${runningRoutes} routes running` }
    : pipeline?.status === 'running' ? { tone: 'live', detail: `Running · ${String(pipeline.stage || 'stage unknown').replaceAll('_', ' ')}` }
      : pipeline?.status === 'queued' ? { tone: 'live', detail: routeQueuedWords(pipeline).replace(/^./, s => s.toUpperCase()) }
      // Windows route queue: a claim file says a worker took a job, not that it is still running.
      : pipeline?.status === 'claimed' ? { tone: 'muted', detail: 'Claim recorded · execution unknown' }
      : pipeline?.status === 'unknown' && pipeline.runId ? { tone: 'muted', detail: 'State unknown' }
      : pipeline?.runId ? { tone: 'warn', detail: 'Unsettled run recorded' }
        // A Nisi call left its pending record (a live direct call writes one too, so the words stay neutral).
        : pipeline?.status === 'recovery-required' || nisi?.state === 'unresolved' ? { tone: 'warn', detail: 'Nisi record pending' }
        : { tone: reviewDefects ? 'warn' : nisi?.state === 'ready' ? 'ok' : 'muted', detail: [pipeline?.status === 'idle' ? 'Idle' : 'State unknown',
          nisi?.state === 'ready' ? 'pair ready' : nisi?.state === 'partial' ? 'needs 2nd model' : null,
          reviewDefects ? `${atLeast}${reviewDefects} review defect${reviewDefects === 1 ? '' : 's'} in 24 h` : null,
          reviewWarnings ? `${atLeast}${reviewWarnings} review warning${reviewWarnings === 1 ? '' : 's'} in 24 h` : null].filter(Boolean).join(' · ') };
  const headlessShort = lanes?.headless?.on ? `On ${lanes.headless.label.replace(/^Headless on · /, '').replace(/ left$/, '')}`
    : lanes?.headless?.label === 'Headless off' ? 'Headless off' : 'Headless unknown';
  const pcShort = !fresh ? 'Stale' : !pcFresh ? (report ? `Heartbeat stale · ${report.tiny}` : 'Heartbeat stale') : worker?.state === 'degraded' ? 'Degraded' : worker?.state === 'stopped' ? 'Stopped'
    : [report?.words, headlessShort, fast && Number.isFinite(fast.rate) && Number.isFinite(fast.rateAgeSeconds) ? `fast last ${rateText(fast.rate)} · ${measuredAgeText(fast.rateAgeSeconds)}` : null].filter(Boolean).join(' · ');
  const last = feed.find(row => !row.probe) || feed[0];
  // Only a fresh, unpaused feed can say a job is running now; otherwise it was in flight at the last sample.
  const open = last && (last.state === 'in-flight' || last.state === 'in-flight-stale');
  const running = open && fresh && activityLive && last.state === 'in-flight';
  const activity = !last ? !fresh || !activityAvailable ? { tone: 'muted', detail: 'Activity unknown (feed unavailable or stale)' }
    : { tone: 'muted', detail: 'No recorded activity' }
    : { tone: running ? 'live' : open || last.state === 'cancelled' || last.state === 'unknown' ? 'muted' : FAILED_STATE.test(last.state) ? 'warn' : 'ok',
      detail: [last.probe ? 'switch probe' : last.client || 'unknown client', '→', last.target,
        running ? 'running' : open ? 'in flight at last sample' : last.state === 'cancelled' ? 'cancelled' : last.state === 'unknown' ? 'outcome unknown' : last.rate].filter(Boolean).join(' ') };
  const short = { ...activity, detail: !last ? !fresh || !activityAvailable ? 'Unknown' : 'None yet' : [last.probe ? 'probe' : last.client || 'unknown', '→', last.target.replace('Nisi Inference → ', '').replace('Nisi Inference route', 'route')].join(' ') };
  // Tiny forms: what each chip still says when even its short form does not fit (the app steps down to them).
  const macTiny = activityLabel || (knownNow ? 'Idle' : 'Activity unknown');
  const tiny = !fresh ? {} : { mac: memoryWord ? `${memoryWord} · ${macTiny}` : macTiny,
    pc: pcFresh && ['degraded', 'stopped'].includes(worker?.state) ? pcShort : report ? report.tiny : !pcFresh ? 'Heartbeat stale'
    : fast && Number.isFinite(fast.rate) && Number.isFinite(fast.rateAgeSeconds) ? `fast last ${rateText(fast.rate)} · ${measuredAgeText(fast.rateAgeSeconds)}` : headlessShort,
    route: route.detail.split(' · ')[0] };
  // Micro form (the popover can be 360 px wide): tight or critical memory keeps only its words on the Mac chip.
  const micro = fresh && memoryWord ? { mac: memoryWord } : {};
  return { mac, pc: { tone: pcState, detail: pcDetail, short: pcShort }, route, activity: { ...activity, short: short.detail },
    lastAgeSeconds: last ? last.ageSeconds : null, tiny, micro };
}

/**
 * The Live activity panel's opening summary: one plain status line, one sentence of meaning and
 * four counts over the rows it lists. Only a live (fresh, unpaused) feed can call a job running now.
 */
export function activitySummary(feed, options = {}) {
  const summary = activitySummaryAt(feed, {...options, countsComplete: options.complete === false || feed?.truncated === true ? false : options.countsComplete});
  if (!options.live) {
    summary.line = summary.line.replace('Nothing running now', 'Nothing running at the last sample');
    summary.tiles = summary.tiles.map(([label, value]) => [label === 'In flight' ? 'In flight at last sample' : label, value]);
    if (!options.captureTime && Number.isFinite(options.capturedAt) && options.capturedAt >= 0 && options.capturedAt <= 8.64e12)
      options = {...options, captureTime: new Date(options.capturedAt * 1000).toISOString()};
    if (options.captureTime) summary.meaning += ` Captured at ${options.captureTime}.`;
  }
  return summary;
}

function activitySummaryAt(feed, { live = false, jobsAvailable = true, liveJobsAvailable = jobsAvailable, routesAvailable = true, countsComplete = true, routesIncluded = true } = {}) {
  const rows = Array.isArray(feed) ? feed : [];
  const running = rows.filter(row => row.state === 'in-flight').length;
  const open = running + rows.filter(row => row.state === 'in-flight-stale').length;
  const failed = rows.filter(row => FAILED_STATE.test(row.state)).length;
  const unknownOutcome = rows.some(row => row.state === 'unknown');
  const answered = rows.filter(row => row.kind === 'pc-job' && row.state === 'success').length;
  const routes = rows.filter(row => row.kind === 'route').length;
  const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
  const newest = rows.find(row => !row.probe) || rows[0];
  // The meaning names the job it is about: the newest running one, or the newest failure.
  const job = rows.find(row => row.state === 'in-flight' && !row.probe) || rows.find(row => row.state === 'in-flight');
  const lane = row => row.lane ? `the PC ${row.lane} lane` : row.kind === 'route' ? row.target : 'the PC';
  const waiting = job ? `${capitalize(who(job))} ${job.probe ? 'is' : 'is waiting on'} ${job.probe ? `probing ${lane(job)}` : lane(job)} (${Number.isFinite(job.ageSeconds) ? `${Math.floor(job.ageSeconds)} s` : 'duration unknown'}).${running > 1 ? ` ${running - 1} more running.` : ''}` : '';
  const failure = row => /invalid/i.test(row.state) ? 'had its answer rejected as invalid' : /timeout/i.test(row.state) ? 'timed out'
    : /error/i.test(row.state) ? 'ended in an error' : /reject/i.test(row.state) ? 'was rejected' : 'did not pass';
  // Live routes (router concurrency) run beside PC jobs; each is counted under its own name.
  const count = states => {
    const matching = rows.filter(row => states.includes(row.state)), routed = matching.filter(row => row.kind === 'route').length;
    return [matching.length - routed ? plural(matching.length - routed, 'job') : null, routed ? plural(routed, 'route') : null].filter(Boolean).join(' and ');
  };
  const amount = (n, available = true) => !available ? 'Unknown' : countsComplete ? String(n) : n ? `At least ${n}` : 'Unknown';
  if (!liveJobsAvailable) {
    const runningRoutes = rows.filter(row => row.kind === 'route' && row.state === 'in-flight').length;
    const staleRoutes = rows.filter(row => row.kind === 'route' && row.state === 'in-flight-stale').length;
    const groups = [[live ? runningRoutes : 0, 'running now', 'is', 'are'],
      [staleRoutes + (live ? 0 : runningRoutes), 'in flight at the last sample', 'was', 'were']].filter(([n]) => n);
    const prefix = countsComplete ? '' : 'At least ';
    const line = groups.map(([n, when]) => `${prefix}${plural(n, 'route')} ${when}`).join(' · ') || 'PC job state unknown';
    const meaning = groups.length
      ? groups.map(([n, when, one, many]) => `${prefix}${plural(n, 'Nisi Inference route')} ${n === 1 ? one : many} ${when}`).join('. ') + '; PC job state is unknown.'
      : 'The PC job feed is unavailable or does not report live jobs; current PC activity cannot be confirmed.';
    return { tone: runningRoutes && live ? 'live' : 'muted', line, meaning,
      tiles: [['In flight', 'Unknown'], ['Answered', amount(answered, jobsAvailable)],
        ['Failed', amount(failed, jobsAvailable && (routesAvailable || !routesIncluded))], ['Routes', amount(routes, routesAvailable)]] };
  }
  const summary = !rows.length && !routesAvailable ? { tone: 'muted', line: 'Route activity unknown', meaning: 'The route readers are unavailable; current route activity cannot be confirmed.' } : !rows.length ? { tone: 'muted', line: 'Nothing recorded yet', meaning: 'PC jobs and Nisi Inference routes appear here as agents send them.' }
    : running && live ? { tone: 'live', line: `${count(['in-flight'])} running now`, meaning: waiting }
      : open ? { tone: 'muted', line: `${count(['in-flight', 'in-flight-stale'])} in flight at the last sample`, meaning: 'The feed is paused or stale, so current progress is unknown.' }
        : FAILED_STATE.test(newest.state) ? { tone: 'warn', line: 'The latest job did not answer',
          meaning: `${capitalize(who(newest))} → ${newest.target} ${failure(newest)}. Select it to open it on the map.` }
          : unknownOutcome ? { tone: 'muted', line: 'Outcome unknown', meaning: 'One or more recorded calls have no recognised terminal outcome.' }
            : !routesAvailable ? { tone: 'muted', line: 'Route activity unknown', meaning: 'Current route activity cannot be confirmed.' }
              : { tone: 'ok', line: 'Nothing running now', meaning: 'Select a row to open its lane or route on the map.' };
  const openComplete = countsComplete && (routesAvailable || !routesIncluded);
  if (!countsComplete || (open && !openComplete)) {
    summary.line = running && live ? `At least ${count(['in-flight'])} running now` : open ? `At least ${count(['in-flight','in-flight-stale'])} in flight at the last sample` : 'Activity coverage incomplete';
    summary.meaning = 'The visible feed is capped or incomplete; totals and current inactivity cannot be confirmed.';
    if (!running) summary.tone = 'muted';
  }
  if (routesIncluded && !routesAvailable) summary.meaning += ' Route readers are unavailable; total activity is unknown.';
  const mixed = live && running > 0 && open > running, inFlight = mixed ? running : open;
  if (mixed) summary.line += ` · ${openComplete ? '' : 'At least '}${count(['in-flight-stale'])} in flight at the last sample`;
  return { ...summary, tiles: [['In flight', openComplete ? String(inFlight) : inFlight ? `At least ${inFlight}` : 'Unknown'], ['Answered', amount(answered)], ['Failed', amount(failed, routesAvailable || !routesIncluded)], ['Routes', amount(routes, routesAvailable)]] };
}

/* Orb web (spiderweb, 26-27 Sep 2026: the judged "classic orb" variant with the judge's grafts and fixes, then the
 * 27 Sep visual review). A neutral web drawn under the constellation: straight spokes from each hub toward its
 * children (children in one direction share a spoke that runs to the farthest of them), fainter filler spokes so no
 * gap between neighbouring spokes exceeds 45 degrees (90 around the small client and route hubs), and capture rings
 * whose segments sag toward the hub between spokes (the orb-web scallop, 10% of the chord): three around the Mac, the
 * PC and a trace run, one tight ring around each client branch and the route, inside their captions.
 * Every line on the map beyond a hub's own web is evidence: a spoke runs the whole way to its child only under a solid
 * data edge. Under a dashed ("recorded / advertised" or in-flight) edge it stops at the hub's first ring, so the web
 * never fills the dashes' gaps, and a child hub's spoke back to its parent is always that short stub, so no thread is
 * drawn twice. Bridge threads between hub webs (a quadratic sag, the parabolic approximation of a shallow catenary)
 * are off by default (maxBridges 0): the review found them reading as links between unrelated nodes.
 * Pure and deterministic: the same nodes and edges give the same strings, every coordinate written is
 * finite, and the path count is bounded. It never adds a thread between two leaves.
 * Every thread is a quadratic Bezier (spokes and bridges "M Q", rings "M Q.. Z"), so a pluck only moves
 * control points: a moving path keeps its rest path's command structure, and at zero displacement it is the
 * rest path, character for character. */
export const ORB_WEB_LIMITS = Object.freeze({ hubs: 10, spokesPerHub: 24, rings: 6, bridges: 6, dew: 24, strands: 400, glows: 12 });
const WEB_HUB_KINDS = { runtime: 'major', run: 'major', 'windows-worker': 'major', pipeline: 'minor', client: 'minor' };
const WEB_TAU = Math.PI * 2, WEB_DEG = Math.PI / 180;
const webNum = value => { const rounded = Math.round(value * 10) / 10; return Object.is(rounded, -0) ? '0' : String(rounded); };
const webPoint = ([x, y]) => `${webNum(x)} ${webNum(y)}`;
const webNode = node => Boolean(node) && typeof node.id === 'string' && Number.isFinite(node.x) && Number.isFinite(node.y) && Math.abs(node.x) <= 1e6 && Math.abs(node.y) <= 1e6;
const webRadius = node => Number.isFinite(node?.r) && node.r >= 0 && node.r <= 200 ? node.r : 7;
const webTurn = angle => ((angle % WEB_TAU) + WEB_TAU) % WEB_TAU;
const webAngleGap = (a, b) => { const d = webTurn(a - b); return Math.min(d, WEB_TAU - d); };
const webAlong = (from, angle, distance) => [from.x + Math.cos(angle) * distance, from.y + Math.sin(angle) * distance];
const webCount = (value, low, high, fallback) => Number.isFinite(value) ? Math.max(low, Math.min(high, Math.round(value))) : fallback;
const webNodes = nodes => { const byId = new Map(); for (const node of Array.isArray(nodes) ? nodes : []) if (webNode(node) && !byId.has(node.id)) byId.set(node.id, node); return byId; };
// The control point of a thread from a to b pushed `offset` off its chord (the curve's midpoint moves half as far), plus a downward sag.
const webBend = (a, b, offset, sag = 0) => { const dx = b[0] - a[0], dy = b[1] - a[1], length = Math.hypot(dx, dy) || 1;
  return [(a[0] + b[0]) / 2 - dy / length * 2 * offset, (a[1] + b[1]) / 2 + dx / length * 2 * offset + 2 * sag]; };
function webSpokesPath(hub, filler, offsets) {
  let d = '';
  // A spoke back to the parent hub lies on the parent's own spoke, drawn the other way: it bends the other way round so the two move as one thread.
  hub.spokes.forEach((spoke, i) => { if (spoke.filler === filler && spoke.to) d += `M${webPoint(spoke.from)}Q${webPoint(webBend(spoke.from, spoke.to, (offsets?.get(i) || 0) * (spoke.back ? -1 : 1)))} ${webPoint(spoke.to)}`; });
  return d;
}
// A quadratic's midpoint sits halfway to its control point: pulling the control 2s toward the hub sags the thread by s.
// `offset` deepens (or, negative, relaxes) every scallop of the ring by that much.
function webRingPath(hub, level, offset = 0) {
  const radius = hub.radii[level], all = hub.spokes, points = all.map(spoke => webAlong(hub, spoke.angle, radius));
  return `M${webPoint(points[0])}` + all.map((spoke, i) => {
    const j = (i + 1) % all.length, end = j ? all[j].angle : all[0].angle + WEB_TAU, mid = (spoke.angle + end) / 2;
    const [x0, y0] = points[i], [x1, y1] = points[j], pull = 2 * (hub.scallop * Math.hypot(x1 - x0, y1 - y0) + offset);
    return `Q${webPoint([(x0 + x1) / 2 - Math.cos(mid) * pull, (y0 + y1) / 2 - Math.sin(mid) * pull])} ${webPoint(points[j])}`;
  }).join('') + 'Z';
}
const webBridgePath = (bridge, offset = 0) => `M${webPoint(bridge.a)}Q${webPoint(webBend(bridge.a, bridge.b, offset, bridge.sag))} ${webPoint(bridge.b)}`;
const webRingClass = (level, count) => level === 0 ? 'ring-in' : level === count - 1 ? 'ring-out' : 'ring-mid';

/** The web's cache key: node ids, kinds, positions and radii plus the edge topology and which edges are dashed
 *  (a spoke under a dashed edge is short). Status is left out, so a hover or a stream tick that moves nothing
 *  reuses the web that is already drawn. */
const webDashed = edge => Boolean(edge && (edge.dim || edge.flow));
export function orbWebKey(nodes, edges) {
  const n = (Array.isArray(nodes) ? nodes : []).map(node => node ? `${node.id}|${node.kind}|${webNum(Number(node.x))}|${webNum(Number(node.y))}|${webNum(webRadius(node))}` : '-');
  const e = (Array.isArray(edges) ? edges : []).map(edge => edge ? `${edge.a}>${edge.b}${webDashed(edge) ? '~' : ''}` : '-');
  return `${n.join(';')}#${e.join(';')}`;
}

export function orbWebLayout(nodes, edges, { ringsMajor = 3, ringsMinor = 1, scallop = .1, scallopMinor = .06, fillerGap = 45, fillerGapMinor = 60, minorRing = 12, merge = 6, fillerReach = 1.12, bridgeSag = .06, bridgeMin = 25, bridgeMax = 150, maxBridges = 0 } = {}) {
  const byId = webNodes(nodes), edgeList = Array.isArray(edges) ? edges : [];
  const links = edgeList.filter(edge => edge && edge.a !== edge.b && byId.has(edge.a) && byId.has(edge.b));
  const dashed = new Set(links.filter(webDashed).map(edge => `${edge.a}>${edge.b}`));
  const hubs = [...byId.values()].filter(node => Object.hasOwn(WEB_HUB_KINDS, node.kind)).slice(0, ORB_WEB_LIMITS.hubs);
  const hubIds = new Set(hubs.map(hub => hub.id));
  // A node belongs to the first hub that links to it, in graph order: a PC lane is the PC's child even
  // though client branches also link to it, so those cross links stay curved data edges, not spokes.
  const parent = new Map();
  for (const edge of links) if (hubIds.has(edge.a) && !parent.has(edge.b)) parent.set(edge.b, edge.a);
  const primary = hubs.find(hub => hub.kind === 'runtime') || hubs.find(hub => hub.kind === 'run') || hubs.find(hub => !parent.has(hub.id)) || null;
  const ratio = (value, fallback) => Number.isFinite(value) ? Math.max(0, Math.min(.3, value)) : fallback;
  const step = (value, fallback) => (Number.isFinite(value) ? Math.max(15, Math.min(120, value)) : fallback) * WEB_DEG;
  const scallopRatio = { major: ratio(scallop, .1), minor: ratio(scallopMinor, .06) };
  const fillerStep = { major: step(fillerGap, 45), minor: step(fillerGapMinor, 60) };
  const minorGap = Number.isFinite(minorRing) ? Math.max(10, Math.min(30, minorRing)) : 12;
  const mergeStep = (Number.isFinite(merge) ? Math.max(0, Math.min(20, merge)) : 6) * WEB_DEG;
  const reachRatio = Number.isFinite(fillerReach) ? Math.max(1, Math.min(1.3, fillerReach)) : 1.12;
  const occluded = new Set(), webs = [];
  for (const hub of hubs) {
    const hr = webRadius(hub), size = WEB_HUB_KINDS[hub.kind], major = size === 'major';
    const ids = new Set([...parent].filter(([, owner]) => owner === hub.id).map(([id]) => id));
    if (parent.has(hub.id)) ids.add(parent.get(hub.id));
    ids.delete(hub.id);
    const targets = [...ids].map(id => byId.get(id)).map(node => ({ id: node.id, r: webRadius(node),
      angle: webTurn(Math.atan2(node.y - hub.y, node.x - hub.x)), distance: Math.hypot(node.x - hub.x, node.y - hub.y) }))
      .filter(target => target.distance > hr + target.r + 2)
      .sort((a, b) => a.angle - b.angle || a.distance - b.distance || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
    // Targets within `merge` degrees share one spoke that runs to the farthest of them.
    const stub = target => target.id === parent.get(hub.id) || dashed.has(`${hub.id}>${target.id}`);
    const groups = [];
    for (const target of targets) {
      const last = groups.at(-1), previous = last?.at(-1);
      if (previous && (target.angle === previous.angle || (stub(previous) === stub(target) && target.angle - previous.angle < mergeStep))) last.push(target);
      else groups.push([target]);
    }
    if (groups.length > 1 && stub(groups[0][0]) === stub(groups.at(-1).at(-1)) && groups[0][0].angle + WEB_TAU - groups[groups.length - 1].at(-1).angle < mergeStep) groups[0] = [...groups.pop(), ...groups[0]];
    const grouped = groups.map(group => {
      const near = group.reduce((a, b) => b.distance < a.distance ? b : a);
      const far = group.reduce((a, b) => stub(b) === stub(near) && b.distance > a.distance ? b : a, near);
      return { angle: far.angle, target: far.id, targets: group.map(target => target.id), near: near.id, reach: far.distance - far.r - 1 };
    }).sort((a, b) => a.angle - b.angle);
    const spokes = grouped.slice(0, ORB_WEB_LIMITS.spokesPerHub);
    // Only the nearest child of a shared spoke runs straight along it; the others (and any spoke past the limit) keep their bends.
    for (const spoke of grouped) for (const id of spoke.targets) if (!spokes.includes(spoke) || id !== spoke.near) occluded.add(`${hub.id}>${id}`);
    const fillers = [], fillerAt = fillerStep[size], alone = Math.max(3, Math.ceil(WEB_TAU / fillerAt - 1e-9));
    if (!spokes.length) for (let i = 0; i < alone; i++) fillers.push(webTurn(-Math.PI / 2 + i * WEB_TAU / alone));
    else spokes.forEach((spoke, i) => {
      const gap = i === spokes.length - 1 ? spokes[0].angle + WEB_TAU - spoke.angle : spokes[i + 1].angle - spoke.angle;
      const parts = Math.ceil(gap / fillerAt - 1e-9);
      for (let k = 1; k < parts; k++) fillers.push(webTurn(spoke.angle + gap * k / parts));
    });
    const all = [...spokes.map(spoke => ({ angle: spoke.angle, spoke })),
      ...fillers.slice(0, Math.max(0, ORB_WEB_LIMITS.spokesPerHub - spokes.length)).map(angle => ({ angle, spoke: null }))].sort((a, b) => a.angle - b.angle);
    // Ring size: well inside the nearest child and short of halfway to the nearest other hub, so neighbouring webs
    // never overlap. Minor hubs (client branches, the route) get one tight ring `minorRing` units out from the star,
    // inside the caption that hangs below it (a client's name starts about 22 units down).
    const nearTarget = Math.min(Infinity, ...targets.map(target => target.distance - target.r));
    const nearHub = Math.min(Infinity, ...hubs.filter(other => other !== hub).map(other => Math.hypot(other.x - hub.x, other.y - hub.y)));
    const rings = webCount(major ? ringsMajor : ringsMinor, 1, ORB_WEB_LIMITS.rings, major ? 3 : 1), inner = hr + (major ? 11 : minorGap);
    const outer = Math.max(inner + (rings - 1) * (major ? 9 : 6), Math.min(.58 * nearTarget, .46 * nearHub, major ? 130 : inner + (rings - 1) * 6));
    const radii = Array.from({ length: rings }, (_, i) => rings === 1 ? outer : inner + (outer - inner) * i / (rings - 1));
    const start = hr + 3;
    const entries = all.map(entry => {
      const spoke = entry.spoke, back = Boolean(spoke && parent.has(hub.id) && spoke.targets.includes(parent.get(hub.id)));
      // Only a spoke under a solid data edge runs to its child. Under a dashed edge, and back to the parent hub (whose own
      // spoke, or the dashed edge, already carries that line), it stops at the first ring.
      const end = !spoke ? outer * reachRatio : back || dashed.has(`${hub.id}>${spoke.near}`) ? Math.min(spoke.reach, radii[0]) : spoke.reach, drawn = end > start + 1;
      return { angle: entry.angle, filler: !spoke, target: spoke ? spoke.target : null, targets: spoke ? spoke.targets : [], back,
        from: drawn ? webAlong(hub, entry.angle, start) : null, to: drawn ? webAlong(hub, entry.angle, end) : null };
    });
    webs.push({ id: hub.id, kind: hub.kind, parent: parent.get(hub.id) ?? null, major, x: hub.x, y: hub.y, r: hr, inner, outer, radii, scallop: scallopRatio[size], spokes: entries });
  }
  // Bridges (off by default) tie neighbouring hub webs around the primary hub (outer ring to outer ring), longest first.
  const bridges = [];
  if (primary) {
    const webById = new Map(webs.map(web => [web.id, web]));
    const attach = (node, toward) => {
      const angle = Math.atan2(toward.y - node.y, toward.x - node.x), web = webById.get(node.id);
      if (!web) return webAlong(node, angle, webRadius(node) + 5);
      const spoke = web.spokes.reduce((best, s) => webAngleGap(s.angle, angle) < webAngleGap(best.angle, angle) ? s : best);
      return webAlong(node, spoke.angle, web.outer);
    };
    const around = hubs.filter(hub => hub !== primary).map(node => ({ node, angle: webTurn(Math.atan2(node.y - primary.y, node.x - primary.x)), distance: Math.hypot(node.x - primary.x, node.y - primary.y) }))
      .filter(entry => entry.distance > 1).sort((a, b) => a.angle - b.angle || a.distance - b.distance);
    const pairs = around.length < 2 ? [] : around.length === 2 ? [[around[0], around[1]]] : around.map((entry, i) => [entry, around[(i + 1) % around.length]]);
    const candidates = [];
    for (const [from, to] of pairs) {
      const gap = (around.length === 2 ? webAngleGap(to.angle, from.angle) : webTurn(to.angle - from.angle)) / WEB_DEG;
      if (gap < bridgeMin || gap > bridgeMax) continue;
      const a = attach(from.node, to.node), b = attach(to.node, from.node), chord = Math.hypot(b[0] - a[0], b[1] - a[1]);
      if (!(chord > 8)) continue;
      const sag = (Number.isFinite(bridgeSag) ? Math.max(0, Math.min(.2, bridgeSag)) : .06) * chord;
      candidates.push({ from: from.node.id, to: to.node.id, chord, a, b, sag });
    }
    candidates.sort((a, b) => b.chord - a.chord || (a.from < b.from ? -1 : a.from > b.from ? 1 : 0));
    bridges.push(...candidates.slice(0, webCount(maxBridges, 0, ORB_WEB_LIMITS.bridges, 0)));
  }
  // Spoke edges draw straight along their spoke; one hidden behind a nearer sibling keeps its bend.
  const edgeBends = edgeList.map(edge => edge && hubIds.has(edge.a) && parent.get(edge.b) === edge.a && !occluded.has(`${edge.a}>${edge.b}`) ? 0 : null);
  // Draw order per hub: capture rings (fading outward), then filler spokes, then spokes; the bridges last. A minor hub's
  // threads also carry web-minor, so the stylesheet can drop those small webs when the map is zoomed far out.
  const paths = [];
  for (const web of webs) {
    const minor = web.major ? '' : ' web-minor';
    web.radii.forEach((_, level) => paths.push({ key: `ring:${web.id}:${level}`, className: `web-ring ${webRingClass(level, web.radii.length)}${minor}`, d: webRingPath(web, level) }));
    const fillers = webSpokesPath(web, true), spokes = webSpokesPath(web, false);
    if (fillers) paths.push({ key: `fillers:${web.id}`, className: `web-filler${minor}`, d: fillers });
    if (spokes) paths.push({ key: `spokes:${web.id}`, className: `web-spoke${minor}`, d: spokes });
  }
  bridges.forEach((bridge, i) => paths.push({ key: `bridge:${i}`, className: 'web-bridge', d: webBridgePath(bridge) }));
  return { primary: primary ? primary.id : null, hubs: webs, bridges, edgeBends, paths, pathCount: paths.length };
}

/** Reduced motion only: static dew on a web's outermost ring where a spoke leads to a live node, or where a live
 *  hub's work arrived (its spoke back to its parent hub), so a PC job in flight marks Mac -> PC -> busy lane and
 *  never an idle lane. With motion allowed there is no dew and no travelling cue at all: the 27 Sep review removed
 *  the gliding drop (the costliest part of the web, mostly hidden under edges and stars), and the halo, glow and
 *  heartbeat already say a job is in flight. The caller decides what is live now (fresh and unpaused) and whether
 *  motion is allowed (no reduced motion). */
export function orbWebActivity(web, options) {
  const { live = [], motion = false } = options || {}, liveIds = new Set(Array.isArray(live) ? live : []), dew = [];
  if (motion !== true) for (const hub of Array.isArray(web?.hubs) ? web.hubs : []) for (const spoke of hub.spokes) {
    if (dew.length >= ORB_WEB_LIMITS.dew) break;
    if (!spoke.filler && (spoke.targets.some(id => liveIds.has(id)) || (liveIds.has(hub.id) && hub.parent !== null && spoke.targets.includes(hub.parent)))) dew.push(webAlong(hub, spoke.angle, hub.outer));
  }
  // A dot is a near-zero-length round-capped segment ("h.01", not "h0", which some engines skip with non-scaling strokes).
  const dewPath = dew.map(point => `M${webPoint(point)}h.01`).join('');
  return { dew, dewPath, key: dewPath };
}

/* Web motion (26 Sep request: "like when you poke a spiderweb it bounces"). A poke plucks the threads touching a
 * node with a damped wobble perpendicular to each thread, A·e^(-t/τ)·sin(2πft) with f 3 Hz and τ .35 s over
 * 1.2 s, and the wave travels outward: one hop (the hub's capture rings and the threads at the far ends) 90 ms
 * later at 45%, a second hop at 20%. The poked star dips and springs back. Each 2 s heartbeat of a working or
 * in-flight node gives its own threads a third of that, shorter. WKWebView cannot animate a path's `d` from CSS,
 * so app.js runs a requestAnimationFrame loop that writes only the affected paths and stops once settled; these
 * pure helpers give it each frame. */
export const WEB_PLUCK = Object.freeze({ amplitude: 7, frequency: 3, tau: .35, duration: 1.2, hopDelay: .09, ringStep: .035,
  falloff: Object.freeze([1, .45, .2]), beat: Object.freeze({ share: 1 / 3, tau: .25, duration: .9 }), period: 2000 });

/** Displacement of a plucked thread `t` seconds after its pluck: 0 before it and from `duration` on, never
 *  more than `amplitude`, with a cosine taper over the last quarter so it lands on rest without a step. */
export function pluckWave(t, amplitude, { frequency = WEB_PLUCK.frequency, tau = WEB_PLUCK.tau, duration = WEB_PLUCK.duration } = {}) {
  if (!(t > 0) || !(t < duration) || !Number.isFinite(amplitude) || !(tau > 0) || !Number.isFinite(frequency)) return 0;
  const taper = t > duration * .75 ? Math.cos((t - duration * .75) / (duration * .25) * Math.PI / 2) ** 2 : 1;
  return amplitude * Math.exp(-t / tau) * Math.sin(2 * Math.PI * frequency * t) * taper;
}

/** The poked star's scale: down to .92, overshoot to 1.04, rest at 1 by .5 s (smoothstep between keys). */
const DIP_KEYS = [[0, 1], [.09, .92], [.26, 1.04], [.5, 1]];
export function pokeScale(t) {
  if (!(t > 0) || !(t < DIP_KEYS.at(-1)[0])) return 1;
  const i = DIP_KEYS.findIndex(([at]) => at > t), [t0, s0] = DIP_KEYS[i - 1], [t1, s1] = DIP_KEYS[i], u = (t - t0) / (t1 - t0);
  return s0 + (s1 - s0) * u * u * (3 - 2 * u);
}

/** Which threads a pluck of `ids` moves, when and how far. Hop 0 is every thread touching a plucked node,
 *  hop 1 the capture rings of a plucked hub and the threads at the far ends, hop 2 one step further; a beat
 *  (the heartbeat of working nodes) moves hop 0 only, at a third of the amplitude. Amplitudes are also capped
 *  by thread length (8% of a spoke or edge, 5% of a bridge) and ring spacing, so nothing kinks or crosses. */
export function orbWebPluck(web, nodes, edges, ids, { beat = false, amplitude = WEB_PLUCK.amplitude, hops = 2 } = {}) {
  const byId = webNodes(nodes), hubs = Array.isArray(web?.hubs) ? web.hubs : [], bridges = Array.isArray(web?.bridges) ? web.bridges : [];
  const hubIds = new Set(hubs.map(hub => hub.id));
  const sources = [...new Set((Array.isArray(ids) ? ids : [ids]).filter(id => typeof id === 'string' && (byId.has(id) || hubIds.has(id))))];
  const maxHop = beat ? 0 : webCount(hops, 0, 2, 2);
  const base = (Number.isFinite(amplitude) ? Math.max(0, Math.min(2 * WEB_PLUCK.amplitude, amplitude)) : WEB_PLUCK.amplitude) * (beat ? WEB_PLUCK.beat.share : 1);
  const threads = [];
  for (const hub of hubs) hub.spokes.forEach((spoke, index) => { if (spoke.to) threads.push({ kind: 'spoke', hub: hub.id, index, ends: [hub.id, ...spoke.targets], cap: .08 * Math.hypot(spoke.to[0] - spoke.from[0], spoke.to[1] - spoke.from[1]) }); });
  bridges.forEach((bridge, index) => threads.push({ kind: 'bridge', index, ends: [bridge.from, bridge.to], cap: .05 * bridge.chord }));
  (Array.isArray(edges) ? edges : []).forEach((edge, index) => { const a = byId.get(edge?.a), b = byId.get(edge?.b); if (a && b && a !== b) threads.push({ kind: 'edge', index, ends: [a.id, b.id], cap: .08 * Math.hypot(b.x - a.x, b.y - a.y) }); });
  const reach = new Map(sources.map(id => [id, 0])), hopOf = new Map();
  for (let hop = 0; hop <= maxHop; hop++) {
    threads.forEach((thread, k) => { if (!hopOf.has(k) && thread.ends.some(id => reach.get(id) === hop)) hopOf.set(k, hop); });
    threads.forEach((thread, k) => { if (hopOf.get(k) === hop) for (const id of thread.ends) if (!reach.has(id)) reach.set(id, hop + 1); });
  }
  const strands = [];
  threads.forEach((thread, k) => {
    const hop = hopOf.get(k); if (hop === undefined) return;
    const amp = Math.min(base * WEB_PLUCK.falloff[hop], thread.cap);
    if (amp >= .05) strands.push({ kind: thread.kind, ...(thread.hub ? { hub: thread.hub } : {}), index: thread.index, hop, delay: Math.round(hop * WEB_PLUCK.hopDelay * 1000) / 1000, amplitude: amp });
  });
  for (const hub of hubs) {
    const at = reach.get(hub.id); if (at === undefined || at + 1 > maxHop) continue;
    const gap = Math.min(hub.inner - hub.r, ...hub.radii.slice(1).map((radius, i) => radius - hub.radii[i]));
    hub.radii.forEach((_, level) => { const amp = Math.min(base * WEB_PLUCK.falloff[at + 1] * .5, .4 * gap);
      if (amp >= .05) strands.push({ kind: 'ring', hub: hub.id, level, hop: at + 1, delay: Math.round(((at + 1) * WEB_PLUCK.hopDelay + level * WEB_PLUCK.ringStep) * 1000) / 1000, amplitude: amp }); });
  }
  const bounded = strands.slice(0, ORB_WEB_LIMITS.strands);
  const wave = beat ? { frequency: WEB_PLUCK.frequency, tau: WEB_PLUCK.beat.tau, duration: WEB_PLUCK.beat.duration } : { frequency: WEB_PLUCK.frequency, tau: WEB_PLUCK.tau, duration: WEB_PLUCK.duration };
  return { nodes: sources, beat: Boolean(beat), dip: !beat && sources.length ? sources[0] : null, wave, strands: bounded,
    duration: Math.max(0, ...bounded.map(strand => strand.delay)) + wave.duration };
}

/** Every displacement at `time` (ms) from the running impulses ({plan, start} with start in ms), summed per
 *  thread: spokes by hub and spoke index, rings by "hub:level", bridges and edges by index, and the poked
 *  star's scale. `active` stays true until the last impulse has fully settled. */
export function pluckOffsets(impulses, time) {
  const out = { spokes: new Map(), rings: new Map(), bridges: new Map(), edges: new Map(), scale: new Map(), active: false };
  for (const impulse of Array.isArray(impulses) ? impulses : []) {
    const plan = impulse?.plan;
    if (!plan || !Array.isArray(plan.strands) || !Number.isFinite(impulse.start) || !Number.isFinite(time)) continue;
    const t = (time - impulse.start) / 1000;
    if (t < plan.duration) out.active = true;
    for (const strand of plan.strands) {
      const value = pluckWave(t - strand.delay, strand.amplitude, plan.wave);
      if (!value) continue;
      if (strand.kind === 'spoke') { const map = out.spokes.get(strand.hub) || new Map(); map.set(strand.index, (map.get(strand.index) || 0) + value); out.spokes.set(strand.hub, map); }
      else if (strand.kind === 'ring') { const key = `${strand.hub}:${strand.level}`; out.rings.set(key, (out.rings.get(key) || 0) + value); }
      else if (strand.kind === 'bridge' || strand.kind === 'edge') { const map = out[`${strand.kind}s`]; map.set(strand.index, (map.get(strand.index) || 0) + value); }
    }
    if (plan.dip) { const scale = pokeScale(t); if (scale !== 1) out.scale.set(plan.dip, scale); }
  }
  return out;
}

/** The web paths that `offsets` moves, keyed like orbWebLayout's paths, each with its rest path's commands. */
export function orbWebPathsAt(web, offsets) {
  const out = new Map();
  if (!offsets) return out;
  for (const hub of Array.isArray(web?.hubs) ? web.hubs : []) {
    const spokes = offsets.spokes?.get(hub.id);
    if (spokes?.size) for (const filler of [false, true]) if (hub.spokes.some((spoke, i) => spoke.filler === filler && spoke.to && spokes.get(i))) out.set(`${filler ? 'fillers' : 'spokes'}:${hub.id}`, webSpokesPath(hub, filler, spokes));
    hub.radii.forEach((_, level) => { const offset = offsets.rings?.get(`${hub.id}:${level}`); if (offset) out.set(`ring:${hub.id}:${level}`, webRingPath(hub, level, offset)); });
  }
  (Array.isArray(web?.bridges) ? web.bridges : []).forEach((bridge, i) => { const offset = offsets.bridges?.get(i); if (offset) out.set(`bridge:${i}`, webBridgePath(bridge, offset)); });
  return out;
}

/** A map edge's quadratic, its control point pushed `offset` off the chord; with no offset it is exactly the
 *  path renderGraph has always drawn. */
export function edgeCurvePath(g, offset = 0) {
  if (!offset || !Number.isFinite(offset)) return `M${g.sx} ${g.sy} Q${g.cx} ${g.cy} ${g.ex} ${g.ey}`;
  const dx = g.ex - g.sx, dy = g.ey - g.sy, length = Math.hypot(dx, dy) || 1;
  return `M${g.sx} ${g.sy} Q${g.cx - dy / length * 2 * offset} ${g.cy + dx / length * 2 * offset} ${g.ex} ${g.ey}`;
}

/** Reduced motion or a paused feed: a poke lights the threads it would have plucked (hop 0 only), at rest. */
export function orbWebFlashPath(web, plan) {
  const hubs = new Map((Array.isArray(web?.hubs) ? web.hubs : []).map(hub => [hub.id, hub]));
  let d = '';
  for (const strand of Array.isArray(plan?.strands) ? plan.strands : []) {
    if (strand.hop !== 0) continue;
    if (strand.kind === 'spoke') { const spoke = hubs.get(strand.hub)?.spokes[strand.index]; if (spoke?.to) d += `M${webPoint(spoke.from)}L${webPoint(spoke.to)}`; }
    else if (strand.kind === 'bridge' && web.bridges?.[strand.index]) d += webBridgePath(web.bridges[strand.index]);
  }
  return d;
}

/** The motion loop, with its clock and schedulers injected. poke(plan) restarts the single poke (never stacks);
 *  pulse(plan) arms a timer for the next heartbeat boundary (multiples of `period` ms on the same clock as the
 *  halo and glow animations), where the beat plan starts. A frame is requested only while an impulse is
 *  running; the last frame draws rest (draw(null)). pulse(null) disarms; stop() also cancels and draws rest.
 *  Nothing runs at rest: no frame and no timer without an impulse or a pulse plan. The heartbeat alone (about a
 *  pixel of wobble, for as long as a job runs) draws at most `beatFps` frames a second, whatever the display rate;
 *  a poke draws every frame. */
export function createWebMotion({ now, requestFrame, cancelFrame = () => {}, setTimer, clearTimer = () => {}, draw, period = WEB_PLUCK.period, beatFps = 30 } = {}) {
  let poke = null, beat = null, pulse = null, pending = false, frameId = null, timerId = null, lastBeat = -Infinity, lastDraw = -Infinity, frames = 0, draws = 0, beats = 0;
  // A frame due within 2 ms of the interval still draws, so a 60 Hz display keeps an even 30 fps rather than skipping to 20.
  const beatGap = Number.isFinite(beatFps) && beatFps > 0 ? 1000 / beatFps - 2 : 0;
  const valid = plan => Number.isFinite(plan?.duration) && plan.duration > 0;
  const impulses = () => [poke, beat].filter(Boolean);
  function settle(time) {
    if (poke && (time - poke.start) / 1000 >= poke.plan.duration) poke = null;
    if (beat && (time - beat.start) / 1000 >= beat.plan.duration) beat = null;
  }
  function step() {
    pending = false; frameId = null; frames++;
    const time = now(); settle(time);
    const running = impulses();
    if (running.length && !poke && time - lastDraw < beatGap) { run(); return; }
    lastDraw = running.length ? time : -Infinity; draws++;
    draw(running.length ? { impulses: running, time } : null);
    if (poke || beat) run();
  }
  function run() { if (!pending) { pending = true; frameId = requestFrame(step); } }
  function arm() {
    if (timerId !== null || !pulse) return;
    const time = now(), next = Math.max((Math.floor(time / period) + 1) * period, lastBeat + period);
    timerId = setTimer(onBeat, Math.max(0, next - time));
  }
  function onBeat() {
    timerId = null;
    if (!pulse) return;
    const start = Math.round(now() / period) * period;
    if (start > lastBeat) { lastBeat = start; beat = { plan: pulse, start }; beats++; run(); }
    arm();
  }
  return {
    poke(plan) { if (!valid(plan)) return; poke = { plan, start: now() }; run(); },
    pulse(plan) {
      pulse = valid(plan) && Array.isArray(plan.strands) && plan.strands.length ? plan : null;
      if (pulse) arm(); else if (timerId !== null) { clearTimer(timerId); timerId = null; }
    },
    redraw() { const time = now(); settle(time); const running = impulses(); if (running.length) draw({ impulses: running, time }); },
    stop() {
      poke = beat = pulse = null;
      if (timerId !== null) clearTimer(timerId);
      if (pending) cancelFrame(frameId);
      timerId = null; pending = false; frameId = null;
      draw(null);
    },
    get state() { return { poke: Boolean(poke), beat: Boolean(beat), pulse: Boolean(pulse), framePending: pending, timerPending: timerId !== null, frames, draws, beats }; },
  };
}

/* Background glow (26 Sep request: "make the background glow too when the node pulse"): one soft radial glow
 * under the web per pulsing node (working or in flight on a fresh feed). The glow is ink.
 * Radius ~110 map units, clamped to 150 screen pixels so zooming in never floods
 * the map. */
const GLOW_WORKING = 'currentColor';
const safeGlowColor = color => typeof color === 'string' && /^#[0-9a-f]{3,8}$/i.test(color) ? color.toLowerCase() : GLOW_WORKING;
export function glowRadius(zoom, { radius = 110, maxScreen = 150 } = {}) {
  const z = Number.isFinite(zoom) && zoom > 0 ? zoom : 1, base = Number.isFinite(radius) && radius > 0 ? radius : 110;
  return Math.round(Math.max(24, Math.min(base, (Number.isFinite(maxScreen) && maxScreen > 0 ? maxScreen : 150) / z)) * 10) / 10;
}
export function webGlows(nodes, { fresh = false } = {}) {
  if (fresh !== true) return { glows: [], key: '' };
  const glows = [...webNodes(nodes).values()].filter(node => node.active === true || node.inFlight === true).slice(0, ORB_WEB_LIMITS.glows)
    .map(node => ({ id: node.id, x: node.x, y: node.y, tone: node.active === true ? 'working' : 'flight', color: node.active === true ? GLOW_WORKING : safeGlowColor(node.color), periodMs: [1200, 2400].includes(node.auraPeriodMs) ? node.auraPeriodMs : null }));
  return { glows, key: glows.map(glow => `${glow.id}|${webNum(glow.x)}|${webNum(glow.y)}|${glow.color}|${glow.periodMs ?? ''}`).join(';') };
}

/**
 * Windows edition: the Mac's own presence report (snapshot.macPeer from the PC observer's shared-folder reader).
 * Shared-folder reports expire after 30 s, matching the Windows peer reader. A report is inventory only: it never
 * says the Mac is generating or establishes LAN reachability.
 */
const PEER_MODEL = /^[\x21-\x7e]{1,120}$/;
const PEER_NAME = /^[^\x00-\x1f\x7f]{1,253}$/;
const PEER_FRESH_SECONDS = 45;
const SHARE_PEER_FRESH_SECONDS = 30;
export function macPeerView(peer, { feedFresh = false, snapshotAge = 0 } = {}) {
  const extra = Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0);
  const block = peer && typeof peer === 'object' && !Array.isArray(peer) ? peer : null;
  const name = typeof block?.name === 'string' && PEER_NAME.test(block.name) ? block.name.trim() || null : null;
  // The current hosts.json identity (the collector's configuredName), which alone attributes the Mac's own report.
  const configuredName = typeof block?.configuredName === 'string' && PEER_NAME.test(block.configuredName) ? block.configuredName.trim() || null : null;
  const age = block && Number.isFinite(block.ageSeconds) && block.ageSeconds >= 0 ? block.ageSeconds + extra : null;
  const current = Boolean(feedFresh) && age !== null && age <= (block.state === 'linked' ? SHARE_PEER_FRESH_SECONDS : PEER_FRESH_SECONDS);
  const state = current && ['reachable', 'linked', 'unreachable'].includes(block.state) ? block.state : 'unknown';
  // A failed LAN reason belongs only to a current failed probe, not to a later share report.
  const reason = state === 'unreachable' && ['refused', 'timeout', 'invalid', 'unresolved', 'error'].includes(block.reason)
    ? block.reason : null;
  const presenceDetail = state === 'unknown' ? (
    ['reachable', 'unreachable'].includes(block?.state)
      ? 'Mac reachability unknown; the earlier LAN model-list observation is stale or unavailable.'
      : block?.state === 'linked' && age !== null && age > SHARE_PEER_FRESH_SECONDS
        ? 'The Mac presence report is stale; current Mac state is unknown.'
      : ({
        unconfigured: 'No Mac is configured for presence reporting; Mac state is unknown.',
        stale: 'The configured Mac presence report is stale; Mac state is unknown.',
        'no-report': 'No presence report from the configured Mac is available in the shared folder; Mac state is unknown.',
      }[block?.reason] || 'Mac presence is unavailable; state is unknown.')) : null;
  // The collector keeps a current failed LAN probe beside a share link (lanFailure), so the share report never hides it;
  // read() has already voided a stale probe's reason.
  // It carries the LAN probe's own age, so it expires on the probe's clock (the 45 s a bare failure lasts), never on the
  // share report's.
  const lanFailure = state === 'linked' && ['refused', 'timeout', 'invalid', 'unresolved', 'error'].includes(block.lanFailure)
    && Number.isFinite(block.lanFailureAgeSeconds) && block.lanFailureAgeSeconds >= 0
    && block.lanFailureAgeSeconds + extra <= PEER_FRESH_SECONDS ? block.lanFailure : null;
  const failureInfo = state === 'unreachable' || lanFailure ? ({
    refused: { title: 'Mac connection refused', detail: "The LAN connection for checking the Mac's model list was refused. The cause is unknown.",
      reachability: 'Connection refused', subtitle: 'LAN CONNECTION REFUSED', brief: 'CONNECTION REFUSED', short: 'Refused' },
    timeout: { title: 'No answer from the Mac', detail: "The Mac's model list did not answer before the check timed out. The cause is unknown.",
      reachability: 'No answer (timed out)', subtitle: 'NO ANSWER ON THE LAN', brief: 'NO ANSWER', short: 'No answer' },
    invalid: { title: 'Mac model listing unavailable', detail: 'The LAN check did not obtain a valid model list; current model state is unknown.',
      reachability: 'No valid model listing', subtitle: 'NO VALID MODEL LISTING', brief: 'NO VALID LISTING', short: 'No valid listing' },
    unresolved: { title: 'Mac address unknown', detail: 'No usable Mac address was available to the LAN check.',
      reachability: 'Address unknown', subtitle: 'MAC ADDRESS UNKNOWN', brief: 'ADDRESS UNKNOWN', short: 'Address unknown' },
    error: { title: 'Mac probe error', detail: 'The LAN probe failed; current reachability is unknown. See the probe details.',
      reachability: 'Probe error', subtitle: 'LAN PROBE ERROR', brief: 'PROBE ERROR', short: 'Probe error' },
  }[reason || lanFailure] || { title: 'Mac not answering', detail: "The LAN check did not confirm the Mac's model list. The cause is unknown.",
    reachability: 'Not answering', subtitle: 'NOT ANSWERING ON THE LAN', brief: 'NO ANSWER', short: 'No answer' }) : null;
  const failure = state === 'unreachable' ? failureInfo : null, linkFailure = state === 'linked' ? failureInfo : null;
  // 'linked' is evidence from a shared file; it does not establish LAN reachability.
  const linked = state === 'linked';
  const reachable = state === 'reachable' || linked;
  const listing = reachable && Array.isArray(block.models) ? block.models
    .filter(m => m && typeof m.id === 'string' && PEER_MODEL.test(m.id) && ['loaded', 'not-loaded', 'listed', 'unknown'].includes(m.state)) : [];
  const models = listing.slice(0, 64), loaded = models.filter(m => m.state === 'loaded');
  const listedLoaded = listing.filter(m => m.state === 'loaded').length;
  const residencyKnown = reachable && Array.isArray(block.models)
    && block.models.every(m => m && ['loaded', 'not-loaded'].includes(m.state))
    && (block.models.length > 0 || (!linked && block.loadedCount === 0));
  const loadedKnown = residencyKnown && Number.isSafeInteger(block.loadedCount) && block.loadedCount >= listedLoaded;
  // The probe's own count is the claim; names that failed validation are disclosed, not silently dropped.
  const loadedCount = loadedKnown ? block.loadedCount : null;
  const hiddenLoaded = loadedKnown ? block.loadedCount - loaded.length : 0;
  const omitted = listedLoaded - loaded.length, unreadable = hiddenLoaded - omitted;
  const latency = reachable && Number.isFinite(block.latencyMs) && block.latencyMs >= 0 && block.latencyMs < 60000 ? Math.round(block.latencyMs) : null;
  const address = reachable && typeof block.address === 'string' && /^[0-9.]{7,15}$/.test(block.address) ? block.address : null;
  const via = block?.via === 'mdns' ? 'mDNS name' : block?.via === 'recorded-ip' ? 'recorded address' : null;
  const loadedText = loadedKnown ? `${loadedCount} loaded` : 'loaded state unknown';
  // Share files are unsigned, so a share report is labelled as reported, not verified.
  // The link alone (linkSubtitle, chip.link) is what the PC shows beside the Mac's own report, which supplies the count.
  const linkSubtitle = linked ? `REPORTED VIA SHARE${linkFailure ? ` · LAN ${linkFailure.brief}` : ''}` : reachable ? `LAN${latency !== null ? ` ${latency} MS` : ''}`
    : failure ? failure.subtitle : 'PRESENCE UNKNOWN';
  const subtitle = linked || reachable ? `${linkSubtitle} · ${loadedText.toUpperCase()}` : linkSubtitle;
  const chip = !feedFresh ? { tone: 'muted', detail: 'Signal stale', short: 'Stale', link: 'Signal stale' }
    : linked ? { tone: 'muted', detail: ['Reported via the shared folder (unverified)', linkFailure ? `LAN: ${linkFailure.reachability}` : null, loadedText].filter(Boolean).join(' · '),
      short: [linkFailure?.short, loadedKnown ? `Reported · ${loadedCount} loaded` : 'Reported'].filter(Boolean).join(' · '),
      link: ['Reported via the shared folder (unverified)', linkFailure ? `LAN: ${linkFailure.reachability}` : null].filter(Boolean).join(' · ') }
    : reachable ? { tone: 'ok', detail: [`Reachable${latency !== null ? ` · ${latency} ms` : ''}`, loadedText].join(' · '), short: loadedKnown ? `${loadedCount} loaded` : 'Reachable', link: `Reachable${latency !== null ? ` · ${latency} ms` : ''}` }
      : failure ? { tone: 'warn', detail: failure.reachability, short: failure.short, link: failure.reachability }
      : { tone: 'muted', detail: presenceDetail, short: 'Unknown', link: presenceDetail };
  const expected = typeof block?.expectedVerifyModel === 'string' ? block.expectedVerifyModel : null;
  const expectedModel = expected ? listing.find(m => m.id === expected) : null;
  const expectedLoaded = expectedModel?.state === 'loaded' ? true : expectedModel?.state === 'not-loaded' ? false
    : state === 'reachable' && loadedKnown && !expectedModel ? false : null;
  const rows = [
    ['Reachability', linked ? `Reported via the shared folder${Number.isFinite(block.linkAgeSeconds) ? ` (${Math.round(block.linkAgeSeconds + extra)} s old)` : ''}; unsigned file, not verified; LAN reachability unknown` : reachable ? 'Answering' : failure ? failure.reachability : 'Unknown'],
    ['Address', address ? `${address}${via ? ` (${via})` : ''}` : 'Unknown'],
    ['Round trip', latency !== null ? `${latency} ms` : 'Unknown'],
    ['Loaded models', loadedKnown ? [loaded.length ? loaded.map(m => m.id).join(', ') : loadedCount ? null : 'None',
      omitted ? `${omitted} more omitted` : null, unreadable ? `${unreadable} more with an unreadable name` : null].filter(Boolean).join(' · ') : reachable ? 'Not reported by this listing' : 'Unknown'],
    ['Expected verify model', expected ? `${expected}${typeof expectedLoaded === 'boolean' ? (expectedLoaded ? ' · loaded' : ' · not loaded') : ''}` : 'Not recorded'],
    ['Probe age', age !== null ? `${Math.round(age)} s` : 'Unknown'],
    ['Detail', state !== 'unknown' && typeof block?.detail === 'string' ? block.detail.slice(0, 240) : 'Unknown'],
  ];
  return { state, name, reason, presenceDetail, failureTitle: failure?.title ?? null, failureDetail: failure?.detail ?? null,
    reachable, current, age, latency, address, models, loaded, loadedKnown, loadedCount, hiddenLoaded, subtitle, linkSubtitle, linkFailure, configuredName,
    linked, brief: linked ? `SHARE REPORT · ${loadedText.toUpperCase()}` : reachable ? `LAN · ${loadedText.toUpperCase()}` : failure ? failure.brief : 'UNKNOWN',
    satelliteSubtitle: linked ? 'REPORTED ON MAC' : reachable ? 'LISTED ON MAC' : 'RESIDENCY UNKNOWN',
    satelliteDetail: linked ? 'Reported loaded on the Mac' : reachable ? 'Listed loaded by LM Studio' : 'Residency unknown',
    satellites: loaded.slice(0, 2), chip, rows };
}

/** Windows sidebar: select existing map nodes; client identities expand only for model searches. */
export function windowsMapListEntries(nodes, {host = 'mac', query = '', hostname = '', pcSummary = null, paused = false} = {}) {
  if (host !== 'windows' || !Array.isArray(nodes)) return [];
  const search = typeof query === 'string' ? query.trim().toLowerCase() : '';
  const matches = values => values.some(value => typeof value === 'string' && value.toLowerCase().includes(search));
  const sentence = value => typeof value === 'string' && value.trim()
    ? value.toLowerCase().replace(/^./, s => s.toUpperCase()) : 'State unknown';
  const rows = [];
  const hub = nodes.find(n => n?.id === 'runtime' && n.kind === 'runtime');
  if (hub && matches(['this pc', 'windows', 'hub', typeof hostname === 'string' && PEER_NAME.test(hostname) ? hostname : '']))
    rows.push({key: hub.id, title: 'This PC', subtitle: paused ? 'View paused'
      : typeof pcSummary?.detail === 'string' ? pcSummary.detail : 'Local hub',
      tone: !paused && ['muted', 'ok', 'live', 'warn'].includes(pcSummary?.tone) ? pcSummary.tone : 'muted'});
  const route = nodes.find(n => n?.id === 'pipeline' && n.kind === 'pipeline');
  if (route && matches(['nisi', 'inference', 'route'])) rows.push({key: route.id, title: 'Nisi Inference',
    subtitle: `${paused ? 'At pause: ' : ''}${sentence(route.subtitle)}`, tone: 'muted'});
  if (!search) return rows;
  for (const node of nodes) {
    if (node?.kind !== 'client-model' || typeof node.id !== 'string' || typeof node.client?.id !== 'string'
      || !node.id.startsWith(`client-model:${node.client.id}:`)) continue;
    const id = node.clientModel?.id;
    const title = typeof id === 'string' && id.trim() ? friendlyModelName(id) : 'Unknown model';
    if (!matches([id, title])) continue;
    const subtitle = ['RECORDED MODEL', 'SAVED SESSION CHOICE', 'MODEL UNKNOWN'].includes(node.subtitle)
      ? sentence(node.subtitle) : 'Model unknown';
    rows.push({key: node.id, title, subtitle, tone: 'muted', clientId: node.client.id});
  }
  return rows;
}

/** Windows sidebar: project the same validated peer view and satellite order as the map. */
export function windowsMacListEntries(peerView, query = '') {
  const view = peerView && typeof peerView === 'object' && !Array.isArray(peerView) ? peerView : null;
  const search = typeof query === 'string' ? query.trim().toLowerCase() : '';
  const hostname = typeof view?.name === 'string' && PEER_NAME.test(view.name) ? view.name.trim() : '';
  const aliases = ['Mac', 'lan peer', hostname];
  const matches = values => values.some(value => typeof value === 'string' && value.toLowerCase().includes(search));
  const chip = view?.chip;
  const rows = [];
  if (matches(aliases)) rows.push({key: 'mac-peer', title: 'Mac',
    subtitle: typeof chip?.detail === 'string' ? chip.detail : 'LAN state unknown',
    tone: ['muted', 'ok', 'warn'].includes(chip?.tone) ? chip.tone : 'muted'});
  const inventory = view?.current === true && view.reachable === true && ['linked', 'reachable'].includes(view.state);
  if (inventory && Array.isArray(view.satellites)) view.satellites.slice(0, 2).forEach((model, index) => {
    if (!model || model.state !== 'loaded' || typeof model.id !== 'string' || !PEER_MODEL.test(model.id)) return;
    const title = friendlyModelName(model.id);
    if (matches([...aliases, model.id, title])) rows.push({key: `mac-model:${index}`, title,
      subtitle: typeof view.satelliteDetail === 'string' ? view.satelliteDetail : 'Residency unknown',
      tone: view.state === 'linked' ? 'muted' : 'ok'});
  });
  return rows;
}

/** Windows edition only: this PC's own publishing, separate from unsigned peer reports.
 * A fresh outcome describes the latest attempt; only a valid last-success age can say when it published. */
export function windowsSharePublishRow(sources, { feedFresh = false, snapshotAge = 0 } = {}) {
  const label = 'This PC', unknown = [label, 'Publishing state unknown'];
  if (feedFresh !== true || !Number.isFinite(snapshotAge) || snapshotAge < 0 || snapshotAge > 3
    || !Array.isArray(sources)) return unknown;
  const matches = sources.filter(s => s && typeof s === 'object' && !Array.isArray(s) && s.id === 'share-publish');
  if (!matches.length) return [label, 'Publishing off or unknown'];
  if (matches.length !== 1) return unknown;
  const source = matches[0];
  if (source.outcome === 'ok') {
    if (!Number.isFinite(source.ageSeconds) || source.ageSeconds < 0) return unknown;
    const age = source.ageSeconds + snapshotAge;
    if (!Number.isSafeInteger(Math.floor(age))) return unknown;
    return [label, `Published ${Math.floor(age)} s ago`];
  }
  if (source.outcome === 'failed') {
    // Older observers included the destination's name in this prefix.
    const detail = typeof source.detail === 'string'
      ? source.detail.replace(/[\u0000-\u001f\u007f]/g, ' ').trim().slice(0, 240)
        .replace(/^Publishing(?: to [^()]+?)? failed\b\s*/i, '')
        .replace(/\bany previous file is kept\b/i, 'previous file kept') : '';
    return [label, `Publishing failed${detail ? `${detail.startsWith('(') ? ' ' : ' · '}${detail}` : ''}`];
  }
  if (source.outcome === 'pending') return [label, 'First publish pending'];
  return unknown;
}

/** Windows edition: every AGIW instance that published presence in the shared folder (snapshot.peers), for the inspector. */
export function agiwPeersRows(peers, { feedFresh = false, snapshotAge = 0, host = 'mac', now = Date.now() / 1000, source = null } = {}) {
  const extra = Math.max(0, Number.isFinite(snapshotAge) ? snapshotAge : 0);
  const scanKnown = source?.scanComplete === true && ['live','recorded'].includes(source.state)
    && Number.isFinite(source.observedAgeSeconds) && source.observedAgeSeconds >= 0
    && Number.isFinite(snapshotAge) && snapshotAge >= 0 && source.observedAgeSeconds + extra <= SHARE_PEER_FRESH_SECONDS;
  const rows = feedFresh && Array.isArray(peers) ? peers.slice(0, 16).filter(p => p && typeof p.host === 'string'
    && /^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$/.test(p.host)) : [];
  const reports = rows.flatMap(p => {
    if (p.platform === 'linux' && host !== 'windows' && (Object.hasOwn(p, 'schemaVersion') || Object.hasOwn(p, 'observedAt') || Object.hasOwn(p,'observedUnix') || Object.hasOwn(p,'network') || Object.hasOwn(p,'gpusComplete'))) return linuxPeerView(p, {feedFresh, snapshotAge, now}).rows;
    if (!Number.isFinite(p.ageSeconds) || p.ageSeconds < 0 || !Number.isFinite(snapshotAge) || snapshotAge < 0) return [];
    const age = p.ageSeconds + extra;
    const current = p.fresh && age <= SHARE_PEER_FRESH_SECONDS;
    // Only an explicit complete-list signal (the PC edition's modelsComplete) supports a count claim here.
    const residencyKnown = (p.modelsComplete === true || p.loadedListComplete === true) && Array.isArray(p.models) && (p.models.length > 0 || p.loadedListComplete === true) && p.models.length <= 32 && p.models.every(m => m && ['loaded', 'inactive'].includes(m.loadedState));
    // A Linux report reaches the PC only through the Mac's relay (relayedBy "mac"); its age stays the Linux
    // observation's own, so the label says who carried it and never implies the PC saw Linux directly.
    const relayed = p.relayedBy === 'mac';
    const reported = p.verified === true ? 'Linked' : relayed ? 'Relayed by Mac (unverified)' : 'Reported (unverified)';
    return [[p.host, [current ? reported : relayed ? 'Stale · relayed by Mac' : 'Stale', p.platform, p.edition, p.version,
      residencyKnown ? `${p.models.filter(m => m.loadedState === 'loaded').length} loaded${host === 'windows' && !current ? ' at last report' : ''}` : 'Loaded state unknown',
      age < 120 ? `${Math.round(age)} s ago` : age < 7200 ? `${Math.round(age / 60)} min ago` : `${Math.round(age / 3600)} h ago`, p.source].filter(Boolean).join(' · ')]];
  });
  return reports.length ? reports : [['AGIW peers', !feedFresh ? 'Unknown (feed stale)' : source?.reason === 'peers-unreadable' ? 'Unknown (peer folder unreadable)'
      : source?.reason === 'clock-ahead' ? 'Unknown (peer report is future-dated)' : source?.reason === 'report-refused' ? 'Unknown (peer report refused)'
      : source?.reason === 'report-unreadable' ? 'Unknown (peer report unreadable)'
        : source?.reason === 'scan-truncated' ? 'Unknown (peer scan truncated)'
        : scanKnown && Array.isArray(peers) && peers.length === 0 ? 'None has published in the shared folder yet' : 'Unknown (no current peer report available)']];
}

/** Windows edition: every graphics adapter (snapshot.pcGpus). NVIDIA rows carry nvidia-smi temperature and power;
 * other adapters (the AMD card) only Windows counter load and memory. A reading is load on the card from every app,
 * not proof a model is running. */
export function pcAdaptersView(gpus, { feedFresh = false } = {}) {
  const rows = feedFresh && Array.isArray(gpus) ? gpus.slice(0, 8).filter(g => g && typeof g.name === 'string' && GPU_NAME.test(g.name)) : [];
  const num = (v, lo, hi) => typeof v === 'number' && Number.isFinite(v) && v >= lo && v <= hi ? v : null;
  const line = g => {
    const util = num(g.utilizationPercent, 0, 100), used = num(g.memoryUsedMiB, 0, 1048576), total = num(g.memoryTotalMiB, 1, 1048576);
    const temp = num(g.temperatureC, 0, 150), power = num(g.powerW, 0, 2000);
    return [util !== null ? `${Math.round(util)}% busy` : 'load unknown', used !== null && total !== null && used <= total ? `${gib(used)} of ${gib(total)} GB` : null,
      temp !== null ? `${Math.round(temp)} °C` : null, power !== null ? `${Math.round(power)} W` : null].filter(Boolean).join(' · ');
  };
  const known = rows.filter(g => num(g.utilizationPercent, 0, 100) !== null);
  const chipParts = rows.map(g => num(g.utilizationPercent, 0, 100) === null ? 'unknown' : `${Math.round(g.utilizationPercent)}%`);
  return { known: rows.length > 0,
    tile: rows.length ? rows.map(g => `${String(g.name).replace(/^(NVIDIA GeForce|AMD Radeon) /, '')} ${num(g.utilizationPercent, 0, 100) === null ? 'unknown' : `${Math.round(g.utilizationPercent)}%`}`).join(' · ') : 'Unknown',
    chip: rows.length ? `GPU ${chipParts.join('/')}` : null,
    rows: rows.length ? rows.map(g => [g.name, line(g)]) : [['Graphics', feedFresh ? 'No adapter reading' : 'Unknown (feed stale)']] };
}


// Linux bounded peer details share the same inspector entry point.
export function linuxPeerView(peer, {feedFresh = false, snapshotAge = 0, now = Date.now() / 1000} = {}) {
  const count = value => Number.isSafeInteger(value) && value >= 0;
  const metric = value => typeof value === 'number' && Number.isFinite(value) && value >= 0;
  const list = value => Array.isArray(value) && value.every(row => row && typeof row === 'object' && !Array.isArray(row));
  const modelId = value => typeof value === 'string' && value.trim().length > 0 && [...value].length <= 120 && !/[\x00-\x1f\x7f\uD800-\uDFFF]/u.test(value);
  const activityKnown = row => count(row.slotsBusy) && count(row.slotsTotal) && row.slotsTotal > 0
    && row.slotsTotal <= 32 && row.slotsBusy <= row.slotsTotal
    && (row.activity === 'idle' ? row.slotsBusy === 0 : ['busy', 'generating'].includes(row.activity) && row.slotsBusy > 0);
  const unknown = reason => `Unknown (${reason || 'not observed'})`;
  const field = (value, known, reason) => ({text: known ? String(value) : unknown(reason), known});
  const p = peer && typeof peer === 'object' ? peer : {};
  const age = 'observedUnix' in p ? (Number.isFinite(p.observedUnix) ? now - p.observedUnix : NaN)
    : Number.isFinite(p.ageSeconds) && Number.isFinite(snapshotAge) ? p.ageSeconds + snapshotAge : NaN;
  const timestampValid = !('observedAt' in p) || typeof p.observedAt === 'string'
    && Number.isFinite(p.observedUnix) && Number.isFinite(Date.parse(p.observedAt))
    && Math.abs(Date.parse(p.observedAt) / 1000 - p.observedUnix) <= .01;
  const fresh = feedFresh && (!('fresh' in p) || p.fresh === true) && Number.isFinite(snapshotAge)
    && snapshotAge >= 0 && timestampValid && age >= 0 && age <= 10;
  const reason = !fresh ? 'snapshot stale, future or unavailable' : p.reason || 'incomplete observation';
  const models = list(p.models) ? p.models : [];
  const completeModels = list(p.models) && p.modelsComplete === true && count(p.modelsTotal)
    && p.modelsTotal === models.length && models.length <= 32
    && models.every(row => modelId(row.id))
    && new Set(models.map(row => row.id)).size === models.length;
  const knownLoaded = completeModels && models.every(row => ['loaded', 'inactive'].includes(row.loadedState));
  const gpus = list(p.gpus) ? p.gpus : [];
  const completeGpus = list(p.gpus) && p.gpusComplete === true && p.gpusState === 'known' && gpus.length <= 8;
  const net = p.network || {};
  const callersKnown = net.state === 'up' && net.callersState === 'known' && list(net.callers)
    && net.callers.length <= 32 && net.callers.every(row => typeof row.name === 'string'
      && /^[A-Za-z0-9_.+ -]{1,96}$/.test(row.name) && row.name !== 'unknown'
      && ['pair-llamacpp', 'pair-ollama', 'gpu-wrapper'].includes(row.lane)
      && count(row.connections) && row.connections > 0 && row.connections <= 65536);
  const listenersKnown = net.state === 'up' && list(net.listeners) && net.listeners.length <= 32
    && net.listeners.every(row => count(row.localPort) && row.localPort > 0 && row.localPort <= 65535);
  const memoryKnown = metric(p.memory?.availablePercent) && p.memory.availablePercent <= 100;
  const lanes = list(p.lanes) ? p.lanes : [];
  const components = list(p.components) ? p.components : [];
  const fields = {
    health: field(p.health, fresh && ['up', 'down'].includes(p.health), reason),
    modelsTotal: field(models.length, fresh && completeModels, fresh ? p.sourceReasons?.models || reason : reason),
    loaded: field(models.filter(row => row.loadedState === 'loaded').length, fresh && knownLoaded, fresh ? p.sourceReasons?.models || reason : reason),
    gpus: field(gpus.length, fresh && completeGpus, reason),
    memory: field(p.memory?.availablePercent, fresh && memoryKnown, reason),
    memoryLevel: field(p.memory?.level, fresh && memoryKnown && ['ok', 'watch', 'tight', 'critical'].includes(p.memory?.level), reason),
    callers: field(net.callers?.length, fresh && callersKnown,
      fresh ? net.callersReason && net.callersReason !== 'observed' ? net.callersReason : 'caller visibility unavailable or incomplete' : reason),
    listeners: field(net.listeners?.length, fresh && listenersKnown, fresh ? net.reason || reason : reason),
    routes: field(null, false, 'route inventory not observed'),
    activity: field(null, false, 'whole-host activity not observed'),
  };
  const modelLabels = {};
  for (const [index, model] of models.entries()) {
    const unique = models.filter(row => row.id === model.id).length === 1;
    const validId = modelId(model.id);
    const key = validId ? `model:${encodeURIComponent(model.id)}${unique ? '' : `#${index}`}` : `model:invalid-${index}#invalid`;
    modelLabels[key] = validId ? `${model.id}${model.lane ? ` (${model.lane})` : ''}` : 'Unknown model identity';
    const modelReason = !fresh ? reason : !validId ? 'invalid model identity' : !unique ? 'ambiguous model identity' : model.reason || reason;
    fields[`${key}:loaded`] = field(model.loadedState, fresh && unique && modelId(model.id) && ['loaded', 'inactive'].includes(model.loadedState), modelReason);
    fields[`${key}:activity`] = field(model.activity, fresh && model.loadedState === 'loaded'
      && unique && modelId(model.id) && activityKnown(model), modelReason);
    for (const name of ['slotsBusy', 'slotsTotal', 'liveTokensPerSecond']) {
      fields[`${key}:${name}`] = field(model[name], fresh && model.loadedState === 'loaded'
        && unique && modelId(model.id) && activityKnown(model) && metric(model[name])
        && (name !== 'liveTokensPerSecond' || model.activity === 'generating' && model[name] > 0), modelReason);
    }
  }
  for (const lane of lanes) {
    fields[`lane:${lane.id}:health`] = field(lane.health, fresh && ['up', 'down'].includes(lane.health), lane.reason || reason);
    fields[`lane:${lane.id}:activity`] = field(lane.activity, fresh && lane.health === 'up' && activityKnown(lane), lane.reason || reason);
  }
  for (const component of components) {
    fields[`component:${component.id}`] = field(component.health || component.state,
      fresh && ['up', 'down'].includes(component.health || component.state), component.reason || reason);
  }
  for (const [index, gpu] of gpus.entries()) {
    for (const key of ['utilizationPercent', 'memoryUsedMiB', 'memoryTotalMiB', 'temperatureC', 'powerW']) {
      fields[`gpu:${index}:${key}`] = field(gpu[key], fresh && metric(gpu[key]), reason);
    }
  }
  for (const row of list(p.historicalRates) ? p.historicalRates : []) {
    for (const key of ['promptTokensPerSecond', 'generationTokensPerSecond']) {
      fields[`history:${row.role}:${key}`] = field(row[key], fresh && row.kind === 'last-measured'
        && metric(row.observedUnix) && row.observedUnix <= p.observedUnix && metric(row[key]), row.reason || reason);
      if (fields[`history:${row.role}:${key}`].known) fields[`history:${row.role}:${key}`].text += ' (last measured)';
    }
  }
  const labels = {health: 'Health', modelsTotal: 'Model inventory', loaded: 'Loaded models', gpus: 'GPU inventory',
    memory: 'Available memory (%)', memoryLevel: 'Memory availability', callers: 'Callers', listeners: 'Listeners',
    routes: 'Routes', activity: 'Host activity'};
  const details = {loaded: 'Loaded state', activity: 'Activity', slotsBusy: 'Busy slots', slotsTotal: 'Total slots',
    liveTokensPerSecond: 'Tokens/s', health: 'Health', utilizationPercent: 'Utilization (%)', memoryUsedMiB: 'VRAM used (MiB)',
    memoryTotalMiB: 'VRAM capacity (MiB)', temperatureC: 'Temperature (°C)', powerW: 'Power (W)',
    promptTokensPerSecond: 'Prompt tokens/s', generationTokensPerSecond: 'Generation tokens/s'};
  const label = key => {
    if (labels[key]) return labels[key];
    const [kind, id, detail] = key.split(':');
    if (kind === 'component') return `${id} health`;
    return `${kind === 'model' ? modelLabels[`model:${id}`] : kind === 'gpu' ? `GPU ${Number(id) + 1}` : kind === 'history' ? `${id} history` : id} · ${details[detail] || detail}`;
  };
  const rows = Object.entries(fields).map(([key, value]) => [`${p.host || 'Linux'} · ${label(key)}`, value.text]);
  // Caller names are individual observations; totals require complete ownership visibility.
  if (fresh && callersKnown) {
    for (const row of net.callers) rows.push([`${p.host} · caller`, `${row.name} · ${row.lane} · ${row.connections} connections`]);
  }
  for (const lane of lanes) rows.push([`${p.host} · ${lane.id} observation`, fresh ? (lane.reason || 'not observed') : unknown(reason)]);
  return {fresh, fields, rows};
}
