// What the person can do to a waveform: click to seek, drag to pan, scroll or pinch to zoom, and
// the keys. It changes the view's window and asks the player to do the rest.

const DRAG_PX = 4; // movement before a press counts as a pan instead of a click

/** The visible window, as fractions of the whole file, and whether a drag is panning it. */
export interface WaveView { start: number; len: number; dragging: boolean }

export interface WaveInputHooks {
  signal: AbortSignal;
  ready: () => boolean;
  maxZoom: () => number;
  clamp: () => void;
  draw: () => void;
  /** Zoom by `factor` keeping the point at `anchor` under `ratio` (0..1 across the canvas). */
  zoomAt: (factor: number, anchor: number, ratio: number) => void;
  /** Zoom around the playhead (or the middle of the view). */
  zoomCentered: (factor: number) => void;
  fit: () => void;
  /** Seek to a position given as a fraction of the visible window. */
  seekInView: (ratio: number) => void;
  skip: (seconds: number) => void;
  /** Arrow keys skip this many seconds, but never more than a tenth of a short clip. */
  stepFor: (seconds: number) => number;
  togglePlay: () => void;
}

export function attachWaveInput(canvas: HTMLCanvasElement, view: WaveView, hooks: WaveInputHooks) {
  const on = (ev: string, fn: (e: any) => void, opts?: AddEventListenerOptions) => canvas.addEventListener(ev, fn, { signal: hooks.signal, ...opts });
  const width = () => canvas.clientWidth || 600;
  const xRatio = (ev: MouseEvent) => {
    const rect = canvas.getBoundingClientRect();
    return Math.min(1, Math.max(0, (ev.clientX - rect.left) / rect.width));
  };

  // Not tied to the abort signal: the keys belong to the canvas, which goes with the view.
  canvas.addEventListener('keydown', (ev) => {
    if (!hooks.ready()) return;
    const handled = (fn: () => void) => { fn(); ev.preventDefault(); };
    if (ev.key === 'ArrowLeft') handled(() => hooks.skip(-hooks.stepFor(5)));
    else if (ev.key === 'ArrowRight') handled(() => hooks.skip(hooks.stepFor(5)));
    else if (ev.key === ' ') handled(hooks.togglePlay);
    else if (ev.key === '+' || ev.key === '=') handled(() => hooks.zoomCentered(2));
    else if (ev.key === '-' || ev.key === '_') handled(() => hooks.zoomCentered(0.5));
    else if (ev.key === '0') handled(hooks.fit);
  });

  // Press and release seeks; press, drag and release pans (when zoomed in).
  let press: { x: number; start: number; moved: boolean } | null = null;
  on('pointerdown', (ev: PointerEvent) => {
    if (!hooks.ready()) return;
    press = { x: ev.clientX, start: view.start, moved: false };
    canvas.setPointerCapture?.(ev.pointerId);
  });
  on('pointermove', (ev: PointerEvent) => {
    if (!press) return;
    const dx = ev.clientX - press.x;
    if (!press.moved && Math.abs(dx) < DRAG_PX) return;
    if (view.len >= 1) return; // nothing to pan
    press.moved = true;
    view.dragging = true;
    view.start = press.start - (dx / width()) * view.len;
    hooks.clamp();
    hooks.draw();
  });
  const release = (ev: PointerEvent, cancelled: boolean) => {
    if (!press) return;
    const wasClick = !press.moved && !cancelled;
    press = null;
    view.dragging = false;
    if (wasClick) hooks.seekInView(xRatio(ev));
  };
  on('pointerup', (ev) => release(ev, false));
  on('pointercancel', (ev) => release(ev, true));

  // Pinch or Ctrl/Cmd + scroll zooms around the pointer; sideways scrolling pans.
  on('wheel', (ev: WheelEvent) => {
    if (!hooks.ready() || hooks.maxZoom() < 2) return;
    if (ev.ctrlKey || ev.metaKey) {
      ev.preventDefault();
      const r = xRatio(ev);
      hooks.zoomAt(Math.exp(-ev.deltaY * 0.01), view.start + r * view.len, r);
    } else if (view.len < 1 && Math.abs(ev.deltaX) > Math.abs(ev.deltaY)) {
      ev.preventDefault();
      view.start += (ev.deltaX / width()) * view.len;
      hooks.clamp();
      hooks.draw();
    }
  }, { passive: false });
}
