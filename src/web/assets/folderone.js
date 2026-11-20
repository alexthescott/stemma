// One folder: what changed on each side, the line it follows, and the actions that move files.
import { h, clear, windowBox, fmtDate } from './dom.js';
import { get, post } from './api.js';
import { enc } from './util.js';
import { AUDIO, IMAGE, act, ago, basename, confirmButton, pickFolder, plural, pushDir, render, sameDir, tag, wasCutOff } from './folderkit.js';
import { markLiveRows } from './folderoverview.js';
import { activityBand, elsewhereText, interruptedWindow, watchJob } from './foldertransfer.js';
import { comparePanel } from './foldercompare.js';
const KIND_LETTER = { added: 'A', modified: 'M', deleted: 'D', add: 'A', replace: 'M', delete: 'D' };
// Every file that differs, with which side changed it.
function fileRows(f) {
    const rows = [];
    if (f.plan) {
        for (const c of f.plan.conflicts)
            rows.push({ path: c.path, side: 'both', letter: 'M', kind: c.kind });
        for (const i of f.plan.apply)
            rows.push({ path: i.path, side: 'theirs', letter: KIND_LETTER[i.op], op: i.op });
        for (const m of f.plan.mine_only)
            rows.push({ path: m.path, side: 'mine', letter: KIND_LETTER[m.kind], op: m.kind });
    }
    else {
        for (const m of f.mine)
            rows.push({ path: m.path, side: 'mine', letter: KIND_LETTER[m.kind], op: m.kind });
    }
    return rows.sort((a, b) => a.path.localeCompare(b.path));
}
// Does each side have this file?
function existsOn(row) {
    if (row.side === 'both')
        return { mine: row.kind !== 'mine_deleted', theirs: row.kind !== 'theirs_deleted' };
    if (row.side === 'theirs')
        return { mine: row.op !== 'add', theirs: row.op !== 'delete' };
    return { mine: row.op !== 'deleted', theirs: row.op !== 'added' };
}
function media(dir, path, side) {
    const src = `/api/local/file?dir=${enc(dir)}&path=${enc(path)}&side=${side}`;
    if (AUDIO.test(path))
        return h('audio', { controls: true, preload: 'none', src, 'aria-label': `${side === 'mine' ? 'this folder' : 'the node'}: ${path}` });
    if (IMAGE.test(path))
        return h('img', { class: 'ls-img', src, alt: `${side === 'mine' ? 'this folder' : 'the node'}: ${path}`, loading: 'lazy' });
    return h('a', { class: 'button small', href: src, download: basename(path) }, 'download');
}
function previewWindow(dir, row) {
    if (!row)
        return windowBox('preview', h('p', { class: 'muted' }, 'choose a file to compare its two versions.'));
    const has = existsOn(row);
    const side = (label, key) => h('div', { class: 'ls-side' }, h('strong', null, label), has[key] ? media(dir, row.path, key) : h('p', { class: 'muted' }, key === 'mine' ? 'not in this folder' : 'not on the node'));
    return windowBox(row.path, h('div', { class: 'ls-sides' }, side('this folder', 'mine'), side('on the node', 'theirs')));
}
// The folder's line was merged into another, or deleted. Following another line changes no file:
// the folder then shows how it differs from that line, with the usual plan.
function lineWindow(dir, f, err, redo) {
    const gone = f.state === 'line_gone';
    if (!gone && !f.merged_into)
        return null;
    const target = f.merged_into || 'main';
    const follow = h('button', { class: 'button primary', type: 'button', onclick: () => act(follow, err, async () => {
            await post('/api/local/follow-line', { dir, line: target });
            redo();
        }) }, `follow ${target}…`);
    const restore = h('button', { class: 'button', type: 'button', onclick: () => act(restore, err, async () => {
            await post('/api/local/restore-line', { dir });
            redo();
        }) }, `restore \u201c${f.line}\u201d`);
    return windowBox(gone ? 'its line was deleted' : 'its line was merged', h('div', { class: 'stack' }, h('p', null, gone
        ? `\u201c${f.line}\u201d was deleted on the node. every file here is untouched. you can follow another line, or bring the line back (a deleted line is kept for 14 days).`
        : `\u201c${f.line}\u201d was merged into \u201c${f.merged_into}\u201d. you can follow \u201c${f.merged_into}\u201d instead; you see what differs before any file changes.`), h('div', { class: 'row wrap' }, follow, gone ? restore : null)));
}
// States with nothing to compare: say so instead of showing empty columns.
function nothingToCompare(f) {
    const text = {
        folder_missing: 'the folder cannot be found. is a drive unplugged? it will show up again when the folder does.',
        never_synced: 'this folder has not been synced yet.',
        error: f.detail,
        synced: 'this folder matches the node and nothing has changed here.',
    }[f.state];
    if (text === undefined)
        return null;
    return windowBox(f.state === 'synced' ? 'in sync' : 'this folder', h('p', null, f.detail || text));
}
function changesWindows(f) {
    const kinds = ['added', 'modified', 'deleted'];
    const mine = f.mine.length
        ? h('p', null, kinds.map((k) => {
            const n = f.mine.filter((m) => m.kind === k).length;
            return n ? h('span', null, `${n} ${k}`, h('br')) : null;
        }))
        : h('p', { class: 'muted' }, 'nothing changed here');
    const theirs = f.theirs.length
        ? h('ul', { class: 'plain ls-versions' }, f.theirs.map((v) => h('li', null, h('strong', null, v.message || '(no message)'), h('br'), h('span', { class: 'muted' }, `${v.author} · ${fmtDate(v.timestamp)}`))))
        : h('p', { class: 'muted' }, 'nothing newer on the node');
    return [
        windowBox(`this folder · ${plural(f.mine.length, 'file')} changed`, mine),
        windowBox(`on the node · +${f.theirs.length}`, theirs),
    ];
}
// The files that differ, filterable by who changed them, with a side-by-side preview of the one
// picked. Returns the two windows; the state they share stays in here.
function fileBrowser(dir, rows) {
    let selected = null;
    let filter = 'all';
    const list = h('div');
    const previewSlot = h('div');
    const showPreview = () => { clear(previewSlot); previewSlot.append(previewWindow(dir, selected)); };
    const fileButton = (r) => h('button', {
        class: `ls-file${selected === r ? ' sel' : ''}`, type: 'button',
        onclick: () => { selected = r; drawList(); showPreview(); },
    }, h('span', { class: 'ls-letter' }, r.letter), h('span', { class: 'ls-name' }, r.path), h('span', { class: `sync-state ${r.side === 'both' ? 'ls-diverged' : ''}` }, r.side === 'both' ? 'conflict' : r.side));
    function drawList() {
        clear(list);
        const shown = rows.filter((r) => filter === 'all' || r.side === filter);
        list.append(shown.length ? h('ul', { class: 'ls-files plain' }, shown.map((r) => h('li', null, fileButton(r)))) : h('p', { class: 'muted' }, 'none'));
    }
    const count = (s) => rows.filter((r) => s === 'all' || r.side === s).length;
    const filters = h('div', { class: 'ls-row' }, ['all', 'mine', 'theirs', 'both'].map((s) => h('button', { class: 'button small', type: 'button', 'aria-pressed': s === filter ? 'true' : 'false', onclick: (e) => {
            filter = s;
            filters.querySelectorAll('button').forEach((b) => b.setAttribute('aria-pressed', 'false'));
            e.currentTarget.setAttribute('aria-pressed', 'true');
            drawList();
        } }, `${s === 'both' ? 'conflicts' : s} ${count(s)}`)));
    drawList();
    showPreview();
    return [windowBox(`files that differ · ${rows.length}`, [filters, list]), previewSlot];
}
// What to do about the link itself: point it at where the folder went, or stop following. Neither
// touches any file on this computer or anything on the node.
function folderTools(dir, f, err) {
    const stop = confirmButton('stop following', 'stop following this project? nothing on this computer or the node is deleted.', async () => {
        try {
            await post('/api/local/unfollow', { dir });
            location.hash = '#/folders';
        }
        catch (e) {
            err.textContent = e.message;
        }
    });
    const missing = f.state === 'folder_missing';
    const locate = h('button', { class: 'button primary', type: 'button', onclick: () => pickFolder(dir, (chosen) => act(locate, err, async () => {
            const r = await post('/api/local/relink', { dir, new_dir: chosen });
            location.hash = `#/folders/folder?dir=${enc(r.dir)}`;
        })) }, 'locate folder…');
    return windowBox(missing ? 'moved or deleted?' : 'this link', [
        h('p', { class: 'muted' }, missing
            ? 'if you moved the folder, point this link at its new place. if it is gone for good, stop following; you can bring the project in again to a new folder.'
            : 'stop following to forget this folder here. the files stay where they are.'),
        h('div', { class: 'ls-row' }, missing ? locate : null, stop)
    ]);
}
export async function folderView(root, dir) {
    const f = await get(`/api/local/folder?dir=${enc(dir)}`);
    const err = h('p', { class: 'error' });
    const redo = () => render();
    const name = basename(dir);
    root.append(h('div', { class: 'muted' }, h('a', { href: '#/folders' }, 'sync'), ` / ${name}`), h('div', { class: 'page-head' }, h('h1', null, name), tag(f.state)), h('p', { class: 'muted ls-path' }, dir), err);
    // Filled in below, once the folder's comparison exists, so a transfer started in another window
    // still marks this folder's rows as they land.
    const band = h('div');
    root.append(band);
    if (f.interrupted)
        root.append(interruptedWindow(dir, f.interrupted, err, redo));
    if (f.stash)
        root.append(stashWindow(dir, f, err, redo));
    if (f.state === 'never_synced') {
        // Already on its way somewhere else (a first `stemma sync` from the command line, the tray): say
        // so and follow it, instead of offering to bring the node's version in the other way.
        const moving = (a) => a.busy.find((b) => sameDir(b.folder, dir));
        const elsewhere = moving(await get('/api/local/activity'));
        if (elsewhere) {
            band.replaceWith(activityBand((a) => { markLiveRows(a); if (!moving(a))
                redo(); }));
            root.append(windowBox('first sync in progress', [
                h('p', null, `${elsewhereText(elsewhere)}. this page follows along; nothing here needs doing.`),
                h('p', { class: 'muted' }, 'once it finishes, this folder and the node are the same version, and changes here are pushed as the next one.')
            ]), folderTools(dir, f, err));
            return;
        }
        const pane = { mark: () => { } };
        const section = neverSyncedWindow(dir, f, err, redo, pane);
        band.replaceWith(activityBand(markLiveRows, (project, p) => { if (project === f.project)
            pane.mark(p.finished); }));
        root.append(section, folderTools(dir, f, err));
        return;
    }
    band.replaceWith(activityBand(markLiveRows));
    const moved = lineWindow(dir, f, err, redo);
    if (moved)
        root.append(moved);
    const settled = f.state === 'line_gone' ? changesWindows(f) : nothingToCompare(f);
    if (settled) {
        root.append(...[settled].flat(), folderTools(dir, f, err));
        return;
    }
    const [left, right] = [changesWindows(f), fileBrowser(dir, fileRows(f))];
    // Some states offer no action; `append(null)` would write the word "null" into the page.
    root.append(...[
        h('div', { class: 'ls-cols' }, h('div', { class: 'ls-col' }, left), h('div', { class: 'ls-col wide' }, right)),
        actionsWindow(dir, f, err, redo),
        folderTools(dir, f, err),
    ].filter(Boolean));
}
// A folder linked to a project that has never come down: what the node has against what is here,
// and a bring-in that settles the files that differ.
function neverSyncedWindow(dir, f, err, redo, slot = {}) {
    const pane = comparePanel(f.server, f.project, { value: dir }, f.line);
    slot.mark = pane.mark;
    const note = h('div', { class: 'ls-transfer', role: 'status' });
    const go = h('button', { class: 'button primary', type: 'button', onclick: () => act(go, err, async () => {
            const choices = pane.settled();
            if (choices === null) {
                err.textContent = 'choose what to keep for each file that differs';
                return;
            }
            note.textContent = 'starting…';
            const { job } = await post('/api/local/adopt', { dir, choices });
            // The band above the list draws the progress; this note only waits for the job to finish.
            try {
                await watchJob(job, h('div'), (p) => pane.mark(p.finished));
            }
            catch (e) {
                if (!await wasCutOff(dir))
                    throw e;
            }
            redo();
        }) }, 'bring in from the node');
    // With nothing on the node there is nothing to bring in: this folder's files are the first version.
    const first = h('button', { class: 'button primary', type: 'button', onclick: () => act(first, err, async () => {
            if (await pushDir(dir, err, redo))
                redo();
        }) }, 'push as the first version');
    pane.run().then(() => { if (pane.noVersions())
        go.replaceWith(first); });
    // The bring-in and its progress sit above the list, so they are the first thing on the page.
    return windowBox('not synced yet', [
        h('p', { class: 'muted' }, f.interrupted
            ? 'this project is partway down. files appear here once all of them have arrived and been checked.'
            : 'nothing from the node has come down to this folder yet. the list below shows what the node has and what is already here.'),
        f.interrupted ? null : h('div', { class: 'ls-row' }, go),
        note,
        pane.el
    ]);
}
function actionsWindow(dir, f, err, redo) {
    const cards = [];
    const card = (title, text, ...controls) => h('div', { class: 'ls-opt' }, h('h3', null, title), h('p', null, text), h('div', { class: 'ls-row' }, controls));
    if (f.state === 'pending') {
        const b = h('button', { class: 'button primary', type: 'button', onclick: () => act(b, err, async () => { if (await pushDir(dir, err, redo))
                redo(); }) }, `push ${plural(f.mine.length, 'file')}`);
        cards.push(card('push', 'send what changed here to the node as the next version of this line.', b));
    }
    if (f.state === 'behind') {
        cards.push(card('bring in', `bring the node's ${plural(f.theirs.length, 'new version')} into this folder. you review a plan first.`, h('a', { class: 'button primary', href: `#/folders/plan?dir=${enc(dir)}` }, 'review plan')));
    }
    if (f.state === 'diverged') {
        cards.push(card('bring in theirs and merge…', 'apply the node\'s newer versions without losing your changes. you choose mine, theirs or both for each conflict, and review a plan of every file first.', h('a', { class: 'button primary', href: `#/folders/plan?dir=${enc(dir)}` }, 'review plan')));
        const push = h('button', { class: 'button', type: 'button', onclick: () => act(push, err, async () => {
                const r = await pushDir(dir, err, redo);
                if (!r)
                    return;
                err.textContent = r.branched ? `sent to its own line on the node: ${r.line}` : '';
                redo();
            }) }, 'push mine as its own line');
        cards.push(card('push mine alongside', 'send this folder to the node on a line of its own. the node\'s main is not touched and this folder stays as it is.', push));
        const stash = h('button', { class: 'button', type: 'button', onclick: () => act(stash, err, async () => { await post('/api/local/stash', { dir }); redo(); }) }, 'stash and update');
        cards.push(card('stash my changes', 'set your changed files aside in the recovery folder and bring this folder to the node\'s newest version. reapply them later.', stash));
        const take = (pushFirst) => async () => { await post('/api/local/take-theirs', { dir, push_first: pushFirst }); redo(); };
        cards.push(card('take theirs', 'make this folder match the node. your changes are pushed to their own line first, so nothing is lost.', confirmButton('push mine, then take theirs', 'replace this folder\'s files?', take(true))));
    }
    if (!cards.length)
        return null;
    return windowBox('what do you want to do?', h('div', { class: 'ls-opts' }, cards));
}
function stashWindow(dir, f, err, redo) {
    const discard = confirmButton('discard stash', 'forget it? the copies stay in the recovery folder.', async () => {
        try {
            await post('/api/local/discard-stash', { dir });
            redo();
        }
        catch (e) {
            err.textContent = e.message;
        }
    });
    return windowBox('stashed changes', [
        h('p', null, `${plural(f.stash.files, 'file')} changed${f.stash.removed ? ` and ${plural(f.stash.removed, 'file')} removed` : ''} were set aside ${ago(f.stash.taken_at)}.`),
        h('div', { class: 'ls-row' }, h('a', { class: 'button primary', href: `#/folders/plan?dir=${enc(dir)}&kind=reapply` }, 'reapply…'), discard)
    ]);
}
