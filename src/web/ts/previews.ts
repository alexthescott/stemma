import { raw } from './api.js';
import { sleep } from './util.js';
// Derived previews (thumbnails, waveforms, audio proxies) are generated lazily by
// the server: 200 = ready, 202 = pending (poll), 424 = failed, 404 = unsupported.

const MAX_CONCURRENT = 4;
let active = 0;
const waiting: (() => void)[] = [];

export type PreviewResult =
  | { state: 'ready'; res: Response; status?: undefined }
  | { state: 'failed' | 'none' | 'timeout'; res?: undefined; status?: number };
export type PreviewOptions = { tries?: number; delay?: number; signal?: AbortSignal };

function acquire() {
  if (active < MAX_CONCURRENT) { active++; return Promise.resolve(); }
  return new Promise<void>((resolve) => waiting.push(resolve));
}

function release() {
  const next = waiting.shift();
  if (next) next(); else active--;
}


/** Resolves to {state: 'ready'|'failed'|'none'|'timeout', res?}. */
export async function fetchPreview(url: string, { tries = 60, delay = 1500, signal }: PreviewOptions = {}): Promise<PreviewResult> {
  await acquire();
  try {
    for (let i = 0; i < tries; i++) {
      if (signal?.aborted) return { state: 'none' };
      let res;
      try { res = await raw(url, { signal }); } catch { return { state: 'failed' }; }
      if (res.status === 200) return { state: 'ready', res };
      if (res.status === 404) return { state: 'none' };
      if (res.status !== 202) return { state: 'failed', status: res.status };
      release(); // don't hold a slot while sleeping
      await sleep(delay);
      await acquire();
    }
    return { state: 'timeout' };
  } finally {
    release();
  }
}

/** Fills `img` with a thumbnail when ready; calls onState for placeholder updates. `final`: the
 * node's own lasting answer (ready, none, or a kept failure), not a missed connection or timeout. */
export async function loadThumbnail(img: HTMLImageElement, url: string, onState?: (state: string, final: boolean) => void) {
  onState?.('pending', false);
  const { state, res, status } = await fetchPreview(url);
  if (state === 'ready') {
    // Read the body fully so the browser's HTTP cache keeps it (ETag + max-age), then let the
    // <img> load from that cache. No Blob in JS memory and no blob: URLs to leak or re-decode.
    await res.arrayBuffer();
    img.decoding = 'async';
    img.src = url;
    onState?.('ready', true);
  } else {
    onState?.(state, state === 'none' || status === 424);
  }
}
