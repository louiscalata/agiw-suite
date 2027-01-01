import {fleetState, localBusyCount, slotCurrent} from './fleet-state.mjs';

// The only transport owner for snapshot, inference and SSE. Browser receive time
// diagnoses transport; only producer timestamps can renew an observation.
const finite = Number.isFinite;
const FUTURE_CLOCK_TOLERANCE_SECONDS = 2;
// Saturate diagnostic magnitude at one day; untrusted producer clocks can be huge.
const MAX_DIAGNOSTIC_SECONDS_AHEAD = 86400;
const stamp = value => typeof value === 'string' && /(?:Z|[+-]\d{2}:?\d{2})$/i.test(value)
  && finite(Date.parse(value)) ? Date.parse(value) / 1000 : finite(value) ? value : null;
export const feedAge = (data, now) => {
  const at = data?.fullSampledAt ?? data?.sampledAt;
  return finite(at) ? now - at : NaN;
};
export const validSnapshot = data => Boolean(data) && data.schemaVersion === 1
  && Array.isArray(data.models) && Array.isArray(data.sources) && finite(data.sampledAt);
export const streamBackoff = attempt => Math.min(30000, 5000 * 2 ** Math.min(3, Math.max(0, Math.floor(Number(attempt)) || 0)));
const validInference = data => Boolean(data) && Array.isArray(data.nodes) && !data.error && stamp(data.observedAt) !== null;
const documentTime = (kind, data) => kind === 'snapshot' ? data?.sampledAt : stamp(data?.observedAt);
const diagnostics = data => (Array.isArray(data?.collectorDiagnostics) ? data.collectorDiagnostics : [])
  .filter(row => row && typeof row.stage === 'string' && /^[a-z0-9_-]{1,64}$/.test(row.stage)
    && typeof row.code === 'string' && /^[a-z0-9_-]{1,64}$/.test(row.code)
    && finite(row.failedAt) && finite(new Date(row.failedAt * 1000).getTime()))
  .slice(-16).map(row => ({stage: row.stage, code: row.code, failedAt: row.failedAt}));

export function projectEvidence(data, now, fresh = true) {
  if (!data) return null;
  const contract = fleetState(data, {now, fresh});
  const view = contract ? {...data, fleetState: contract} : {...data};
  if (Array.isArray(data.machines)) view.machines = data.machines.map(row => {
    if (row?.busyCount == null) return row;
    if (!slotCurrent(row, now)) return {...row, busyCount: null};
    return row.trust === 'local' ? {...row, busyCount: localBusyCount(data, row, now)} : row;
  });
  return view;
}

// Catalog rows and CLI instances can describe the same installed model.
export function localModelCounts(snapshot) {
  if (!Array.isArray(snapshot?.models) || snapshot.inventoryComplete === false) return null;
  const {localInstanceObservations: isolated = []} = snapshot;
  if (!Array.isArray(isolated)) return null;
  const current = row => row.ageSeconds === undefined || (finite(row.ageSeconds) && row.ageSeconds >= 0 && row.ageSeconds <= 3);
  if (Array.isArray(snapshot.sources) && snapshot.sources.some(source => ['lmstudio-api', 'lms-ps'].includes(source?.id)
      && (source.modelsComplete === false || (source.state === 'live' && !current(source))))) return null;
  // Installed models come from the catalog. A live resident list alone cannot prove the count.
  if (Array.isArray(snapshot.sources) && (snapshot.host == null || snapshot.host === 'mac')) {
    const catalog = snapshot.sources.find(source => source?.id === 'lmstudio-api');
    if (!catalog || catalog.state !== 'live' || catalog.modelsComplete === false || !current(catalog)) return null;
  }
  const facts = snapshot.fleetState?.facts;
  const fact = Array.isArray(facts) && facts.find(item => item?.scope === 'machine' && item.evidence?.trust === 'local');
  if (fact && (fact.lastKnown || fact.state !== 'reported' || fact.completeness !== 'complete')) return null;
  const machines = Array.isArray(snapshot.machines) ? snapshot.machines : [];
  const local = fact?.evidence ?? machines.find(item => item?.trust === 'local');
  const installed = new Set(), loaded = new Set();
  for (const row of [...snapshot.models, ...isolated]) {
    if (row?.host && row.host !== (snapshot.host || 'mac')) continue;
    const key = row?.modelKey || row?.id;
    if (typeof key !== 'string' || !key.trim() || typeof row.loaded !== 'boolean' || !current(row) || ['stale', 'unknown'].includes(row.state)
        || (row.inventoryComplete === false && row.representedByInstances !== true)) return null;
    installed.add(key);
    if (row.loaded) loaded.add(key);
  }
  const count = local ? local.loadedCount : loaded.size;
  if (local && (local.state !== 'up' || !current(local) || local.modelsComplete !== true || !Number.isSafeInteger(count)
      || count < loaded.size || count > installed.size)) return null;
  return {installed: installed.size, loaded: count, busy: localBusyCount(snapshot, local)};
}

