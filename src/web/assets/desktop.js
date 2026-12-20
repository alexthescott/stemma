// Edits collect as pending changes and become one new version on "save version" (editmodel.ts,
// src/repo/edit.rs); nothing touches the store before that.
import { h, clear, fmtBytes, plural } from './dom.js';
import { get, urls } from './api.js';
import { fileIcon } from './fileicons.js';
import { getTrack, onChange as onTrackChange } from './player.js';
import { trackKey } from './queue.js';
import { watchAudioRows } from './waveprefetch.js';
import { fileMarks } from './filemeta.js';
import { keptHere } from './localplay.js';
import { openMenu } from './contextmenu.js';
import { applyAll, parentOf, join, within } from './editmodel.js';
import { kindLabel, lazyThumbnail, flashMessage } from './deskutil.js';
import { whereAll, whereMark } from './deskwhere.js';
import { errorText } from './util.js';
import { uiPref, saveUiPref, currentPrefs } from './prefs.js';
import { buildListing, parseColumns, shortWhen, COLUMN_KEYS, DATED, SORT_KEYS } from './deskplan.js';
import { drawPendingBar } from './pendingbar.js';
import { fileMenuItems } from './deskmenu.js';
import { clipboard } from './deskstate.js';
import { makeCommands } from './deskcommands.js';
import { attachInput } from './deskinput.js';
/** `ref`: the full snapshot id. `viewed`: the file open in the viewer, if any. `edit` null means
  *  read only, and `readOnlyWhy` says why. */
