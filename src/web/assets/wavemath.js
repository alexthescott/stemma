// Tested with Node. A window is `start` and `len` as fractions of the file (1 = all of it).
/** Zoom stops where there is about one peak per bar; further in there is nothing more to show. */
export function maxZoom(peakCount, barsAcross) {
    return Math.max(1, peakCount / Math.max(1, barsAcross));
}
/** Keeps a window inside the file and no tighter than `maxZoom` allows. */
export function clampWindow(start, len, zoomLimit) {
    const l = Math.min(1, Math.max(1 / zoomLimit, len));
    return { start: Math.min(1 - l, Math.max(0, start)), len: l };
}
/** Zooms by `factor` (2 = twice as close), keeping the point `anchor` (a fraction of the file)
 *  at `ratio` (0..1 across the canvas). */
export function zoomWindow(win, factor, anchor, ratio, zoomLimit) {
    const len = clampWindow(win.start, win.len / factor, zoomLimit).len;
    return clampWindow(anchor - ratio * len, len, zoomLimit);
}
/** The bar heights (0..1) for a window: as many bars as fit (`maxBars`), but never more than
 *  there are visible peaks, each the maximum of the peaks in its slice. */
export function visibleBars(peaks, start, len, maxBars) {
    const n = peaks.length;
    if (!n)
        return [];
    const from = start * n, to = (start + len) * n;
    const bars = Math.max(1, Math.min(maxBars, Math.ceil(to - from)));
    const out = new Array(bars);
    for (let i = 0; i < bars; i++) {
        const a = from + (i / bars) * (to - from);
        const b = from + ((i + 1) / bars) * (to - from);
        const lo = Math.max(0, Math.min(n - 1, Math.floor(a)));
        const hi = Math.max(lo + 1, Math.min(n, Math.ceil(b)));
        let peak = 0;
        for (let j = lo; j < hi; j++)
            peak = Math.max(peak, peaks[j]);
        out[i] = peak;
    }
    return out;
}
/** Where each of `bars` bars sits across the view, in whole CSS pixels, when the view starts at bar
 *  `firstBar` of the file. Positions and the dither phase come from the bar's place in the file, not
 *  on screen, so a bar keeps its shape and its dither as the view scrolls past it. */
export function barSlots(bars, pitch, firstBar) {
    const origin = Math.round(firstBar * pitch);
    const w = Math.max(1, Math.floor(pitch) - 1);
    const out = new Array(bars);
    for (let i = 0; i < bars; i++) {
        const at = firstBar + i;
        out[i] = { x: Math.round(at * pitch) - origin, w, phase: (((at % 2) + 2) % 2) };
    }
    return out;
}
/** The file's bar index at the left edge of a view of `bars` bars. */
export const firstBarOf = (viewStart, viewLen, bars) => Math.round(viewStart / (viewLen / Math.max(1, bars)));
