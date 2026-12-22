import { nodeIsAway, pageId } from './api.js';
const MIN_MS = 1000;
const MAX_MS = 30000;
const PROBE_TIMEOUT_MS = 5000;
let state = { offline: false, nextAt: 0, attempt: 0, probing: false, drive: false };
let timer;
const listeners = new Set();
const emit = () => listeners.forEach((fn) => fn({ ...state }));
export function onConn(fn) {
    listeners.add(fn);
    fn({ ...state });
    return () => listeners.delete(fn);
}
export function backoffMs(n, rand = Math.random) {
    const base = Math.min(MAX_MS, MIN_MS * 2 ** n);
    return Math.round(base * (0.85 + rand() * 0.3));
}
async function reachable() {
    const ctl = new AbortController();
    const t = window.setTimeout(() => ctl.abort(), PROBE_TIMEOUT_MS);
    try {
        const res = await fetch('/api/me', { credentials: 'same-origin', cache: 'no-store', signal: ctl.signal });
        const drive = !!res.headers.get('x-stemma-drive-missing');
        if (drive !== state.drive) {
            state = { ...state, drive };
            emit();
        }
        return !nodeIsAway(res);
    }
    catch {
        return false;
    }
    finally {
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
    if (!state.offline)
        return;
    state = { ...state, probing: true };
    emit();
    if (await reachable()) {
        setOffline(false);
        window.dispatchEvent(new CustomEvent('stemma:reconnected'));
        return;
    }
    state = { ...state, attempt: state.attempt + 1 };
    if (state.offline)
        schedule();
}
function setOffline(offline, drive = false) {
    if (offline === state.offline) {
        if (offline && drive !== state.drive) {
            state = { ...state, drive };
            emit();
        }
        return;
    }
    window.clearTimeout(timer);
    state = { offline, nextAt: 0, attempt: 0, probing: false, drive: offline && drive };
    emit();
    if (offline)
        schedule();
}
export function retryNow() {
    if (state.offline && !state.probing)
        void probe();
}
let started = false;
export function startConn() {
    if (started)
        return;
    started = true;
    window.addEventListener('stemma:node', (e) => {
        const d = e.detail;
        setOffline(!!d.offline, !!d.drive);
    });
    window.addEventListener('offline', () => setOffline(true));
    window.addEventListener('online', () => { if (state.offline)
        retryNow(); });
    document.addEventListener('visibilitychange', () => { if (!document.hidden && state.offline)
        retryNow(); });
}
const GIVE_UP_AFTER = 5;
let source = null;
let wanted = false;
let failures = 0;
let reopen;
let everHeard = false;
let visibilityHooked = false;
let pending;
function changed() {
    window.clearTimeout(pending);
    pending = window.setTimeout(() => window.dispatchEvent(new CustomEvent('stemma:changed')), 250);
}
function open() {
    if (source || !wanted || document.hidden || typeof EventSource === 'undefined')
        return;
    const es = new EventSource('/api/events');
    source = es;
    es.addEventListener('hello', () => {
        const gap = everHeard;
        everHeard = true;
        failures = 0;
        if (gap)
            changed();
    });
    for (const kind of ['sync', 'job']) {
        es.addEventListener(kind, (e) => {
            let from = null;
            try {
                from = JSON.parse(e.data).from;
            }
            catch { }
            if (from !== pageId)
                changed();
        });
    }
    es.onerror = () => {
        if (es.readyState !== EventSource.CLOSED)
            return;
        close();
        failures++;
        if (failures <= GIVE_UP_AFTER)
            reopen = window.setTimeout(open, backoffMs(failures + 1));
    };
}
function close() {
    window.clearTimeout(reopen);
    source?.close();
    source = null;
}
export function startEvents() {
    if (wanted)
        return;
    wanted = true;
    failures = 0;
    everHeard = false;
    open();
    if (visibilityHooked)
        return;
    visibilityHooked = true;
    document.addEventListener('visibilitychange', () => {
        if (!wanted)
            return;
        if (document.hidden)
            close();
        else {
            failures = 0;
            open();
        }
    });
}
export function stopEvents() {
    wanted = false;
    close();
}