export function fileDesktop(ctx) {
    const { project, line, base, baseDirs, pending } = ctx;
    const canEdit = !!ctx.edit;
    const desk = {
        staged: base,
        view: uiPref('fileView', 'icons', ['icons', 'list']),
        sort: uiPref('fileSort', 'name', SORT_KEYS),
        selected: new Set(),
        anchor: null,
        current: null,
        items: [],
        byPath: new Map(),
        painted: null,
        renaming: null,
        lastPointer: 'mouse',
        typed: '',
        typedAt: 0,
    }; // the services are added below, before anything uses them
    const selected = desk.selected;
    const { el: flashEl, flash } = flashMessage();
    const fail = (err) => flash(errorText(err, err?.message || 'something went wrong'), true);
    const surface = h('div', { class: 'surface', role: 'listbox', 'aria-multiselectable': 'true', 'aria-label': 'Files', tabindex: '0' });
    const crumbs = h('nav', { class: 'crumbs', 'aria-label': 'Folder' });
    const count = h('span', { class: 'muted count', 'aria-live': 'polite' });
    const barBox = h('div', { class: 'pending-bar-box' });
    const el = h('div', { class: 'desktop' });
    const commit = (next, okText) => {
        try {
            applyAll(base, next);
        }
        catch (e) {
            flash(e.message, true);
            return false;
        }
        pending.set(next);
        if (okText)
            flash(okText);
        return true;
    };
    const stage = (...ops) => canEdit && ops.length > 0 && commit(pending.withAdded(...ops));
    const refuse = () => { flash(ctx.readOnlyWhy || 'you can’t change this version.', true); };
    let columns = parseColumns(currentPrefs()?.ui?.fileColumns);
    // The history behind the version, read once and only when a column or the sort needs it.
    let dates = null;
    let datesAsked = false;
    function wantDates() {
        if (datesAsked || !(DATED.has(desk.sort) || (desk.view === 'list' && columns.some((c) => DATED.has(c)))))
            return;
        datesAsked = true;
        get(`/api/projects/${encodeURIComponent(project)}/dates?ref=${encodeURIComponent(ctx.ref)}`).then((r) => {
            dates = new Map(Object.entries(r.dates).map(([p, [added, changed, by]]) => [p, { added, changed, by }]));
            if (surface.isConnected)
                render();
        }, () => { });
    }
    const plays = ctx.meta ? (hash) => ctx.meta.listens(hash) : undefined;
    const listing = () => buildListing(desk.staged, ctx.dir, baseDirs, desk.sort, { dates, plays });
    let kept = null;
    const whereHere = () => whereAll(desk.staged.files.values(), ctx.dir, kept);
    let whereNow = new Map();
    keptHere(project).then((k) => {
        if (!k)
            return;
        kept = k;
        whereNow = whereHere();
        for (const it of desk.items)
            it.el.querySelector('.where')?.replaceWith(whereMark(whereNow.get(it.path)));
    });
    // Rows whose staged state changed since the last paint flash once (the first paint never does).
    const lastState = new Map();
    let painted = false;
    function itemEl(it) {
        const { node, text, more } = itemNode(it, {
            project, ref: ctx.ref, view: desk.view, columns, meta: ctx.meta, where: whereNow.get(it.path),
            viewing: ctx.viewed === it.path,
            changed: painted && !!it.state && lastState.get(it.path) !== it.state,
            draggable: canEdit,
        });
        it.el = node;
        it.textEl = text;
        if (it.isDir)
            armDropTarget(node, it.path);
        more.addEventListener('click', (e) => {
            e.stopPropagation();
            if (!selected.has(it.path))
                select([it.path]);
            const r = more.getBoundingClientRect();
            showMenu(r.left, r.bottom, more);
        });
        return node;
    }
    /** The base version with the pending edits on top; edits that no longer fit are dropped. */
    function restage() {
        try {
            desk.staged = applyAll(base, pending.ops);
        }
        catch (e) {
            // The saved version changed under these edits, or storage held something stale: start clean.
            pending.set([]);
            desk.staged = base;
            flash(`your pending changes no longer fit this version and were dropped. (${e.message})`, true);
        }
    }
    /** Walks up to a folder that still exists (the one we were in may have been moved or deleted). */
    function stayInAFolder() {
        let dir = ctx.dir;
        while (dir && !desk.staged.isDir(dir))
            dir = parentOf(dir);
        if (dir !== ctx.dir) {
            ctx.dir = dir;
            if (!desk.renaming)
                ctx.go(dir);
        }
    }
    function drawItems() {
        surface.className = `surface as-${desk.view}`;
        clear(surface);
        if (desk.view === 'list') {
            surface.style.setProperty('--desk-cols', ['44px', 'minmax(0, 1fr)', ...columns.map((c) => COLUMN_WIDTH[c]), '36px'].join(' '));
            surface.append(h('div', { class: 'item-head', 'aria-hidden': 'true' }, h('span'), colHead('name', 'name'), ...columns.map((c) => colHead(c, COLUMN_LABEL[c])), h('span')));
        }
        const audio = [];
        for (const it of desk.items) {
            surface.append(itemEl(it));
            if (!it.isDir && it.kind === 'audio' && it.origin && it.hash) {
                audio.push({ el: it.el, key: it.hash, url: urls.preview(project, ctx.ref, it.origin, 'waveform') });
            }
        }
        watchAudioRows(audio);
        lastState.clear();
        for (const it of desk.items)
            if (it.state)
                lastState.set(it.path, it.state);
        painted = true;
        if (!desk.items.length) {
            surface.append(h('p', { class: 'empty-folder muted' }, canEdit ? 'this folder is empty. right-click for new folder or new text file, or drop files here.' : 'this folder is empty.'));
        }
    }
    function render() {
        wantDates();
        restage();
        stayInAFolder();
        desk.items = listing();
        whereNow = whereHere();
        desk.byPath = new Map(desk.items.map((i) => [i.path, i]));
        desk.painted = null;
        for (const p of [...selected])
            if (!desk.items.some((i) => i.path === p))
                selected.delete(p);
        drawItems();
        paintSelection();
        drawCrumbs();
        drawBar();
        count.textContent = plural(desk.items.length, 'item');
        if (desk.renaming?.reopen) {
            const p = desk.renaming.reopen;
            desk.renaming = null;
            startRename(p);
        }
    }
    function colHead(key, label) {
        const b = h('button', { type: 'button', class: `colhead col-${key}`, 'aria-pressed': String(desk.sort === key), tabindex: '-1', onclick: () => setSort(key) }, label, desk.sort === key ? ' ▾' : '');
        return b;
    }
    // "Current" files: the one open in the viewer and the one loaded in the player. Not selection.
    function markCurrent(it) {
        const t = getTrack();
        const playing = !!(t && !it.isDir && it.hash && it.origin && t.key === trackKey(it.hash, it.origin));
        it.el.classList.toggle('playing', playing);
        it.el.classList.toggle('viewing', !it.isDir && ctx.viewed === it.path);
    }
    let wasShown = false;
    const offTrack = onTrackChange(() => {
        if (surface.isConnected)
            wasShown = true;
        else if (wasShown) {
            offTrack();
            return;
        }
        desk.items.forEach(markCurrent);
    });
    // After the first paint only items whose state changed are touched: O(changed), not O(folder).
    function paintSelection() {
        const cutNow = cutPaths(project, line);
        const tabStop = desk.current || desk.items[0]?.path;
        const apply = (it) => {
            markCurrent(it);
            const on = selected.has(it.path);
            it.el.classList.toggle('selected', on);
            it.el.setAttribute('aria-selected', String(on));
            it.el.classList.toggle('cut', cutNow.has(it.path));
            it.el.tabIndex = it.path === tabStop ? 0 : -1;
        };
        if (!desk.painted) {
            desk.items.forEach(apply);
        }
        else {
            const touch = new Set([...desk.painted.sel, ...selected, ...desk.painted.cut, ...cutNow, desk.painted.tabStop, tabStop]);
            for (const p of touch) {
                const it = desk.byPath.get(p);
                if (it)
                    apply(it);
            }
        }
        desk.painted = { sel: new Set(selected), cut: cutNow, tabStop };
        const n = selected.size;
        count.textContent = n ? `${plural(n, 'item')} selected of ${desk.items.length}` : plural(desk.items.length, 'item');
    }
    function select(paths, { extend = false, focus = true } = {}) {
        if (!extend)
            selected.clear();
        for (const p of paths)
            selected.add(p);
        if (paths.length) {
            desk.current = paths[paths.length - 1];
            if (!extend || desk.anchor === null)
                desk.anchor = paths[0];
        }
        paintSelection();
        if (focus && desk.current)
            itemOf(desk.current)?.el.focus({ preventScroll: false });
    }
    const itemOf = (path) => desk.byPath.get(path);
    const selectedItems = () => desk.items.filter((i) => selected.has(i.path));
    const targets = () => {
        const paths = [...selected];
        return paths.filter((p) => !paths.some((q) => q !== p && within(p, q)));
    };
    const drawCrumbs = () => drawCrumbTrail(crumbs, ctx.dir, (label, path) => {
        const a = h('a', { href: ctx.hrefFor(path), 'data-drop': path }, label);
        armDropTarget(a, path);
        return a;
    });
    const drawBar = () => drawPendingBar(barBox, { pending, project, edit: ctx.edit });
    function setView(v) { desk.view = v; saveUiPref('fileView', v); render(); toolbar(); }
    function setSort(s) { desk.sort = s; saveUiPref('fileSort', s); render(); toolbar(); }
    function setColumns(next) {
        columns = COLUMN_KEYS.filter((c) => next.includes(c));
        saveUiPref('fileColumns', columns.join(','));
        // A hidden column is no longer offered as a sort.
        if (desk.sort !== 'name' && !sortKeys().includes(desk.sort))
            setSort('name');
        else {
            render();
            toolbar();
        }
    }
    const sortKeys = () => (desk.view === 'list' ? ['name', ...columns] : ['name', 'kind', 'size', 'changed']);
    const toolbarEl = h('div', { class: 'desk-toolbar' });
    const toolbar = () => drawToolbar(toolbarEl, {
        view: desk.view, sort: desk.sort, sortKeys: sortKeys(), columns, setView, setSort, setColumns,
        edit: canEdit ? { newFolder, newTextFile, upload: ctx.upload && (() => ctx.upload(ctx.dir)) } : null,
    });
    Object.assign(desk, {
        ctx, project, line, canEdit, base, pending, surface, el, flash, fail, commit, stage, refuse,
        itemOf, selectedItems, targets, select, paintSelection, render,
    });
    const commands = makeCommands(desk);
    const { open, newFolder, newTextFile, removeSelected, copyToClip, pasteInto, duplicate, moveTo, copyTo, movePicker, startRename, canEditText, editText, openInfo, download, convert, } = commands;
    const menuActions = {
        newFolder, newTextFile, pasteInto, setView, setSort, openInfo, targets, copyToClip, movePicker,
        duplicate, removeSelected, open, editText, download, startRename, fail, convert,
        selectAll: () => select(desk.items.map((i) => i.path)),
    };
    function showMenu(x, y, restore) {
        const state = {
            sel: selectedItems(), items: desk.items, canEdit, hasClip: !!clipboard.value, view: desk.view, sort: desk.sort, sortKeys: sortKeys(), staged: desk.staged, canEditText, ctx,
        };
        openMenu({ x, y, items: fileMenuItems(state, menuActions), label: 'file actions', restore: restore || surface });
    }
    const { armDropTarget } = attachInput(Object.assign(desk, commands, { showMenu }));
    const unwatch = pending.onChange(() => {
        if (!el.isConnected) {
            unwatch();
            return;
        }
        render();
        ctx.viewChanged?.(desk.staged);
    });
    toolbar();
    render();
    el.append(h('div', { class: 'desk-path' }, crumbs, count), toolbarEl, flashEl, barBox, surface);
    if (!canEdit && ctx.readOnlyWhy)
        el.append(h('p', { class: 'muted ro-note' }, ctx.readOnlyWhy));
    warnBeforeLeaving(el, pending);
    return { el, staged: () => desk.staged, currentDir: () => ctx.dir, editText, canEditText };
}
const STATE_MARK = { new: ['+', 'new, not saved yet'], edited: ['~', 'edited, not saved yet'], moved: ['→', 'moved or renamed, not saved yet'] };
/** One file or folder as drawn, before any handler is attached. */
function itemNode(it, look) {
    const thumb = h('span', { class: 'thumb', 'aria-hidden': 'true' }, fileIcon(it.isDir ? 'dir' : it.kind, it.name));
    if (!it.isDir && it.kind === 'image' && it.origin && !it.content)
        lazyThumbnail(thumb, urls.preview(look.project, look.ref, it.origin, 'thumb256'));
    if (!it.isDir && it.kind === 'audio' && it.origin && !it.content)
        lazyThumbnail(thumb, urls.preview(look.project, look.ref, it.origin, 'cover'), { quiet: true });
    const mark = STATE_MARK[it.state];
    const text = h('span', { class: 'fname-text' }, it.name);
    const name = h('span', { class: 'fname' }, text, whereMark(look.where), mark && h('span', { class: `pmark ${it.state}`, title: mark[1] }, mark[0], h('span', { class: 'sr-only' }, ` (${mark[1].toLowerCase()})`)), !it.isDir && it.hash ? fileMarks(look.meta, it.hash) : null);
    const more = h('button', { type: 'button', class: 'more', tabindex: '-1', 'aria-label': `Actions for ${it.name}`, title: 'actions' }, '⋯');
    const node = h('div', {
        class: `item ${it.isDir ? 'dir' : 'file'}${it.state ? ` is-${it.state}` : ''}${look.viewing ? ' viewing' : ''}${look.changed ? ' changed' : ''}`,
        role: 'option', 'aria-selected': 'false', tabindex: '-1', 'data-path': it.path,
        draggable: look.draggable ? 'true' : 'false',
    }, thumb, name, ...(look.view === 'list'
        ? look.columns.map((c) => h('span', { class: `col col-${c} muted` }, COLUMN_CELL[c](it)))
        : [h('span', { class: 'size muted' }, it.isDir ? plural(it.count, 'file') : fmtBytes(it.size))]), more);
    return { node, text, more };
}
const COLUMN_LABEL = { kind: 'kind', items: 'items', size: 'size', added: 'added', changed: 'changed', by: 'changed by', plays: 'plays' };
const COLUMN_WIDTH = { kind: '110px', items: '56px', size: '88px', added: '100px', changed: '100px', by: '110px', plays: '56px' };
const COLUMN_CELL = {
    kind: (it) => kindLabel(it),
    items: (it) => (it.isDir ? String(it.count) : '–'),
    size: (it) => fmtBytes(it.size),
    added: (it) => shortWhen(it.added),
    changed: (it) => shortWhen(it.changed),
    by: (it) => it.by || '–',
    plays: (it) => (it.plays ? String(it.plays) : '–'),
};
/** The paths cut to the clipboard from this project and line. */
function cutPaths(project, line) {
    const c = clipboard.value;
    return c && c.mode === 'cut' && c.project === project && c.line === line ? new Set(c.paths) : new Set();
}
/** `root / a / b` for `dir`, one link per folder. */
function drawCrumbTrail(box, dir, link) {
    clear(box);
    box.append(link('root', ''));
    let acc = '';
    for (const part of dir ? dir.split('/') : []) {
        acc = join(acc, part);
        box.append(' / ', link(part, acc));
    }
}
/** The desktop on screen; one listener for the page's life rather than one per render. (The
 *  changes themselves are kept in sessionStorage, which is what saves them on iOS, where this
 *  question is never asked.) */
