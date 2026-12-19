// The service worker (sw.ts) fills these caches; the page may read and empty them (same origin).
// iOS reports only rough totals, so the sizes are estimates.
import { h, windowBox, fmtBytes, plural } from './dom.js';
import { errorText } from './util.js';
import { keptTracks, removeKept } from './offline.js';
const PREFIX = 'stemma-';
const GROUPS = [
    ['app', 'the app itself'],
    ['lists', 'project lists, history and file lists'],
    ['thumbs', 'thumbnails'],
    ['waves', 'waveforms'],
    ['art', 'cover art and avatars'],
    ['songs', 'tracks kept offline'],
];
/** Which group a kept answer belongs to (mirrors `classify` in sw.ts). */
export function groupOf(cacheName, url) {
    if (cacheName.includes('shell'))
        return 'app';
    if (cacheName.includes('audio'))
        return 'songs';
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
    const rows = [...GROUPS].sort((a, b) => totals[b[0]].bytes - totals[a[0]].bytes).map(([g, name]) => {
        const btn = h('button', { class: 'button small', type: 'button', 'aria-label': `Clear ${name} on this device`, disabled: totals[g].files === 0,
            onclick: () => clearing(btn, g, `Clear ${plural(totals[g].files, 'saved item')} (${name}) on this device? They are fetched again when you next look, and nothing on the node is touched.`) }, 'clear…');
        return h('tr', { 'data-group': g }, h('th', { scope: 'row' }, name), h('td', { class: 'num', 'data-label': 'items' }, String(totals[g].files)), h('td', { class: 'num', 'data-label': 'size' }, fmtBytes(totals[g].bytes)), h('td', { class: 'actions' }, btn));
    });
    const all = h('button', { class: 'button danger', type: 'button', disabled: files === 0,
        onclick: () => clearing(all, null, `Clear everything Stemma keeps on this device (${plural(files, 'item')}, ${fmtBytes(bytes)})? Nothing on the node is touched. While the node can’t be reached, this device then shows nothing until it can.`) }, 'clear all…');
    let keptNote = '';
    const kept = await keptTracks().catch(() => { keptNote = 'the tracks kept offline could not be read.'; return []; });
    const byProject = new Map();
    for (const t of kept) {
        const p = byProject.get(t.project) ?? { files: 0, bytes: 0 };
        p.files += 1;
        p.bytes += t.bytes || t.size;
        byProject.set(t.project, p);
    }
    const projectRows = [...byProject].map(([project, p]) => {
        const btn = h('button', { class: 'button small', type: 'button', 'aria-label': `Remove the tracks kept offline for ${project}`,
            onclick: async () => {
                if (!confirm(`Remove ${plural(p.files, 'track')} kept offline for ${project} (${fmtBytes(p.bytes)})? They stream from the node again.`))
                    return;
                btn.disabled = true;
                try {
                    await removeKept(project);
                    refresh();
                }
                catch (e) {
                    btn.disabled = false;
                    err.textContent = errorText(e);
                }
            } }, 'remove…');
        return h('li', { 'data-project': project }, `${project}: ${plural(p.files, 'track')}, ${fmtBytes(p.bytes)} `, btn);
    });
    const est = await navigator.storage?.estimate?.().catch(() => null);
    const total = est?.usage ? `this site uses about ${fmtBytes(est.usage)} here${est.quota ? ` of roughly ${fmtBytes(est.quota)} the browser allows` : ''}, all of it counted, not only what is listed.` : '';
    return windowBox('this device', [
        h('p', null, files ? `${plural(files, 'saved item')}, ${fmtBytes(bytes)}.` : 'nothing saved on this device.'),
        h('div', { class: 'table-wrap' }, h('table', { class: 'grid' }, h('thead', null, h('tr', null, ['kept for offline (biggest first)', 'items', 'size', ''].map((c) => h('th', { scope: 'col' }, c)))), h('tbody', null, rows))),
        h('p', { class: 'muted' }, 'what this browser or home-screen app keeps so it still shows what it has seen when the node can’t be reached. it is separate from the node’s preview cache above and from the switches there. tracks are kept only when you press “keep offline” on a track or a project. ', total),
        keptNote ? h('p', { class: 'error', role: 'alert' }, keptNote) : null,
        projectRows.length ? h('div', null, h('h3', null, 'tracks kept offline'), h('ul', { class: 'kept-projects' }, projectRows)) : null,
        h('div', { class: 'row' }, all), err,
    ], 'device-win');
}
