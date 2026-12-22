import { raw } from './api.js';
import { sleep } from './util.js';
const MAX_CONCURRENT = 4;
let active = 0;
const waiting = [];
function acquire() {
    if (active < MAX_CONCURRENT) {
        active++;
        return Promise.resolve();
    }
    return new Promise((resolve) => waiting.push(resolve));
}
function release() {
    const next = waiting.shift();
    if (next)
        next();
    else
        active--;
}
export async function fetchPreview(url, { tries = 60, delay = 1500, signal } = {}) {
    await acquire();
    try {
        for (let i = 0; i < tries; i++) {
            if (signal?.aborted)
                return { state: 'none' };
            let res;
            try {
                res = await raw(url, { signal });
            }
            catch {
                return { state: 'failed' };
            }
            if (res.status === 200)
                return { state: 'ready', res };
            if (res.status === 404)
                return { state: 'none' };
            if (res.status !== 202)
                return { state: 'failed', status: res.status };
            release();
            await sleep(delay);
            await acquire();
        }
        return { state: 'timeout' };
    }
    finally {
        release();
    }
}
export async function loadThumbnail(img, url, onState) {
    onState?.('pending', false);
    const { state, res, status } = await fetchPreview(url);
    if (state === 'ready') {
        await res.arrayBuffer();
        img.decoding = 'async';
        img.src = url;
        onState?.('ready', true);
    }
    else {
        onState?.(state, state === 'none' || status === 424);
    }
}
