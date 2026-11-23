import { pageId } from './api.js';
// Connection state for the page: is the node answering, and when do we look again?
//
// api.ts reports every failure to reach the node as a `stemma:node` event. While it is down this
// module asks again on its own (1 s, 2 s, 4 s ... up to 30 s) so the page recovers without a
// reload, and says when the next look is. "Retry now" skips the wait.

export type ConnState = { offline: boolean; nextAt: number; attempt: number; probing: boolean };

const MIN_MS = 1000;
const MAX_MS = 30000;
const PROBE_TIMEOUT_MS = 5000;

let state: ConnState = { offline: false, nextAt: 0, attempt: 0, probing: false };
let timer: number | undefined;
const listeners = new Set<(s: ConnState) => void>();

const emit = () => listeners.forEach((fn) => fn({ ...state }));

/** Hear every change of state. Returns a function that stops listening. */
export function onConn(fn: (s: ConnState) => void): () => void {
  listeners.add(fn);
  fn({ ...state });
  return () => listeners.delete(fn);
}

export const connState = (): ConnState => ({ ...state });

/** Wait before attempt `n` (0 for the first), with a little jitter so tabs do not knock together. */
export function backoffMs(n: number, rand: () => number = Math.random): number {
  const base = Math.min(MAX_MS, MIN_MS * 2 ** n);
  return Math.round(base * (0.85 + rand() * 0.3));
}

// Whether the node answers. A 401 still means it does: the login wall is the node talking. Only a
// network failure, a timeout, or this computer's server saying the node is gone counts as down.
async function reachable(): Promise<boolean> {
  const ctl = new AbortController();
  const t = window.setTimeout(() => ctl.abort(), PROBE_TIMEOUT_MS);
  try {
    const res = await fetch('/api/me', { credentials: 'same-origin', cache: 'no-store', signal: ctl.signal });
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

function setOffline(offline: boolean) {
  if (offline === state.offline) return;
  window.clearTimeout(timer);
  state = { offline, nextAt: 0, attempt: 0, probing: false };
  emit();
  if (offline) schedule();
}

/** Look now instead of waiting out the countdown. */
export function retryNow() {
  if (state.offline && !state.probing) void probe();
}

let started = false;
/** Begin following the page's connection. Safe to call more than once. */
export function startConn() {
  if (started) return;
  started = true;
  window.addEventListener('stemma:node', (e) => setOffline(!!(e as CustomEvent<{ offline: boolean }>).detail.offline));
  // The browser knows the network is gone before any request fails; and when it returns, look at once.
  window.addEventListener('offline', () => setOffline(true));
  window.addEventListener('online', () => { if (state.offline) retryNow(); });
  // A hidden tab waited out its countdown on a throttled timer; look as soon as it is seen again.
  document.addEventListener('visibilitychange', () => { if (!document.hidden && state.offline) retryNow(); });
}

// ---- the event stream ----
//
// The node says "something changed" (see server/events.rs) and the page looks again, instead of
// waiting for a focus. An event holds no data, so a missed one costs nothing: on every (re)connect
// the page is told to look again anyway. A hidden tab closes the stream and opens it on return.

const GIVE_UP_AFTER = 5;
let source: EventSource | null = null;
let wanted = false;
let failures = 0;
let reopen: number | undefined;
let heardAt = 0;
let everHeard = false;
let visibilityHooked = false;
let pending: number | undefined;

/** Whether the stream is open and has said hello. */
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

/** Listen for changes while signed in. Safe to call again. */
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

/** Stop listening (signed out). */
export function stopEvents() {
  wanted = false;
  close();
}