export function createMonitorStore(options = {}) {
  const fetcher = options.fetch ?? globalThis.fetch?.bind(globalThis);
  const Source = Object.hasOwn(options, 'EventSource') ? options.EventSource : globalThis.EventSource;
  const now = options.now ?? (() => Date.now() / 1000);
  const later = options.setTimeout ?? globalThis.setTimeout;
  const cancel = options.clearTimeout ?? globalThis.clearTimeout;
  const deadlineMs = options.deadlineMs ?? 1800;
  const silentMs = options.silentMs ?? 4000;
  const pollMs = options.pollMs ?? 1000;
  const inferenceMs = options.inferenceMs ?? 2000;
  const ageMs = options.ageMs ?? 1000;
  const listeners = new Set();
  const channels = Object.fromEntries(['snapshot', 'inference'].map(kind => [kind,
    {data: null, receivedAt: null, error: null, collector: [], request: null, timer: null, enabled: false}]));
  let source = null, watchdog = null, retry = null, ageTimer = null, attempt = 0;
  let stopped = false, polling = false, streamReady = false, consumerError = null;

  function getState() {
    const time = now();
    const status = kind => {
      const channel = channels[kind];
      const at = stamp(channel.data?.observedAt);
      const ageSeconds = kind === 'snapshot' ? feedAge(channel.data, time)
        : at !== null ? time - at : NaN;
      return {available: channel.data !== null, receivedAt: channel.receivedAt,
        ageSeconds: finite(ageSeconds) ? ageSeconds : null,
        fresh: finite(ageSeconds) && ageSeconds >= -FUTURE_CLOCK_TOLERANCE_SECONDS && ageSeconds <= (kind === 'snapshot' ? 3 : 30),
        error: channel.error};
    };
    const snapshotStatus = status('snapshot'), inferenceStatus = status('inference');
    return {snapshot: projectEvidence(channels.snapshot.data, time, snapshotStatus.fresh && !snapshotStatus.error),
      inference: projectEvidence(channels.inference.data, time, inferenceStatus.fresh && !inferenceStatus.error),
      snapshotStatus, inferenceStatus,
      transport: {streaming: source !== null && streamReady, connecting: source !== null && !streamReady, polling},
      diagnostics: [...channels.snapshot.collector, ...channels.inference.collector,
        ...Object.values(channels).map(channel => channel.error).filter(Boolean), ...(consumerError ? [consumerError] : [])]};
  }
  function deliver(listener, state) {
    try { listener(state); }
    catch (_) { consumerError = {stage: 'consumer', code: 'render_failed', failedAt: now()}; }
  }
  function emit() {
    if (stopped) return;
    const state = getState();
    // One broken view must not strand the refresh promise or the ageing timer.
    for (const listener of listeners) deliver(listener, state);
  }
  function fail(kind, stage, code) {
    channels[kind].error = {stage, code, failedAt: now()};
    emit();
  }
  function accept(kind, data) {
    const channel = channels[kind];
    const at = documentTime(kind, data), before = documentTime(kind, channel.data);
    const time = now();
    if (at !== null && at > time + FUTURE_CLOCK_TOLERANCE_SECONDS) {
      channel.error = {stage: `${kind}_clock`, code: 'clock_skew', failedAt: time,
        secondsAhead: Math.min(MAX_DIAGNOSTIC_SECONDS_AHEAD, at - time)};
      return 'clock_skew';
    }
    // A late/older response cannot roll back the accepted evidence clock.
    // A previous stamp beyond the future-clock tolerance is not a usable baseline.
    if (channel.data && at !== null && before !== null && at < before
        && !(before > time + FUTURE_CLOCK_TOLERANCE_SECONDS)) return 'older';
    channel.collector = diagnostics(data);
    channel.data = data;
    channel.receivedAt = time;
    channel.error = null;
    return 'accepted';
  }
  function clearRequest(kind) {
    const request = channels[kind].request;
    if (request) request.cancel();
  }
  function schedule(kind, delay) {
    const channel = channels[kind];
    cancel(channel.timer);
    if (!stopped && channel.enabled && (kind !== 'snapshot' || polling))
      channel.timer = later(() => { channel.timer = null; refresh(kind); }, delay);
  }
  function refresh(kind = 'snapshot') {
    if (!channels[kind]) throw new Error('Unknown monitor channel');
    const channel = channels[kind];
    if (stopped) return Promise.resolve();
    if (channel.request) return channel.request.promise;
    cancel(channel.timer); channel.timer = null;
    const controller = new AbortController();
    let finish, timer;
    const request = {promise: new Promise(resolve => { finish = resolve; }), cancel: null};
    const complete = (data, code, cancelled = false) => {
      if (channel.request !== request) return;
      channel.request = null;
      cancel(timer);
      if (!cancelled && !stopped) {
        if (code) fail(kind, `${kind}_request`, code);
        else { accept(kind, data); emit(); }
        schedule(kind, kind === 'snapshot' ? pollMs : inferenceMs);
      }
      finish();
    };
    request.cancel = () => { complete(null, null, true); controller.abort(); };
    channel.request = request;
    // Releasing ownership does not depend on fetch respecting AbortSignal. Both
    // headers and JSON decoding share this deadline; late completions are ignored.
    timer = later(() => { complete(null, 'deadline'); controller.abort(); }, deadlineMs);
    (async () => {
      try {
        const response = await fetcher(`/api/${kind}`, {cache: 'no-store', headers: {Accept: 'application/json'}, signal: controller.signal});
        if (channel.request !== request) return;
        const data = await response.json();
        if (channel.request !== request) return;
        // Until a document is accepted, a refused reply is the only carrier of
        // startup collector failures. Afterwards only accepted documents own them.
        if (channel.data === null && diagnostics(data).length) channel.collector = diagnostics(data);
        if (!response.ok) { complete(null, `http_${Number.isInteger(response.status) ? response.status : 'error'}`); return; }
        if (!(kind === 'snapshot' ? validSnapshot(data) : validInference(data))) { complete(null, 'malformed'); return; }
        complete(data);
      } catch (_) { complete(null, 'unavailable'); }
    })();
    return request.promise;
  }
  function startPolling() {
    if (!channels.snapshot.enabled || stopped) return;
    polling = true;
    refresh('snapshot');
  }
  function closeStream() {
    const previous = source; source = null;
    streamReady = false;
    cancel(watchdog); watchdog = null;
    previous?.close();
  }
  function streamFailed(code) {
    closeStream();
    // accept() already supplied the producer-clock stage and bounded amount.
    if (code === 'clock_skew') emit();
    else fail('snapshot', 'stream', code);
    startPolling();
    cancel(retry);
    if (typeof Source === 'function' && !stopped)
      retry = later(openStream, streamBackoff(attempt++));
  }
  function armWatchdog() {
    cancel(watchdog);
    watchdog = later(() => streamFailed('silent'), silentMs);
  }
  function openStream() {
    cancel(retry); retry = null;
    if (stopped || !channels.snapshot.enabled) return;
    if (typeof Source !== 'function') { startPolling(); return; }
    closeStream();
    let next;
    try { next = new Source('/api/stream'); }
    catch (_) { streamFailed('unavailable'); return; }
    source = next;
    next.addEventListener('snapshot', event => {
      if (source !== next || stopped) return;
      let data;
      try { data = JSON.parse(event.data); } catch (_) { streamFailed('malformed'); return; }
      if (!validSnapshot(data)) { streamFailed('malformed'); return; }
      const result = accept('snapshot', data);
      if (result === 'older') return;
      if (result === 'clock_skew') { streamFailed(result); return; }
      // Keep fallback through the handshake. Only a valid message may take
      // ownership; an open TCP connection alone is not a working snapshot feed.
      streamReady = true;
      polling = false;
      cancel(channels.snapshot.timer); channels.snapshot.timer = null;
      clearRequest('snapshot');
      attempt = 0;
      armWatchdog();
      emit();
    });
    next.addEventListener('error', () => { if (source === next) streamFailed('unavailable'); });
    armWatchdog();
    startPolling();
    emit();
  }
  function age() {
    if (stopped) return;
    emit();
    if (!stopped) ageTimer = later(age, ageMs);
  }
  return {
    getState, refresh,
    subscribe(listener) { listeners.add(listener); deliver(listener, getState()); return () => listeners.delete(listener); },
    start({snapshot = false, inference = false} = {}) {
      if (stopped) return;
      if (ageTimer === null) ageTimer = later(age, ageMs);
      if (snapshot && !channels.snapshot.enabled) { channels.snapshot.enabled = true; openStream(); }
      if (inference && !channels.inference.enabled) { channels.inference.enabled = true; refresh('inference'); }
    },
    destroy() {
      stopped = true; closeStream(); cancel(retry); cancel(ageTimer);
      for (const kind of Object.keys(channels)) { cancel(channels[kind].timer); clearRequest(kind); }
      listeners.clear();
    },
  };
}

let singleton;
export function getMonitorStore() { return singleton ??= createMonitorStore(); }
