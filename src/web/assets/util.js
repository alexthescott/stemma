import { ApiError } from './api.js';
export class FormError extends Error {
}
export const errorText = (err, fallback = 'something went wrong') => (err instanceof ApiError || err instanceof FormError ? err.message : fallback);
export const enc = encodeURIComponent;
export const dec = (s) => { try {
    return decodeURIComponent(s);
}
catch {
    return s;
} };
export const sleep = (ms, signal) => new Promise((resolve, reject) => {
    if (signal?.aborted) {
        reject(new DOMException('aborted', 'AbortError'));
        return;
    }
    const timer = setTimeout(resolve, ms);
    signal?.addEventListener('abort', () => { clearTimeout(timer); reject(new DOMException('aborted', 'AbortError')); }, { once: true });
});
export async function poll(read, done, opts) {
    const tries = opts.tries ?? Infinity;
    let last;
    for (let i = 0; i < tries; i++) {
        if (i > 0 || !opts.immediate)
            await sleep(typeof opts.every === 'function' ? opts.every(i, last) : opts.every, opts.signal);
        const value = await read();
        if (done(value))
            return value;
        last = value;
    }
    return undefined;
}
export function pollUntil(ms, tick) {
    const next = () => window.setTimeout(async () => {
        let done = true;
        try {
            done = await tick();
        }
        catch { }
        if (!done)
            next();
    }, ms);
    next();
}
