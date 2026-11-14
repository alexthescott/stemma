// Sends the queued files of an upload session: a few at a time, big ones in pieces that resume
// after a dropped connection. Knows nothing about the dialog; it reports through callbacks.
import { get, post, sendFile, uploadUrls, ApiError } from './api.js';
import { sleep } from './util.js';
import type { UploadOffset, UploadPart } from './model.js';

export interface QueuedFile { file: File; path: string }
export interface UploadIo<Item extends QueuedFile> {
  isAborted(): boolean;
  onProgress(loadedNow: number, size: number): void;
  onRetry(text: string): void;
  onItemDone(item: Item, err: unknown): void;
}
type RetryOptions = { throttled?: boolean };

const CONCURRENCY = 3;
// Big files go up in pieces so a dropped connection resumes instead of starting over.
const PIECE_SIZE = 8 * 1024 * 1024;
const PIECE_THRESHOLD = 32 * 1024 * 1024;
const MAX_RETRIES = 6;
const MAX_BACKOFF_MS = 15000;

/**
 * Whether a failed request is worth repeating: the connection dropped (not an ApiError, or
 * status 0) or the server had a bad moment (5xx). `throttled` also counts "request timeout" and
 * "too many requests", which only make sense for requests that carry data.
 */
export function isRetryable(err: unknown, { throttled = false }: RetryOptions = {}) {
  if (!(err instanceof ApiError)) return true;
  return err.status === 0 || err.status >= 500 || (throttled && (err.status === 408 || err.status === 429));
}

/** How long to wait before retry number `failures` (1, 2, ...): doubling, capped. */
export const backoffMs = (failures: number) => Math.min(MAX_BACKOFF_MS, 500 * 2 ** failures);

/**
 * Uploads every item of `queue` ({ file, path }) into session `id`.
 * io.isAborted()                  true once the dialog was closed; stops starting new work
 * io.onProgress(loadedNow, size)  bytes in flight across all workers, and the size of the file just reported
 * io.onRetry(text)                a connection problem is being waited out
 * io.onItemDone(item, err)        one file finished (err is set when it failed)
 */
export async function uploadQueue<Item extends QueuedFile>(id: string, queue: Item[], io: UploadIo<Item>) {
  let next = 0;
  const inflight = new Map<symbol, number>();
  const worker = async () => {
    while (!io.isAborted() && next < queue.length) {
      const item = queue[next++];
      const key = Symbol();
      inflight.set(key, 0);
      const report = (loaded: number) => {
        inflight.set(key, loaded);
        io.onProgress([...inflight.values()].reduce((a, b) => a + b, 0), item.file.size);
      };
      let failure: unknown = null;
      try {
        if (item.file.size >= PIECE_THRESHOLD) await uploadInPieces(id, item, report, io);
        else await withRetry(() => sendFile('PUT', uploadUrls.file(id, item.path), item.file, report), io, { throttled: true });
      } catch (err) {
        failure = err;
      }
      inflight.delete(key);
      io.onItemDone(item, failure);
    }
  };
  await Promise.all(Array.from({ length: CONCURRENCY }, worker));
}

/** Waits out one failure, telling the person; throws `err` when it should not be retried. */
async function waitToRetry(err: unknown, failures: number, io: Pick<UploadIo<never>, 'onRetry'>, retryOptions: RetryOptions, wait = sleep) {
  if (!isRetryable(err, retryOptions) || failures > MAX_RETRIES) throw err;
  io.onRetry(`Connection problem, retrying (${failures}/${MAX_RETRIES})…`);
  await wait(backoffMs(failures));
}

/**
 * Runs `send` until it works, waiting out dropped connections and server restarts. Only safe for
 * requests that may be repeated: sending the same file to the same path just replaces it.
 * `wait` is the pause between tries (tests pass a quick one).
 */
export async function withRetry<T>(send: () => Promise<T>, io: Pick<UploadIo<never>, 'onRetry'>, retryOptions: RetryOptions = {}, wait = sleep): Promise<T> {
  for (let failures = 1; ; failures++) {
    try {
      return await send();
    } catch (err) {
      await waitToRetry(err, failures, io, retryOptions, wait);
    }
  }
}

/**
 * Sends a .zip to be unpacked into session `id`, in pieces like any big file, so no single request
 * is bigger than a piece (Cloudflare and other proxies refuse request bodies over 100 MB).
 */
export async function uploadZip(id: string, file: File, report: (loaded: number) => void, io: Pick<UploadIo<never>, 'isAborted' | 'onRetry'>) {
  const item = { file, path: file.name };
  await uploadInPieces(id, item, report, { ...io, onProgress: () => {}, onItemDone: () => {} }, true);
}

/** Appends the file piece by piece; after a failure asks the server how much it has and carries on. */
async function uploadInPieces(id: string, item: QueuedFile, report: (loaded: number) => void, io: UploadIo<never>, zip = false) {
  const size = item.file.size;
  const created = await withRetry(() => post<UploadPart>(uploadUrls.parts(id), { path: item.path, size, ...(zip ? { zip: true } : {}) }), io);
  if (created.skipped) return;
  const part = created.part;
  let offset = created.offset;
  let failures = 0;
  while (offset < size && !io.isAborted()) {
    const end = Math.min(size, offset + PIECE_SIZE);
    try {
      const r: UploadOffset = await sendFile('PATCH', uploadUrls.part(id, part, offset), item.file.slice(offset, end), (loaded) => report(offset + loaded));
      offset = r.offset;
      failures = 0;
    } catch (err) {
      if (err instanceof ApiError && err.status === 409 && typeof err.body?.offset === 'number') { offset = err.body.offset; continue; }
      await waitToRetry(err, ++failures, io, { throttled: true });
      try { offset = (await get<UploadOffset>(uploadUrls.partStatus(id, part))).offset; } catch { /* the loop tries again */ }
    }
  }
  if (!io.isAborted()) await finishPart(id, part, io);
}

/** Safe to repeat: if an earlier attempt succeeded and only its reply was lost, the part is gone (404) and that means done. */
async function finishPart(id: string, part: number, io: UploadIo<never>) {
  let failures = 0;
  for (;;) {
    try {
      await post(uploadUrls.partFinish(id, part));
      return;
    } catch (err) {
      if (err instanceof ApiError && err.status === 404 && failures > 0) return;
      await waitToRetry(err, ++failures, io, {});
    }
  }
}
