// Storage and library: what is on this node's drive, how big each project is, how it relates
// to forks and other nodes. Read-only except the limit (admin), which only decides what new data
// is accepted; nothing already stored is ever removed from here.
import { machineAdmin } from './instance.js';
import { h, clear, windowBox, whenClosed, fmtBytes } from './dom.js';
import { get, post, urls } from './api.js';
import { hashFor, deleteDialog } from './project.js';
import { deviceCacheWindow } from './devicecache.js';
import { asciiBar, ago, getNodes, plural } from './jobs.js';
import { errorText } from './util.js';
const UNITS = [['MB', 1e6], ['GB', 1e9], ['TB', 1e12]];
export async function storageView(root, role) {
    const admin = machineAdmin(role);
    const [storage, list] = await Promise.all([get('/api/storage'), get('/api/projects')]);
    const all = admin ? await getNodes().catch(() => null) : null;
    const nodes = all && all.peers.length ? all : null; // no node columns until a node is linked
    clear(root);
    const info = new Map(list.projects.map((p) => [p.name, p]));
    const rows = storage.projects;
    const total = rows.reduce((n, p) => n + p.total_bytes, 0);
    const body = [];
    if (admin && storage.store)
        body.push(storeWindow(storage.store, () => storageView(root, role)));
    else
        body.push(windowBox('your projects', [h('p', null, `${plural(rows.length, 'project')}, ${fmtBytes(total)} counting shared data once per project.`)]));
    if (admin)
        body.push(await previewCacheWindow(() => storageView(root, role)));
    if (role === 'admin' && !admin)
        body.push(h('p', { class: 'muted storage-elsewhere' }, 'the node’s drive limit and preview cache are changed at the node’s own computer.'));
    body.push(await deviceCacheWindow(() => storageView(root, role)));
    body.push(windowBox('projects', [projectTable(rows, info, nodes, role, () => storageView(root, role))], 'storage-table'));
    root.append(...body);
}
// ---- the drive and the limit ----
function meter(label, fraction, detail, warn) {
    return h('div', { class: 'meter' }, h('div', { class: 'row wrap meter-head' }, h('strong', null, label), h('span', { class: 'muted' }, detail)), h('p', { class: `ascii-bar${warn ? ' warn-text' : ''}`, role: 'img', 'aria-label': `${label}: ${Math.round(fraction * 100)}%` }, `[${asciiBar(fraction)}] ${Math.round(fraction * 100)}%`));
}
function storeWindow(s, refresh) {
    const parts = [];
    const limit = s.limit_bytes;
    const fraction = limit ? s.bytes / limit : 0;
    const nearly = limit && fraction >= 0.9;
    if (limit) {
        parts.push(meter('store', fraction, `${fmtBytes(s.bytes)} of your ${fmtBytes(limit)} limit`, nearly));
        if (s.bytes > limit)
            parts.push(h('p', { class: 'error', role: 'alert' }, `the store is over its limit by ${fmtBytes(s.bytes - limit)}. new uploads, fetches and pushes are refused until space is freed or the limit is raised. nothing already stored was removed.`));
        else if (nearly)
            parts.push(h('p', { class: 'badge warn note', role: 'status' }, `Only ${fmtBytes(limit - s.bytes)} left under the limit.`));
    }
    else {
        parts.push(h('p', null, h('strong', null, 'store '), `${fmtBytes(s.bytes)} · no limit set (only the drive’s free space limits growth)`));
    }
    if (s.drive_total_bytes) {
        const used = s.drive_total_bytes - s.drive_free_bytes;
        const low = s.drive_free_bytes < s.free_floor_bytes * 4;
        parts.push(meter('drive', used / s.drive_total_bytes, `${fmtBytes(s.drive_free_bytes)} free of ${fmtBytes(s.drive_total_bytes)}`, low));
        parts.push(h('p', { class: 'muted' }, `Stemma keeps ${fmtBytes(s.free_floor_bytes)} of the drive free no matter what, so the database and previews are never starved.`));
    }
    else {
        parts.push(h('p', { class: 'muted' }, 'this system did not report the drive’s size.'));
    }
    if (s.unreferenced_bytes > 0) {
        parts.push(h('p', { class: 'muted' }, `${fmtBytes(s.unreferenced_bytes)} is stored but used by no project (abandoned uploads, deleted projects). \`stemma gc --delete\` reclaims it.`));
    }
    parts.push(limitForm(limit, refresh));
    return windowBox('drive & limit', parts, 'store-win');
}
function limitForm(limit, refresh) {
    const err = h('p', { class: 'error', role: 'alert' });
    const unit = h('select', { 'aria-label': 'Unit' }, UNITS.map(([u]) => h('option', { value: u }, u)));
    const initial = limit ? (limit >= 1e12 ? [limit / 1e12, 'TB'] : [limit / 1e9, 'GB']) : [500, 'GB'];
    unit.value = initial[1];
    const amount = h('input', { type: 'text', inputmode: 'decimal', 'aria-label': 'Limit', value: String(Math.round(initial[0] * 100) / 100) });
    const apply = async (bytes) => {
        err.textContent = '';
        try {
            await post('/api/storage/limit', { limit_bytes: bytes });
            refresh();
        }
        catch (e) {
            err.textContent = errorText(e);
        }
    };
    return h('form', { class: 'limit-form', onsubmit: (e) => {
            e.preventDefault();
            const n = Number(amount.value.replace(',', '.'));
            const mult = UNITS.find(([u]) => u === unit.value)[1];
            if (!Number.isFinite(n) || n <= 0) {
                err.textContent = 'enter a size above zero.';
                return;
            }
            apply(Math.round(n * mult));
        } }, h('label', null, '> limit', h('span', { class: 'row' }, amount, unit)), h('button', { class: 'button primary', type: 'submit' }, 'set limit'), h('button', { class: 'button', type: 'button', onclick: () => apply(null) }, 'no limit'), h('button', { class: 'button', type: 'button', onclick: async () => { try {
            await get('/api/storage?refresh=true');
            refresh();
        }
        catch (e) {
            err.textContent = errorText(e);
        } } }, 'measure again'), err);
}
// ---- the preview cache ----
const KIND_NAMES = {
    thumb256: 'small thumbnails', thumb1024: 'large thumbnails', waveform: 'waveforms',
    audio: 'playback copies', meta: 'file details', cover: 'cover art',
};
// Everything here is derived from the stored files, so clearing costs only the time to make it again.
async function previewCacheWindow(refresh) {
    const cache = await get('/api/storage/previews').catch(() => null);
    if (!cache)
        return windowBox('preview cache', [h('p', { class: 'muted' }, 'the cache could not be read.')], 'cache-win');
    const err = h('p', { class: 'error', role: 'alert' });
    const clearing = async (btn, kind, question) => {
        if (!confirm(question))
            return;
        btn.disabled = true;
        err.textContent = '';
        try {
            await post('/api/storage/previews/clear', kind ? { kind } : {});
            refresh();
        }
        catch (e) {
            btn.disabled = false;
            err.textContent = errorText(e);
        }
    };
    // Saved at once; the page redraws from what the server now says.
    const saving = async (box, body) => {
        box.disabled = true;
        err.textContent = '';
        try {
            await post('/api/storage/previews/settings', body);
            refresh();
        }
        catch (e) {
            box.checked = !box.checked;
            box.disabled = false;
            err.textContent = errorText(e);
        }
    };
    const master = h('input', { type: 'checkbox', id: 'cache-on', checked: cache.enabled,
        onchange: () => saving(master, { enabled: master.checked }) });
    const rows = cache.kinds.map((k) => {
        const name = KIND_NAMES[k.kind] || k.kind;
        const btn = h('button', { class: 'button small', type: 'button', 'aria-label': `Clear ${name}`, disabled: k.files === 0,
            onclick: () => clearing(btn, k.kind, `Clear ${plural(k.files, 'file')} of ${name}? They are made again when needed. No project data is touched.`) }, 'clear…');
        const on = h('input', { type: 'checkbox', checked: k.enabled, 'aria-label': `Make ${name}`,
            onchange: () => saving(on, { kinds: { [k.kind]: on.checked } }) });
        return h('tr', { class: cache.enabled && k.enabled ? '' : 'muted', 'data-kind': k.kind }, h('td', { class: 'toggle', 'data-label': 'on' }, on), h('th', { scope: 'row' }, name), h('td', { class: 'num', 'data-label': 'files' }, String(k.files)), h('td', { class: 'num', 'data-label': 'size' }, fmtBytes(k.bytes)), h('td', { class: 'actions' }, btn));
    });
    const all = h('button', { class: 'button danger', type: 'button', disabled: cache.files === 0,
        onclick: () => clearing(all, null, `Clear the whole preview cache (${plural(cache.files, 'file')}, ${fmtBytes(cache.bytes)})? Thumbnails, waveforms and playback copies are made again when needed. No project data is touched.`) }, 'clear all…');
    return windowBox('preview cache', [
        h('p', null, cache.files ? `${plural(cache.files, 'file')}, ${fmtBytes(cache.bytes)}.` : 'nothing cached.', cache.building ? ` ${cache.building} being made now.` : ''),
        h('label', { class: 'check' }, master, ' make previews'),
        cache.enabled ? null : h('p', { class: 'muted' }, 'off: nothing new is made or built ahead, and a file shows no preview until this is on again. what is already cached is still shown.'),
        h('div', { class: 'table-wrap' }, h('table', { class: 'grid' }, h('thead', null, h('tr', null, ['on', 'kind (biggest first)', 'files', 'size', ''].map((c) => h('th', { scope: 'col' }, c)))), h('tbody', null, rows))),
        h('p', { class: 'muted' }, 'thumbnails, waveforms and playback copies, made from the stored files and shared by every version and fork. ', cache.prebuild && cache.enabled ? 'While the server runs they are built ahead of time, newest first, one at a time, so a file is usually ready before you open it. After a clear they are rebuilt the same way.'
            : 'Building ahead of time is off on this server (it was started with --no-prebuild), so they are made when a file is opened.'),
        h('div', { class: 'row' }, all), err,
    ], 'cache-win');
}
// ---- the project table ----
function lastActivity(nodes, project) {
    const events = [];
    for (const peer of nodes?.peers || []) {
        for (const a of peer.activity) {
            if (a.project !== project)
                continue;
            const verb = { fetch: 'fetched from', push: 'pushed to', received: 'received a push from' }[a.kind] || a.kind;
            events.push({ at: a.at, text: `${verb} ${peer.name} ${ago(a.at)}` });
        }
    }
    events.sort((a, b) => b.at - a.at);
    return events[0]?.text || '';
}
function nodeChips(nodes, project) {
    const chips = [];
    for (const peer of nodes?.peers || []) {
        if (peer.may_read.some((p) => p.name === project)) {
            chips.push(h('span', { class: 'badge dir', title: `${peer.name} may fetch this project from you` }, `↓ ${peer.name}`));
        }
        if (peer.may_push.some((p) => p.name === project)) {
            chips.push(h('span', { class: 'badge dir', title: `${peer.name} may push into this project (it arrives as a copy; yours never moves)` }, `↑ ${peer.name}`));
        }
    }
    return chips;
}
function projectTable(rows, info, nodes, role, refresh) {
    if (!rows.length)
        return h('p', { class: 'muted' }, 'no projects yet.');
    const head = ['project', 'size', 'only here', 'shared', 'lines', 'origin', ...(nodes ? ['nodes'] : []), ''];
    const tr = (p) => {
        const i = info.get(p.name);
        const lines = i ? i.lines.length : '';
        const origin = i?.forked_from ? `fork of ${i.forked_from.project || 'another project'}` : '';
        const act = lastActivity(nodes, p.name);
        return h('tr', null, h('th', { scope: 'row' }, h('a', { href: hashFor(p.name) }, p.name), act && h('div', { class: 'muted' }, act)), h('td', { class: 'num', 'data-label': 'size' }, fmtBytes(p.total_bytes)), h('td', { class: 'num', 'data-label': 'only here', title: 'Freed if this project were deleted' }, fmtBytes(p.unique_bytes)), h('td', { class: 'num', 'data-label': 'shared', title: 'Also used by a fork, or a copy from another node' }, fmtBytes(p.shared_bytes)), h('td', { class: 'num', 'data-label': 'lines' }, lines), h('td', { 'data-label': 'origin' }, origin), nodes && h('td', { 'data-label': 'nodes' }, h('span', { class: 'badges' }, nodeChips(nodes, p.name))), h('td', { class: 'actions' }, actions(p, i, refresh)));
    };
    return h('div', { class: 'table-wrap' }, h('table', { class: 'grid' }, h('thead', null, h('tr', null, head.map((c) => h('th', { scope: 'col' }, c)))), h('tbody', null, rows.map(tr))), h('p', { class: 'muted' }, 'size counts everything a project can reach, every version, once. “only here” is what deleting it would free; “shared” is data a fork or a copy from another node also uses.'), nodes && h('p', { class: 'muted' }, '↓ the node may fetch this project from you · ↑ the node may push into it (arrives as a copy; your own lines never move).'));
}
function actions(p, i, refresh) {
    const out = [h('a', { class: 'button small', href: hashFor(p.name) }, 'open')];
    if (i && (i.access === 'owner' || i.access === 'editor' || i.access === 'viewer')) {
        out.push(h('button', { class: 'button small', type: 'button', onclick: () => forkProjectDialog(p.name, refresh) }, 'fork…'));
    }
    if (i?.access === 'owner') {
        out.push(h('button', { class: 'button small', type: 'button', onclick: async (e) => {
                if (!confirm(`archive “${p.name}”? it disappears from the list; its history and files are kept and it can be restored.`))
                    return;
                e.target.disabled = true;
                try {
                    await post(urls.archive(p.name));
                    refresh();
                }
                catch (err) {
                    e.target.disabled = false;
                    alert(errorText(err));
                }
            } }, 'archive…'));
        out.push(h('button', { class: 'button small danger', type: 'button', onclick: () => deleteDialog(p.name, null, refresh) }, 'delete…'));
    }
    return h('span', { class: 'row wrap' }, out);
}
function forkProjectDialog(project, refresh) {
    const name = h('input', { type: 'text', required: true, autocomplete: 'off', placeholder: `${project}-fork` });
    const err = h('p', { class: 'error', role: 'alert' });
    const dialog = h('dialog', null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
            e.preventDefault();
            try {
                await post(urls.forkProject(project), { from: 'main', name: name.value.trim() });
                dialog.close();
                refresh();
            }
            catch (er) {
                err.textContent = errorText(er);
            }
        } }, h('h2', null, `Fork “${project}”`), h('p', { class: 'muted' }, 'A new project that starts from the latest version of main. Nothing is copied: it shares all the data with the original, so it costs no space until you change something.'), h('label', null, 'New project name', name), err, h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), h('button', { type: 'submit', class: 'button primary' }, 'fork'))));
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
    name.focus();
}
