import { WindowLoader } from './windowqueue.js';
import { poll } from './util.js';
import { raw } from './api.js';
const BUFFER_PX = 900;
async function pollWaveform(url, signal) {
    const res = await poll(() => raw(url, { signal }), (r) => r.status !== 202, { every: 1200, tries: 40, immediate: true, signal });
    if (!res)
        throw new Error('waveform took too long');
    if (res.status !== 200)
        throw new Error(`no waveform (${res.status})`);
    return res;
}
async function loadWave({ url }, signal) {
    return asWaveform(await (await pollWaveform(url, signal)).json());
}
export function asWaveform(data) {
    const w = data;
    if (!w || !Array.isArray(w.peaks) || !w.peaks.every((p) => typeof p === 'number') || typeof w.duration !== 'number') {
        throw new Error('the waveform answer was not understood');
    }
    return { peaks: w.peaks, duration: w.duration };
}
const loader = new WindowLoader({ load: loadWave, concurrency: 2, capacity: 48 });
let stopObserving = () => { };
export const peekWave = (key) => loader.peek(key);
export const rememberWave = (key, value) => loader.remember(key, value);
export function stopWatching() {
    stopObserving();
    stopObserving = () => { };
    loader.stop();
}
export function watchAudioRows(rows) {
    stopWatching();
    if (!rows.length || typeof IntersectionObserver === 'undefined')
        return;
    const byEl = new Map(rows.map((r) => [r.el, r]));
    const near = new Set();
    let frame = 0;
    const update = () => {
        frame = 0;
        const mid = window.innerHeight / 2;
        const items = [];
        for (const el of near) {
            if (!el.isConnected)
                continue;
            const r = byEl.get(el);
            const box = el.getBoundingClientRect();
            items.push({ key: r.key, ctx: r, distance: Math.abs(box.top + box.height / 2 - mid) });
        }
        loader.setWanted(items);
    };
    const schedule = () => { if (!frame)
        frame = requestAnimationFrame(update); };
    const io = new IntersectionObserver((entries) => {
        for (const e of entries)
            (e.isIntersecting ? near.add(e.target) : near.delete(e.target));
        schedule();
    }, { rootMargin: `${BUFFER_PX}px 0px` });
    for (const r of rows)
        io.observe(r.el);
    window.addEventListener('scroll', schedule, { passive: true });
    stopObserving = () => {
        io.disconnect();
        window.removeEventListener('scroll', schedule);
        if (frame)
            cancelAnimationFrame(frame);
    };
}