let leaving = null;
window.addEventListener('beforeunload', (e) => {
    if (leaving?.el.isConnected && leaving.pending.ops.length) {
        e.preventDefault();
        e.returnValue = '';
    }
});
/** Asks before the page is left with unsaved changes, while `el` is shown. */
function warnBeforeLeaving(el, pending) {
    leaving = { el, pending };
}
/** Which columns the list shows; a change is saved for the account straight away. */
function columnPicker(columns, setColumns) {
    const boxes = COLUMN_KEYS.map((c) => h('label', { class: 'menu-item check' }, h('input', {
        type: 'checkbox', checked: columns.includes(c),
        onchange: (e) => setColumns(e.target.checked ? [...columns, c] : columns.filter((x) => x !== c)),
    }), ` ${COLUMN_LABEL[c]}`));
    return h('details', { class: 'menu columns-menu' }, h('summary', { class: 'button small' }, 'columns'), h('div', { class: 'menu-list', role: 'group', 'aria-label': 'Columns' }, ...boxes));
}
function drawToolbar(box, { view, sort, sortKeys, columns, setView, setSort, setColumns, edit }) {
    const layout = (key) => h('button', {
        type: 'button', class: 'button small', 'aria-pressed': String(view === key), onclick: () => setView(key),
    }, key);
    // Redrawn after each column is ticked: keep the picker open and the focus where it was.
    const wasOpen = box.querySelector('.columns-menu')?.hasAttribute('open');
    const focused = box.querySelector('.columns-menu input:focus');
    const focusAt = focused ? [...box.querySelectorAll('.columns-menu input')].indexOf(focused) : -1;
    clear(box);
    box.append(h('div', { class: 'view-toggle', role: 'group', 'aria-label': 'Layout' }, layout('icons'), layout('list')), h('label', { class: 'picker' }, 'sort ', h('select', { 'aria-label': 'Sort by', onchange: (e) => setSort(e.target.value) }, sortKeys.map((k) => h('option', { value: k, selected: k === sort }, k === 'name' ? 'name' : COLUMN_LABEL[k])))), ...(view === 'list' ? [columnPicker(columns, setColumns)] : []), h('span', { class: 'spacer' }));
    if (edit) {
        box.append(h('button', { type: 'button', class: 'button small', onclick: () => edit.newFolder() }, 'new folder'), h('button', { type: 'button', class: 'button small', onclick: () => edit.newTextFile() }, 'new text file'));
        if (edit.upload)
            box.append(h('button', { type: 'button', class: 'button small', onclick: edit.upload }, 'upload here'));
    }
    const picker = box.querySelector('.columns-menu');
    if (picker && wasOpen) {
        picker.setAttribute('open', '');
        if (focusAt >= 0)
            picker.querySelectorAll('input')[focusAt]?.focus();
    }
}
