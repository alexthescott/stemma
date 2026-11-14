// Small helpers every page used to define for itself.
import { ApiError } from './api.js';

/** What to tell the person when a request failed: the server's own words, else a plain fallback. */
export const errorText = (err: unknown) => (err instanceof ApiError ? err.message : 'something went wrong');

/** For paths and query values. */
export const enc = encodeURIComponent;

export const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
