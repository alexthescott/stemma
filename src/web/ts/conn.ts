import { pageId } from './api.js';
// While api.ts reports the node down (`stemma:node`), ask again at 1 s, 2 s, 4 s ... 30 s so the
// page recovers without a reload.

/** `drive`: the node answers, but says its store's drive is not connected. */
export type ConnState = { offline: boolean; nextAt: number; attempt: number; probing: boolean; drive: boolean };

const MIN_MS = 1000;
const MAX_MS = 30000;
const PROBE_TIMEOUT_MS = 5000;

let state: ConnState = { offline: false, nextAt: 0, attempt: 0, probing: false, drive: false };
let timer: number | undefined;
const listeners = new Set<(s: ConnState) => void>();

const emit = () => listeners.forEach((fn) => fn({ ...state }));

export function onConn(fn: (s: ConnState) => void): () => void {
  listeners.add(fn);
  fn({ ...state });
  return () => listeners.delete(fn);
}

export const connState = (): ConnState => ({ ...state });

/** `n` counts from 0; the jitter keeps tabs from knocking together. */
export function backoffMs(n: number, rand: () => number = Math.random): number {
  const base = Math.min(MAX_MS, MIN_MS * 2 ** n);
  return Math.round(base * (0.85 + rand() * 0.3));
}

// A 401 means the node answers (the login wall is the node talking). Only a network failure, a
// timeout, or this computer's server saying the node is gone counts as down.
async function reachable(): Promise<boolean> {
  const ctl = new AbortController();
  const t = window.setTimeout(() => ctl.abort(), PROBE_TIMEOUT_MS);
  try {
    const res = await fetch('/api/me', { credentials: 'same-origin', cache: 'no-store', signal: ctl.signal });
    const drive = !!res.headers.get('x-stemma-drive-missing');
    if (drive !== state.drive) { state = { ...state, drive }; emit(); }
    return !(res.status === 503 || res.headers.get('x-stemma-offline'));
  } catch {
    return false;
  } finally {
    window.clearTimeout(t);
  }
}

function schedule() {
  window.clearTimeout(timer);
  const wait = backoffMs(state.attempt);
  state = { ...state, nextAt: Date.now() + wait, probing: false };
  emit();
  timer = window.setTimeout(probe, wait);
}

async function probe() {
  window.clearTimeout(timer);
  if (!state.offline) return;
  state = { ...state, probing: true };
  emit();
  if (await reachable()) {
    setOffline(false);
    window.dispatchEvent(new CustomEvent('stemma:reconnected'));
    return;
  }
  state = { ...state, attempt: state.attempt + 1 };
  if (state.offline) schedule();
}

function setOffline(offline: boolean, drive = false) {
  if (offline === state.offline) {
    if (offline && drive !== state.drive) { state = { ...state, drive }; emit(); }
    return;
  }
  window.clearTimeout(timer);
  state = { offline, nextAt: 0, attempt: 0, probing: false, drive: offline && drive };
  emit();
  if (offline) schedule();
}

export function retryNow() {
  if (state.offline && !state.probing) void probe();
}

let started = false;
/** Safe to call more than once. */
export function startConn() {
  if (started) return;
  started = true;
  window.addEventListener('stemma:node', (e) => {
    const d = (e as CustomEvent<{ offline: boolean; drive?: boolean }>).detail;
    setOffline(!!d.offline, !!d.drive);
  });
  // The browser knows the network is gone before any request fails; and when it returns, look at once.
  window.addEventListener('offline', () => setOffline(true));
  window.addEventListener('online', () => { if (state.offline) retryNow(); });
  // A hidden tab waited out its countdown on a throttled timer; look as soon as it is seen again.
  document.addEventListener('visibilitychange', () => { if (!document.hidden && state.offline) retryNow(); });
}

// An event holds no data (server/events.rs), so a missed one costs nothing: every (re)connect
// makes the page look again anyway. A hidden tab closes the stream and reopens it on return.

const GIVE_UP_AFTER = 5;
let source: EventSource | null = null;
let wanted = false;
let failures = 0;
let reopen: number | undefined;
let heardAt = 0;
let everHeard = false;
let visibilityHooked = false;
let pending: number | undefined;

export const streamLive = () => !!source && source.readyState === EventSource.OPEN && heardAt > 0;

// Several events close together (a change often brings a job event) make one "changed".
function changed() {
  window.clearTimeout(pending);
  pending = window.setTimeout(() => window.dispatchEvent(new CustomEvent('stemma:changed')), 250);
}

function open() {
  if (source || !wanted || document.hidden || typeof EventSource === 'undefined') return;
  const es = new EventSource('/api/events');
  source = es;
  es.addEventListener('hello', () => {
    // After a gap, whatever happened in it is unknown: look again.
    const gap = everHeard;
    everHeard = true;
    failures = 0;
    heardAt = Date.now();
    if (gap) changed();
  });
  // What this page itself changed it already knows: only other pages' work counts.
  for (const kind of ['sync', 'job']) {
    es.addEventListener(kind, (e) => {
      let from: unknown = null;
      try { from = JSON.parse((e as MessageEvent<string>).data).from; } catch { /* not ours to read */ }
      if (from !== pageId) changed();
    });
  }
  es.onerror = () => {
    heardAt = 0;
    // The browser retries a dropped stream by itself. A refusal (signed out, no such stream on a
    // sync-only server) closes it for good: ask again a few times, slowly, then stop.
    if (es.readyState !== EventSource.CLOSED) return;
    close();
    failures++;
    if (failures <= GIVE_UP_AFTER) reopen = window.setTimeout(open, backoffMs(failures + 1));
  };
}

function close() {
  window.clearTimeout(reopen);
  source?.close();
  source = null;
  heardAt = 0;
}

/** Safe to call again. */
export function startEvents() {
  if (wanted) return;
  wanted = true;
  failures = 0;
  everHeard = false;
  open();
  if (visibilityHooked) return;
  visibilityHooked = true;
  document.addEventListener('visibilitychange', () => {
    if (!wanted) return;
    if (document.hidden) close();
    else { failures = 0; open(); }
  });
}

export function stopEvents() {
  wanted = false;
  close();
}
