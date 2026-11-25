// Small helpers every page used to define for itself.
import { ApiError } from './api.js';

/** What to tell the person when a request failed: the server's own words, else `fallback`. */
export const errorText = (err: unknown, fallback = 'something went wrong') => (err instanceof ApiError ? err.message : fallback);

/** For paths and query values. */
export const enc = encodeURIComponent;

/** Waits `ms`. With a `signal`, rejects with an AbortError the moment it aborts. */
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
  /** Read once straight away instead of waiting first. */
  immediate?: boolean;
  signal?: AbortSignal;
}

/**
 * Takes a reading, again and again, until `done` is satisfied. Resolves with that reading, or with
 * undefined if `tries` ran out. Whatever `read` throws ends the polling, so a caller decides what
 * a failed reading means.
 */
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
