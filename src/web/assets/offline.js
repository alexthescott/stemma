import { BROWSER_AUDIO } from './filekinds.js';
import { h, fmtBytes, act } from './dom.js';
import { raw, urls } from './api.js';
import { instance } from './instance.js';
import { audio } from './player.js';
import { fetchPreview } from './previews.js';
import { FormError, errorText } from './util.js';
export const AUDIO_CACHE = 'stemma-audio-v1';
const PROBE_MS = 4000;
const ext = (path) => (path.includes('.') ? path.split('.').pop().toLowerCase() : '');
export const canKeepOffline = () => instance().kind === 'remote' && typeof caches !== 'undefined';
const keyUrl = (project, hash) => `/offline-audio/${encodeURIComponent(project)}/${hash}`;
function describe(req, res) {
    const [, , project, hash] = new URL(req.url).pathname.split('/');
    const path = res.headers.get('x-stemma-path');
    if (!project || !hash || path === null)
        return null;
    return {
        project: decodeURIComponent(project), hash, path: decodeURIComponent(path),
        size: Number(res.headers.get('x-stemma-size')) || 0, bytes: Number(res.headers.get('content-length')) || 0,
        at: Number(res.headers.get('x-stemma-at')) || 0,
    };
}
export async function keptTracks(project) {
    if (typeof caches === 'undefined' || !(await caches.has(AUDIO_CACHE)))
        return [];
    const cache = await caches.open(AUDIO_CACHE);
    const out = [];
    for (const req of await cache.keys()) {
        const res = await cache.match(req);
        const t = res && describe(req, res);
        if (t && (project === undefined || t.project === project))
            out.push(t);
    }
    return out;
}
export async function removeKept(project, hash) {
    if (typeof caches === 'undefined' || !(await caches.has(AUDIO_CACHE)))
        return;
    const cache = await caches.open(AUDIO_CACHE);
    for (const t of await keptTracks(project)) {
        if (hash !== undefined && t.hash !== hash)
            continue;
        await cache.delete(keyUrl(t.project, t.hash));
        release(`${t.project}\u0000${t.hash}`);
    }
    changed();
}
const listeners = new Set();
const changed = () => listeners.forEach((fn) => fn());
async function download(project, ref, path) {
    if (BROWSER_AUDIO.has(ext(path))) {
        const res = await raw(urls.file(project, ref, path));
        if (!res.ok)
            throw new FormError(`the node answered ${res.status}`);
        return res;
    }
    const made = await fetchPreview(urls.preview(project, ref, path, 'audio'));
    if (made.state !== 'ready')
        throw new FormError('the node could not make a playable copy of this file');
    return made.res;
}
export async function keepTrack(project, ref, path, hash, size, progress) {
    const res = await download(project, ref, path);
    if (!res.body)
        throw new FormError('the node sent nothing to keep');
    let seen = 0;
    const counted = res.body.pipeThrough(new TransformStream({
        transform(chunk, ctl) { seen += chunk.byteLength; progress?.(seen); ctl.enqueue(chunk); },
    }));
    const headers = new Headers({
        'content-type': res.headers.get('content-type') || 'application/octet-stream',
        'x-stemma-path': encodeURIComponent(path), 'x-stemma-size': String(size), 'x-stemma-at': String(Date.now()),
    });
    const length = res.headers.get('content-length');
    if (length)
        headers.set('content-length', length);
    try {
        const cache = await caches.open(AUDIO_CACHE);
        await cache.put(keyUrl(project, hash), new Response(counted, { headers }));
        if (length && seen !== Number(length)) {
            await cache.delete(keyUrl(project, hash));
            throw new FormError('the download stopped early; nothing was kept.');
        }
    }
    catch (e) {
        if (e instanceof FormError)
            throw e;
        const name = e?.name;
        throw new FormError(name === 'QuotaExceededError' ? 'this device has no room for more.' : errorText(e));
    }
    changed();
}
const blobUrls = new Map();
function release(key) {
    const url = blobUrls.get(key);
    if (!url || audio.src === url)
        return;
    URL.revokeObjectURL(url);
    blobUrls.delete(key);
}
export async function keptSource(project, ref, path, hash) {
    if (!canKeepOffline())
        return null;
    const cache = await caches.open(AUDIO_CACHE);
    if (!(await cache.match(keyUrl(project, hash))))
        return null;
    const stop = new AbortController();
    const timer = setTimeout(() => stop.abort(), PROBE_MS);
    try {
        const res = await raw(urls.file(project, ref, path), { method: 'HEAD', signal: stop.signal });
        if ([403, 404].includes(res.status)) {
            await removeKept(project, hash);
            return null;
        }
        if (res.status !== 503 && !res.headers.get('x-stemma-offline'))
            return null;
    }
    catch { }
    finally {
        clearTimeout(timer);
    }
    const known = blobUrls.get(`${project}\u0000${hash}`);
    if (known)
        return known;
    const kept = await cache.match(keyUrl(project, hash));
    if (!kept)
        return null;
    const url = URL.createObjectURL(await kept.blob());
    blobUrls.set(`${project}\u0000${hash}`, url);
    return url;
}
function label(kept, hash) {
    if (!kept)
        return 'keep offline';
    return kept.hash === hash ? '✓ kept offline' : 'keep this version offline';
}
export function keepTrackButton(project, ref, path, hash, size) {
    if (!canKeepOffline())
        return null;
    const note = h('span', { class: 'muted keep-note', role: 'status' });
    const btn = h('button', { type: 'button', class: 'button keep-offline' }, 'keep offline');
    let busy = false;
    const draw = async () => {
        const mine = (await keptTracks(project)).filter((t) => t.path === path);
        const here = mine.find((t) => t.hash === hash);
        btn.textContent = label(here ?? mine[0], hash);
        btn.setAttribute('aria-pressed', String(!!here));
        note.textContent = busy ? note.textContent : here ? fmtBytes(here.bytes || size) : mine.length ? 'an older version is kept' : '';
    };
    btn.addEventListener('click', async () => {
        if (busy)
            return;
        busy = true;
        btn.disabled = true;
        try {
            const here = (await keptTracks(project)).some((t) => t.hash === hash);
            if (here)
                await removeKept(project, hash);
            else {
                const older = (await keptTracks(project)).filter((t) => t.path === path);
                await keepTrack(project, ref, path, hash, size, (n) => { note.textContent = `${fmtBytes(n)} of ${fmtBytes(size)}`; });
                for (const t of older)
                    await removeKept(project, t.hash);
            }
            note.textContent = '';
        }
        catch (e) {
            note.textContent = errorText(e);
        }
        finally {
            busy = false;
            btn.disabled = false;
            void draw();
        }
    });
    const box = h('span', { class: 'keep-box' }, btn, note);
    const on = () => { if (!box.isConnected)
        listeners.delete(on);
    else
        void draw(); };
    listeners.add(on);
    void draw();
    return box;
}
export function keepProjectButton(project, tree) {
    const audio = tree.entries.filter((e) => e.kind === 'audio');
    if (!canKeepOffline() || !audio.length)
        return null;
    const note = h('span', { class: 'muted keep-note', role: 'status' });
    const btn = h('button', { type: 'button', class: 'button keep-project' }, 'keep audio offline');
    btn.addEventListener('click', async () => {
        await act(btn, note, async () => {
            const have = new Set((await keptTracks(project)).map((t) => t.hash));
            let done = 0;
            for (const e of audio) {
                note.textContent = `${done + 1} of ${audio.length}: ${e.path.split('/').pop()}`;
                if (!have.has(e.file_hash)) {
                    try {
                        await keepTrack(project, tree.snapshot, e.path, e.file_hash, e.size);
                    }
                    catch (err) {
                        throw new FormError(`${e.path.split('/').pop()}: ${errorText(err)} (${done} of ${audio.length} kept)`);
                    }
                }
                done++;
            }
            note.textContent = `${audio.length} kept`;
        });
    });
    return h('span', { class: 'keep-box' }, btn, note);
}
