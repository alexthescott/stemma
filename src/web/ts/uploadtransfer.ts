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
const STILL_STORING_MS = 2000;

/** A dropped connection (not an ApiError, or status 0) or a 5xx. `throttled` adds 408 and 429,
  *  which only make sense for requests that carry data. */
export function isRetryable(err: unknown, { throttled = false }: RetryOptions = {}) {
  if (!(err instanceof ApiError)) return true;
  return err.status === 0 || err.status >= 500 || (throttled && (err.status === 408 || err.status === 429));
}

/** `failures` counts from 1; doubling, capped. */
export const backoffMs = (failures: number) => Math.min(MAX_BACKOFF_MS, 500 * 2 ** failures);

/** `io.onProgress(loadedNow, size)`: bytes in flight across all workers, and the size of the file
  *  just reported. `io.isAborted()` stops new work from starting. */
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

/** Throws `err` when it should not be retried. */
async function waitToRetry(err: unknown, failures: number, io: Pick<UploadIo<never>, 'onRetry'>, retryOptions: RetryOptions, wait = sleep) {
  if (!isRetryable(err, retryOptions) || failures > MAX_RETRIES) throw err;
  io.onRetry(`connection problem, retrying (${failures}/${MAX_RETRIES})…`);
  await wait(backoffMs(failures));
}

/** Only for requests safe to repeat (the same file to the same path just replaces it). */
export async function withRetry<T>(send: () => Promise<T>, io: Pick<UploadIo<never>, 'onRetry'>, retryOptions: RetryOptions = {}, wait = sleep): Promise<T> {
  for (let failures = 1; ; failures++) {
    try {
      return await send();
    } catch (err) {
      await waitToRetry(err, failures, io, retryOptions, wait);
    }
  }
}

/** In pieces like any big file: Cloudflare and other proxies refuse request bodies over 100 MB. */
export async function uploadZip(id: string, file: File, report: (loaded: number) => void, io: Pick<UploadIo<never>, 'isAborted' | 'onRetry'>) {
  const item = { file, path: file.name };
  await uploadInPieces(id, item, report, { ...io, onProgress: () => {}, onItemDone: () => {} }, true);
}

/** After a failure, asks the server how much it has and carries on from there. */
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
  if (!io.isAborted()) await finishPart(id, part, size, io);
}

/** Safe to repeat: the server gives the same answer again. A 409 whose `offset` is the whole file
  *  means an earlier request is still storing it, for as long as that takes. */
export async function finishPart(id: string, part: number, size: number, io: Pick<UploadIo<never>, 'isAborted' | 'onRetry'>, wait = sleep) {
  let failures = 0;
  for (;;) {
    try {
      await post(uploadUrls.partFinish(id, part));
      return;
    } catch (err) {
      if (err instanceof ApiError && err.status === 409 && err.body?.offset === size && !io.isAborted()) { await wait(STILL_STORING_MS); continue; }
      await waitToRetry(err, ++failures, io, {}, wait);
    }
  }
}
