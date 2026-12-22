import { ApiError } from './api.js';

/** An error whose message was written for the person reading it. */
export class FormError extends Error {}

/** What to tell the person when something failed: the server's own words or a `FormError`'s, else
 *  `fallback` (never a browser's or a bug's wording). */
export const errorText = (err: unknown, fallback = 'something went wrong') => (err instanceof ApiError || err instanceof FormError ? err.message : fallback);

export const enc = encodeURIComponent;
/** A hash typed or pasted by hand can hold a lone `%`; that is a name with a `%` in it, not an error. */
export const dec = (s: string) => { try { return decodeURIComponent(s); } catch { return s; } };

/** With a `signal`, rejects with an AbortError the moment it aborts. */
export const sleep = (ms: number, signal?: AbortSignal) => new Promise<void>((resolve, reject) => {
  if (signal?.aborted) { reject(new DOMException('aborted', 'AbortError')); return; }
  const timer = setTimeout(resolve, ms);
  signal?.addEventListener('abort', () => { clearTimeout(timer); reject(new DOMException('aborted', 'AbortError')); }, { once: true });
});

export interface PollOptions {
  /** Milliseconds between readings; a function gets the reading number (from 0) and the last value. */
  every: number | ((attempt: number, last: unknown) => number);
  /** Most readings to take before giving up. Default: no limit. */
  tries?: number;
  immediate?: boolean;
  signal?: AbortSignal;
}

/** Resolves with the first reading `done` accepts, or undefined if `tries` ran out. Whatever
  *  `read` throws ends the polling. */
export async function poll<T>(read: () => Promise<T>, done: (value: T) => boolean, opts: PollOptions): Promise<T | undefined> {
  const tries = opts.tries ?? Infinity;
  let last: unknown;
  for (let i = 0; i < tries; i++) {
    if (i > 0 || !opts.immediate) await sleep(typeof opts.every === 'function' ? opts.every(i, last) : opts.every, opts.signal);
    const value = await read();
    if (done(value)) return value;
    last = value;
  }
  return undefined;
}

/** Runs `tick` every `ms` after the last one finished, until it says done (or throws): a slow
 *  request can't overlap the next tick and redraw twice. */
export function pollUntil(ms: number, tick: () => Promise<boolean>) {
  const next = () => window.setTimeout(async () => {
    let done = true;
    try { done = await tick(); } catch { /* stop: the next visit starts over */ }
    if (!done) next();
  }, ms);
  next();
}
