// Cover art for a track that has none. Two steps, both 1-bit like the rest of the app:
//  1. a seeded plate: the same dithered pictures the project cards use, picked by the track's key
//     (CSS does the drawing; see `.plate` in style.css), so a track is never a blank square;
//  2. once the track's peaks are known, a picture of the sound itself: a mirrored waveform filled
//     with ordered (Bayer) dither, drawn at 64x64 and scaled up with hard pixels.
import { nameHash } from './dom.js';
import { visibleBars } from './wavemath.js';
const N = 64; // the picture is N x N "pixels"
const BAYER = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
/** The plate attributes for a key: which of four pictures, mirrored or not, ink or highlight. */
export function plateLook(key) {
    const n = nameHash(key);
    return { art: String(n % 4), flip: String((n >>> 2) & 1), tint: String(((n >>> 3) & 3) === 0 ? 1 : 0) };
}
/** Marks `el` as a seeded plate (no peaks to draw yet). */
export function paintPlate(el, key) {
    const look = plateLook(key);
    el.classList.add('plate');
    el.dataset.art = look.art;
    el.dataset.flip = look.flip;
    el.dataset.tint = look.tint;
}
export function clearPlate(el) {
    el.classList.remove('plate');
    delete el.dataset.art;
    delete el.dataset.flip;
    delete el.dataset.tint;
}
function colours() {
    const css = getComputedStyle(document.documentElement);
    const get = (name, dflt) => css.getPropertyValue(name).trim() || dflt;
    return { ink: get('--ink', '#000'), paper: get('--paper', '#fff'), sig: get('--sig', '#f40') };
}
/** A canvas holding the track's waveform as a dithered picture. `scale` multiplies the 64 px side (hard edges). */
export function waveformPlate(peaks, scale = 1) {
    const bars = visibleBars(peaks, 0, 1, N);
    const top = Math.max(0.05, ...bars);
    const c = colours();
    const small = document.createElement('canvas');
    small.width = small.height = N;
    const g = small.getContext('2d');
    g.fillStyle = c.paper;
    g.fillRect(0, 0, N, N);
    g.fillStyle = c.ink;
    for (let x = 0; x < N; x++) {
        const amp = Math.max(0.06, (bars[Math.min(bars.length - 1, Math.floor((x / N) * bars.length))] ?? 0) / top);
        for (let y = 0; y < N; y++) {
            const d = Math.abs(y + 0.5 - N / 2) / (N / 2);
            // dense at the centre line, thinning towards the edge of the envelope; a faint stipple outside it
            const tone = d <= amp ? 0.92 - 0.6 * (d / amp) : 0.07 * (1 - d);
            if (tone > (BAYER[(y & 3) * 4 + (x & 3)] + 0.5) / 16)
                g.fillRect(x, y, 1, 1);
        }
    }
    g.fillStyle = c.sig;
    g.fillRect(0, N / 2 - 1, N, 1);
    g.fillRect(0, N / 2, N, 1);
    if (scale === 1)
        return small;
    const big = document.createElement('canvas');
    big.width = big.height = N * scale;
    const b = big.getContext('2d');
    b.imageSmoothingEnabled = false;
    b.drawImage(small, 0, 0, N * scale, N * scale);
    return big;
}
const urlCache = new Map();
/** The picture as a PNG data URL, for the lock screen. Kept for the last few tracks only. */
export function waveformPlateUrl(key, peaks) {
    const k = `${key}|${peaks.length}|${getComputedStyle(document.documentElement).getPropertyValue('--ink')}`;
    let url = urlCache.get(k);
    if (!url) {
        url = waveformPlate(peaks, 4).toDataURL('image/png');
        if (urlCache.size > 8)
            urlCache.delete(urlCache.keys().next().value);
        urlCache.set(k, url);
    }
    return url;
}
