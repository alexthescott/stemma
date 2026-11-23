// The folders overview: every folder on this computer, what state it is in, and the nodes it uses.
import { h, windowBox } from './dom.js';
import { get, post } from './api.js';
import { instance } from './instance.js';
import { enc } from './util.js';
import { act, ago, plural, pushDir, render, sameDir, tag } from './folderkit.js';
import { activityBand, interruptedTag, interruptedText, resumeButton } from './foldertransfer.js';
export function stateNote(f) {
    const merged = f.merged_into && f.state !== 'line_gone' ? ` · merged into ${f.merged_into}` : '';
    return stateNoteBase(f) + merged;
}
function stateNoteBase(f) {
    switch (f.state) {
        case 'synced': return 'same as the node, nothing changed here';
        case 'pending': return `${plural(f.mine, 'file')} differ from the node. the node has not moved.`;
        case 'behind': return `${plural(f.behind, 'new version')} on the node`;
        case 'diverged': return `${plural(f.mine, 'file')} changed here · node +${f.behind}`;
        case 'line_gone': return `line "${f.line}" was deleted on the node · files here are untouched`;
        case 'never_synced': return 'linked, not synced yet: push it as the first version, or bring the node’s in';
        default: return f.detail || '';
    }
}
// The overview keeps its "checked N ago" label current, and looks again when the person comes back
// to the page after the look is more than a minute old. Only one overview is watched at a time: a
// redraw replaces the previous watch first.
const OVERVIEW_STALE_SECS = 60;
let stopOverviewWatch = () => { };
let lastOverviewReturn = 0;
export function watchOverview(root, checkedAt, label, redraw) {
    stopOverviewWatch();
    const timer = setInterval(() => {
        if (!root.isConnected) {
            stopOverviewWatch();
            return;
        }
        label.textContent = `checked ${ago(checkedAt)}`;
    }, 15_000);
    const back = () => {
        if (!root.isConnected) {
            stopOverviewWatch();
            return;
        }
        const now = Date.now();
        if (document.visibilityState !== 'visible' || now - lastOverviewReturn < 5_000)
            return;
        if (now / 1000 - checkedAt < OVERVIEW_STALE_SECS)
            return;
        lastOverviewReturn = now;
        redraw();
    };
    document.addEventListener('visibilitychange', back);
    window.addEventListener('focus', back);
    // The node says something changed (see conn.ts): look again, but not more than every 3 s, so a
    // run of changes (an upload's parts) draws once.
    let lastPushed = 0;
    let later;
    const pushed = () => {
        if (!root.isConnected) {
            stopOverviewWatch();
            return;
        }
        if (document.visibilityState !== 'visible')
            return;
        // A plan the person has open (or just ran) stays on screen until they close it: drawing the page
        // again would wipe what it says.
        if (root.querySelector('.hub-plan-slot:not(:empty)'))
            return;
        const wait = lastPushed + 3_000 - Date.now();
        if (wait > 0) {
            clearTimeout(later);
            later = setTimeout(pushed, wait);
            return;
        } // the last change still gets drawn
        lastPushed = Date.now();
        redraw();
    };
    window.addEventListener('stemma:changed', pushed);
    stopOverviewWatch = () => {
        window.removeEventListener('stemma:changed', pushed);
        clearTimeout(later);
        clearInterval(timer);
        document.removeEventListener('visibilitychange', back);
        window.removeEventListener('focus', back);
        stopOverviewWatch = () => { };
    };
}
export async function overviewView(root) {
    const ov = await get('/api/local/overview');
    if (!ov.remotes.length && ov.folders.length) {
        // Folders linked here (from the command line, or before signing out) but no node signed in:
        // still list them, so it is clear what this computer follows and what it needs.
        const err = h('p', { class: 'error' });
        root.append(activityBand(markLiveRows), windowBox('no node signed in', h('p', null, 'these folders follow a node this computer is not signed in to. ', h('a', { href: '#/folders/setup' }, 'sign in'), ' to sync them; nothing in them changes meanwhile.')), err, foldersWindow(ov, err, () => render()));
        return;
    }
    if (!ov.remotes.length) {
        // Inside the sync page there is nothing to leave for: say how to start instead of navigating away.
        if (root.classList.contains('hub-section')) {
            root.append(windowBox('folders on this computer', h('p', { class: 'muted' }, 'no node is connected to this computer yet. ', h('a', { href: '#/folders/setup' }, 'set up a folder'), ' to keep a project beside your files.')));
            return;
        }
        // A computer with no store and no node is new here: ask what it is for before asking for an address.
        location.hash = instance().kind === 'client' ? '#/welcome' : '#/folders/setup';
        return;
    }
    const refresh = () => render();
    const err = h('p', { class: 'error' });
    const count = (s) => ov.folders.filter((f) => f.state === s).length;
    const chip = (n, text) => h('span', { class: 'sync-chip' }, h('strong', null, String(n)), ' ', text);
    // Looks at every folder now, then redraws. Reading only: nothing moves until a push or pull.
    const refreshBtn = h('button', { class: 'button primary sync-refresh', type: 'button', onclick: () => act(refreshBtn, err, async () => { await post('/api/local/check'); refresh(); }) }, 'refresh');
    const checked = h('span', { class: 'sync-checked muted' }, `checked ${ago(ov.checked_at)}`);
    watchOverview(root, ov.checked_at ?? 0, checked, refresh);
    // notFollowingWindow is null when every shared project is followed: filter it out, not "null".
    root.append(...[
        h('div', { class: 'page-head sync-head' }, h('h1', null, 'sync'), h('div', { class: 'sync-head-actions' }, checked, refreshBtn)),
        h('p', { class: 'muted sync-note' }, `follows ${plural(ov.folders.length, 'project')} · the look is read-only, nothing moves until you press push or pull`),
        activityBand(markLiveRows),
        err,
        windowBox('at a glance', h('div', { class: 'sync-summary' }, chip(count('synced'), 'in sync'), chip(count('pending'), 'changed here'), chip(count('behind'), 'node is ahead'), chip(count('diverged'), 'diverged'), chip(count('never_synced'), 'not synced yet'), chip(ov.folders.filter((f) => ['folder_missing', 'error', 'offline', 'line_gone'].includes(f.state)).length, 'need a look'), 
        // Live: counted from the same activity reading that marks the rows, and hidden when nothing moves.
        h('span', { class: 'sync-chip live-count', hidden: true }, h('strong', null, '0'), ' syncing now'))),
        foldersWindow(ov, err, refresh),
        notFollowingWindow(ov),
        computerWindow(ov, root.classList.contains('hub-section')),
    ].filter(Boolean));
}
/** The one button a folder's row offers: the move its state calls for. */
export function folderAction(f, err, refresh) {
    if (f.interrupted)
        return resumeButton(f.dir, err, refresh);
    if (f.state === 'pending') {
        const b = h('button', { class: 'button small', type: 'button', onclick: () => act(b, err, async () => { if (await pushDir(f.dir, err, refresh))
                refresh(); }) }, `push ${plural(f.mine, 'file')}`);
        return b;
    }
    if (f.state === 'behind')
        return h('a', { class: 'button small', href: `#/folders/plan?dir=${enc(f.dir)}` }, `bring in ${f.behind}`);
    if (f.state === 'diverged')
        return h('a', { class: 'button small primary', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'reconcile');
    if (f.state === 'folder_missing')
        return h('a', { class: 'button small primary', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'locate or remove');
    if (f.state === 'line_gone')
        return h('a', { class: 'button small primary', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'choose a line');
    if (f.merged_into)
        return h('a', { class: 'button small', href: `#/folders/folder?dir=${enc(f.dir)}` }, `follow ${f.merged_into}…`);
    return h('a', { class: 'button small', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'open');
}
function foldersWindow(ov, err, refresh) {
    if (!ov.folders.length) {
        return windowBox('synced folders', h('p', { class: 'muted' }, 'no folders yet. bring a project in below.'));
    }
    const rows = ov.folders.map((f) => {
        const action = folderAction(f, err, refresh);
        // The row names its project and state so the live "syncing now" band can mark it while it moves.
        return h('tr', { class: f.state === 'diverged' ? 'ls-hot' : null, 'data-project': f.project, 'data-dir': f.dir, 'data-state': f.state }, h('td', null, h('strong', null, f.project), ' ', h('span', { class: 'sync-state' }, f.line), h('br'), h('span', { class: 'muted ls-path' }, f.dir)), h('td', null, f.interrupted ? interruptedTag() : tag(f.state), h('br'), h('span', { class: 'muted' }, f.interrupted ? interruptedText(f.interrupted) : stateNote(f))), h('td', { class: 'muted' }, f.stash ? 'stash waiting' : ago(f.last_synced_at)), h('td', null, action));
    });
    return windowBox('synced folders', h('div', { class: 'sync-table-wrap' }, h('table', { class: 'sync-table' }, h('thead', null, h('tr', null, ['project and folder', 'state', 'last synced', ''].map((t) => h('th', null, t)))), h('tbody', null, rows))));
}
// Shows "syncing" on the folder rows whose project is moving files right now, and the stored state
// again once it stops. Called on every activity reading, so the list agrees with the band above it.
export function markLiveRows(a) {
    // By folder: two folders can follow one project, and only the one moving is "syncing".
    const busy = [...a.jobs.map((j) => j.folder), ...a.busy.map((b) => b.folder)];
    for (const c of document.querySelectorAll('.live-count')) {
        c.hidden = busy.length === 0;
        const n = c.querySelector('strong');
        if (n)
            n.textContent = String(busy.length);
    }
    for (const tr of document.querySelectorAll('tr[data-dir]')) {
        const cell = tr.children[1];
        const stateTag = cell && cell.querySelector('.sync-state');
        if (!stateTag)
            continue;
        const live = busy.some((d) => sameDir(d, tr.dataset.dir));
        if (live === (stateTag.dataset.live === '1'))
            continue;
        const next = live
            ? h('span', { class: 'sync-state ls-syncing', 'data-live': '1' }, 'syncing')
            : tag(tr.dataset.state);
        stateTag.replaceWith(next);
    }
}
function notFollowingWindow(ov) {
    if (!ov.not_following.length)
        return null;
    const items = ov.not_following.map((p) => h('li', { class: 'ls-nf' }, h('span', null, h('strong', null, p.project), ' ', h('span', { class: 'sync-state' }, 'not following'), h('br'), h('span', { class: 'muted' }, 'nothing is downloaded until you bring it in')), h('a', { class: 'button small', href: `#/folders/bring?project=${enc(p.project)}` }, 'bring in…')));
    return windowBox(`shared with you, not following · ${ov.not_following.length}`, h('ul', { class: 'plain' }, items));
}
// Where this computer's settings live: the sync page's nodes section on a node, the set up page on
// a computer with no store.
function computerWindow(ov, inHub) {
    const r = ov.remotes[0];
    return windowBox('this computer', h('dl', { class: 'sync-kv' }, h('dt', null, 'node'), h('dd', null, r.server, r.error ? h('span', { class: 'error' }, ` · ${r.error}`) : null), h('dt', null, 'signed in as'), h('dd', null, `${r.user} on ${r.device}`), h('dt', null, 'keeps'), h('dd', null, ov.mode === 'node' ? 'files and full history (own node)' : 'files only (folder sync)'), h('dt', null, 'change'), h('dd', null, h('a', { href: inHub ? '#/sync/nodes' : '#/folders/setup' }, inHub ? 'nodes' : 'set up'))));
}
