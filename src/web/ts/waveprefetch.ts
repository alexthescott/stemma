// Prefetching waveforms for the audio files you are scrolling past, so clicking one is instant.
//
// Only the rows in view plus a buffer either side are wanted (see windowqueue.js), so a folder
// of a thousand samples never loads more than a screenful or two, and what you scroll past is
// dropped. Results are kept in a small cache that the audio viewer reads before going to the network.
import { WindowLoader } from './windowqueue.js';
import type { Waveform } from './model.js';

export interface AudioRow { el: HTMLElement; key: string; url: string }

const BUFFER_PX = 900; // about fifteen rows above and below the screen
const sleep = (ms: number, signal: AbortSignal) => new Promise((resolve, reject) => {
  const t = setTimeout(resolve, ms);
  signal.addEventListener('abort', () => { clearTimeout(t); reject(new DOMException('aborted', 'AbortError')); }, { once: true });
});

// 200 = ready, 202 = still being made (ask again), anything else = give up on this one.
async function pollWaveform(url: string, signal: AbortSignal) {
  for (let i = 0; i < 40; i++) {
    const res = await fetch(url, { credentials: 'same-origin', signal });
    if (res.status === 200) return res;
    if (res.status !== 202) throw new Error(`no waveform (${res.status})`);
    await sleep(1200, signal);
  }
  throw new Error('waveform took too long');
}

// Waveform only. The playback copy is deliberately not touched: asking for it makes the server
// transcode, which is only worth doing for a file you open.
async function loadWave({ url }: AudioRow, signal: AbortSignal): Promise<Waveform> {
  const data = await (await pollWaveform(url, signal)).json();
  return { peaks: data.peaks, duration: data.duration };
}

const loader = new WindowLoader({ load: loadWave, concurrency: 2, capacity: 48 });
let stopObserving = () => {};

/** A waveform that is already loaded for this file content, or undefined. */
export const peekWave = (key: string) => loader.peek(key);
/** Keeps a waveform the viewer had to fetch itself, so the next click is instant. */
export const rememberWave = (key: string, value: Waveform) => loader.remember(key, value);

/** Leaves the current folder: cancels everything in flight. */
export function stopWatching() {
  stopObserving();
  stopObserving = () => {};
  loader.stop();
}

/** Watches a folder's audio rows. `rows` is [{ el, key, url }]. Replaces any earlier watch. */
export function watchAudioRows(rows: AudioRow[]) {
  stopWatching();
  if (!rows.length || typeof IntersectionObserver === 'undefined') return;
  const byEl = new Map(rows.map((r) => [r.el, r]));
  const near = new Set<HTMLElement>(); // rows inside the window right now
  let frame = 0;

  const update = () => {
    frame = 0;
    const mid = window.innerHeight / 2;
    const items = [];
    for (const el of near) {
      if (!el.isConnected) continue;
      const r = byEl.get(el)!;
      const box = el.getBoundingClientRect();
      items.push({ key: r.key, ctx: r, distance: Math.abs(box.top + box.height / 2 - mid) });
    }
    loader.setWanted(items);
  };
  const schedule = () => { if (!frame) frame = requestAnimationFrame(update); };

  const io = new IntersectionObserver((entries) => {
    for (const e of entries) (e.isIntersecting ? near.add(e.target as HTMLElement) : near.delete(e.target as HTMLElement));
    schedule();
  }, { rootMargin: `${BUFFER_PX}px 0px` });
  for (const r of rows) io.observe(r.el);
  // Scrolling changes which rows are nearest the middle even when none enter or leave the window.
  window.addEventListener('scroll', schedule, { passive: true });
  stopObserving = () => {
    io.disconnect();
    window.removeEventListener('scroll', schedule);
    if (frame) cancelAnimationFrame(frame);
  };
}
