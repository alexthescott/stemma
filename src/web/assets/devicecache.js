// "this device": what this browser or home-screen app keeps for Stemma, as opposed to the node's own
// preview cache. The service worker (sw.ts) fills these caches; the page may read and empty them
// because they live on the same origin. Sizes are what the browser will tell us: iOS in particular
// reports only rough totals, so the figures here are estimates.
import { h, windowBox } from './dom.js';
import { plural, fmtSize as fmtBytes } from './jobs.js';
import { errorText } from './util.js';
const PREFIX = 'stemma-';
const GROUPS = [
    ['app', 'the app itself'],
    ['lists', 'project lists, history and file lists'],
    ['thumbs', 'thumbnails'],
    ['waves', 'waveforms'],
    ['art', 'cover art and avatars'],
];
/** Which group a kept answer belongs to (mirrors `classify` in sw.ts). */
export function groupOf(cacheName, url) {
    if (cacheName.includes('shell'))
        return 'app';
    const parts = url.pathname.replace(/^\//, '').split('/');
    if (parts[1] === 'users')
        return 'art';
    if (parts[3] === 'cover')
        return 'art';
    if (parts[3] === 'preview') {
        const kind = url.searchParams.get('kind');
        return kind === 'waveform' ? 'waves' : 'thumbs';
    }
    return 'lists';
}
async function measure() {
    const totals = Object.fromEntries(GROUPS.map(([g]) => [g, { files: 0, bytes: 0 }]));
    for (const name of (await caches.keys()).filter((n) => n.startsWith(PREFIX))) {
        const cache = await caches.open(name);
        for (const req of await cache.keys()) {
            const res = await cache.match(req);
            if (!res)
                continue;
            const declared = Number(res.headers.get('content-length'));
            const bytes = declared > 0 ? declared : (await res.blob()).size;
            const t = totals[groupOf(name, new URL(req.url))];
            t.files += 1;
            t.bytes += bytes;
        }
    }
    return totals;
}
async function clearGroup(group) {
    for (const name of (await caches.keys()).filter((n) => n.startsWith(PREFIX))) {
        if (group === null) {
            await caches.delete(name);
            continue;
        }
        const cache = await caches.open(name);
        for (const req of await cache.keys()) {
            if (groupOf(name, new URL(req.url)) === group)
                await cache.delete(req);
        }
    }
}
export async function deviceCacheWindow(refresh) {
    if (!('caches' in window)) {
        return windowBox('this device', [h('p', { class: 'muted' }, 'this browser keeps nothing for Stemma (it has no cache storage, or it is blocked).')], 'device-win');
    }
    let totals;
    try {
        totals = await measure();
    }
    catch {
        return windowBox('this device', [h('p', { class: 'muted' }, 'this device’s cache could not be read.')], 'device-win');
    }
    const err = h('p', { class: 'error', role: 'alert' });
    const clearing = async (btn, group, question) => {
        if (!confirm(question))
            return;
        btn.disabled = true;
        err.textContent = '';
        try {
            await clearGroup(group);
            refresh();
        }
        catch (e) {
            btn.disabled = false;
            err.textContent = errorText(e);
        }
    };
    const files = GROUPS.reduce((n, [g]) => n + totals[g].files, 0);
    const bytes = GROUPS.reduce((n, [g]) => n + totals[g].bytes, 0);
    // Biggest first, like the node's cache.
    const rows = [...GROUPS].sort((a, b) => totals[b[0]].bytes - totals[a[0]].bytes).map(([g, name]) => {
        const btn = h('button', { class: 'button small', type: 'button', 'aria-label': `Clear ${name} on this device`, disabled: totals[g].files === 0,
            onclick: () => clearing(btn, g, `Clear ${plural(totals[g].files, 'saved item')} (${name}) on this device? They are fetched again when you next look, and nothing on the node is touched.`) }, 'clear…');
        return h('tr', { 'data-group': g }, h('th', { scope: 'row' }, name), h('td', { class: 'num', 'data-label': 'items' }, String(totals[g].files)), h('td', { class: 'num', 'data-label': 'size' }, fmtBytes(totals[g].bytes)), h('td', { class: 'actions' }, btn));
    });
    const all = h('button', { class: 'button danger', type: 'button', disabled: files === 0,
        onclick: () => clearing(all, null, `Clear everything Stemma keeps on this device (${plural(files, 'item')}, ${fmtBytes(bytes)})? Nothing on the node is touched. While the node can’t be reached, this device then shows nothing until it can.`) }, 'clear all…');
    const est = await navigator.storage?.estimate?.().catch(() => null);
    const total = est?.usage ? `This site uses about ${fmtBytes(est.usage)} here${est.quota ? ` of roughly ${fmtBytes(est.quota)} the browser allows` : ''}, all of it counted, not only what is listed.` : '';
    return windowBox('this device', [
        h('p', null, files ? `${plural(files, 'saved item')}, ${fmtBytes(bytes)}.` : 'nothing saved on this device.'),
        h('div', { class: 'table-wrap' }, h('table', { class: 'grid' }, h('thead', null, h('tr', null, ['kept for offline (biggest first)', 'items', 'size', ''].map((c) => h('th', { scope: 'col' }, c)))), h('tbody', null, rows))),
        h('p', { class: 'muted' }, 'what this browser or home-screen app keeps so it still shows what it has seen when the node can’t be reached. it is separate from the node’s preview cache above and from the switches there. songs and original files are never kept. ', total),
        h('div', { class: 'row' }, all), err,
    ], 'device-win');
}
