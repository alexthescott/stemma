import { h, plural } from './dom.js';
import { enc } from './util.js';
import { ago } from './ago.js';
import { act, pushDir, sameDir, tag } from './folderkit.js';
import { resumeButton } from './foldertransfer.js';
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
// "checked N ago" stays current, and a look more than a minute old is redone when the person comes
// back. One overview is watched at a time: a redraw replaces the previous watch first.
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
    // Look again when the node says something changed, at most every 3 s, so a run of changes draws once.
    let lastPushed = 0;
    let later;
    const pushed = () => {
        if (!root.isConnected) {
            stopOverviewWatch();
            return;
        }
        if (document.visibilityState !== 'visible')
            return;
        // A plan the person has open (or just ran) stays until they close it: a redraw would wipe it.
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
// Called on every activity reading, so the rows agree with the band above them.
export function markLiveRows(a) {
    // By folder: two folders can follow one project, and only the one moving is "syncing".
    const busy = [...a.jobs.map((j) => j.folder), ...a.busy.map((b) => b.folder)];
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
