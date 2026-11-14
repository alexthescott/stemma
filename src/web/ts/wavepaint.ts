// How the waveform looks: bars on a canvas, in the page's ink, with the unplayed part dithered.
// Nothing here knows about audio or input; it is given what to show and draws it.
import { visibleBars } from './wavemath.js';

export const BAR_PX = 2; // CSS pixels per bar
const FOLLOW_AT = 0.35; // where the playhead sits while zoomed-in playback scrolls the waveform

// A 50% Bayer (ordered) dither tile in `color`, one CSS pixel per cell, so 1px bars read as a
// lighter tone of the ink rather than a different color.
const BAYER4 = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
function ditherPattern(ctx: CanvasRenderingContext2D, color: string) {
  const tile = document.createElement('canvas');
  tile.width = tile.height = 4;
  const g = tile.getContext('2d')!;
  g.fillStyle = color;
  for (let y = 0; y < 4; y++) for (let x = 0; x < 4; x++) if (BAYER4[y][x] < 8) g.fillRect(x, y, 1, 1);
  return ctx.createPattern(tile, 'repeat')!;
}

/** Whole bars that fit across `width` CSS pixels. */
export const barsAcross = (width: number) => Math.max(1, Math.floor((width || 600) / BAR_PX));

/** Where the window should sit while zoomed-in playback scrolls: the playhead keeps FOLLOW_AT
 *  across the view and the waveform passes beneath it, moving in whole bars so they keep their shape. */
export function followPlayhead(viewStart: number, viewLen: number, progress: number, peakCount: number, bars: number) {
  if (progress <= viewStart + viewLen * FOLLOW_AT && progress >= viewStart) return viewStart;
  const nb = Math.max(1, Math.min(bars, Math.ceil(viewLen * peakCount)));
  const step = viewLen / nb;
  return Math.round((progress - viewLen * FOLLOW_AT) / step) * step;
}

export interface WaveFrame {
  peaks: number[];
  viewStart: number;
  viewLen: number;
  /** The playhead, as a fraction of the file. */
  progress: number;
  /** Whether the file's length is known (no playhead without it). */
  hasDuration: boolean;
  status: string;
}

export interface PlaceholderFrame { loading: boolean; status: string }

export function createPainter(canvas: HTMLCanvasElement) {
  const style = getComputedStyle(document.documentElement);
  const color = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback;
  // The unplayed part is drawn as a 50% ordered dither of the ink, like the rest of the UI.
  let dither: { color: string; ctx: CanvasRenderingContext2D; pattern: CanvasPattern } | null = null;
  const ditherFill = (ctx: CanvasRenderingContext2D, ink: string) => {
    if (!dither || dither.color !== ink || dither.ctx !== ctx) dither = { color: ink, ctx, pattern: ditherPattern(ctx, ink) };
    return dither.pattern;
  };
  /** Under reduced motion the placeholder is a still, uneven shape. */
  const still = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;

  /** Sizes the canvas for the screen and clears it. */
  function begin() {
    const dpr = window.devicePixelRatio || 1;
    const w = canvas.clientWidth || 600, hgt = canvas.clientHeight || 160;
    // Assigning width/height reallocates the bitmap, so only do it when the size really changed.
    if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(hgt * dpr)) {
      canvas.width = w * dpr;
      canvas.height = hgt * dpr;
    }
    const ctx = canvas.getContext('2d')!;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, hgt);
    return { ctx, w, hgt };
  }

  function drawStatus(ctx: CanvasRenderingContext2D, w: number, hgt: number, text: string) {
    if (!text) return;
    ctx.fillStyle = color('--muted', '#666');
    ctx.font = `600 14px ${getComputedStyle(canvas).fontFamily}`;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText(text, w / 2, hgt / 2 - 18);
  }

  /** One bar per BAR_PX of canvas, each the loudest peak in its slice of the window. */
  function wave({ ctx, w, hgt }: { ctx: CanvasRenderingContext2D; w: number; hgt: number }, f: WaveFrame) {
    const levels = visibleBars(f.peaks, f.viewStart, f.viewLen, barsAcross(canvas.clientWidth));
    const bars = levels.length;
    const pitch = w / bars;
    const played = color('--accent', '#ff4a1c');
    ctx.imageSmoothingEnabled = false;
    const unplayed = ditherFill(ctx, color('--wave', '#0d0d0d'));
    const trackH = f.viewLen < 1 ? 5 : 0; // room for the position strip when zoomed
    const usable = hgt - trackH;
    const drawBars = (fill: string | CanvasPattern) => {
      ctx.fillStyle = fill;
      for (let i = 0; i < bars; i++) {
        const barH = Math.max(2, levels[i] * usable);
        ctx.fillRect(i * pitch, (usable - barH) / 2, Math.max(1, pitch - 1), barH);
      }
    };
    drawBars(unplayed);
    // The played part is cut exactly at the playhead, not at the nearest bar.
    const playX = Math.max(0, Math.min(w, ((f.progress - f.viewStart) / f.viewLen) * w));
    if (playX > 0) {
      ctx.save();
      ctx.beginPath();
      ctx.rect(0, 0, playX, hgt);
      ctx.clip();
      ctx.clearRect(0, 0, playX, hgt); // don't let the unplayed dither show through at bar edges
      drawBars(played);
      ctx.restore();
    }
    // Playhead: a solid ink line, while it is inside the window.
    if (f.hasDuration && f.progress >= f.viewStart && f.progress <= f.viewStart + f.viewLen) {
      ctx.fillStyle = color('--text', '#000');
      ctx.fillRect(Math.min(w - 2, playX), 0, 2, usable);
    }
    // When zoomed, a thin strip shows which part of the whole file this is.
    if (trackH) {
      ctx.fillStyle = unplayed;
      ctx.globalAlpha = 0.35;
      ctx.fillRect(0, hgt - 3, w, 3);
      ctx.globalAlpha = 1;
      ctx.fillStyle = color('--text', '#000');
      ctx.fillRect(f.viewStart * w, hgt - 3, Math.max(4, f.viewLen * w), 3);
    }
    drawStatus(ctx, w, hgt, f.status);
  }

  // A flat, faint line with the status over it: the same size as the real thing. While the waveform
  // is on its way, a soft swell of bars travels along it so the wait reads as work in progress, not
  // a dead player.
  function placeholder({ ctx, w, hgt }: { ctx: CanvasRenderingContext2D; w: number; hgt: number }, f: PlaceholderFrame) {
    ctx.fillStyle = color('--wave', '#9a9a9a');
    const n = barsAcross(canvas.clientWidth), pitch = w / n;
    const t = still ? 0 : performance.now() / 700;
    for (let i = 0; i < n; i++) {
      // Two slow waves of different length, so the swell never repeats exactly.
      const swell = f.loading ? (Math.sin(i / 9 - t) + Math.sin(i / 23 - t * 0.6) + 2) / 4 : 0;
      const bar = 4 + swell * Math.min(hgt * 0.4, 60);
      ctx.globalAlpha = f.loading ? 0.25 + swell * 0.35 : 0.35;
      ctx.fillRect(i * pitch, (hgt - bar) / 2, Math.max(1, pitch - 1), bar);
    }
    ctx.globalAlpha = 1;
    drawStatus(ctx, w, hgt, f.status);
  }

  return { begin, wave, placeholder, still };
}
