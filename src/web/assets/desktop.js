// The files of one version, laid out like a desktop: icons or a list, click to select, double-click
// to open, right-click for the menu, drag to move, F2 to rename. Changes don't touch the store
// as you make them. They collect in a "pending changes" bar and become one new version when you
// press "save version" (see editmodel.js and src/repo/edit.rs).
import { h, clear, fmtBytes } from './dom.js';
import { urls, ApiError } from './api.js';
import { icon } from './viewer.js';
import { getTrack, onChange as onTrackChange } from './player.js';
import { trackKey } from './queue.js';
import { watchAudioRows } from './waveprefetch.js';
import { fileMarks } from './filemeta.js';
import { openMenu } from './contextmenu.js';
import { openTextEditor } from './texteditor.js';
import { applyAll, uniqueName, nameProblem, parentOf, baseName, join, within, splitName, } from './editmodel.js';
import { kindLabel, plural, lazyThumbnail } from './deskutil.js';
import { uiPref, saveUiPref } from './prefs.js';
import { buildListing, planPaste, planDuplicate, planMove, rangeBetween, navIndex, typedSoFar, } from './deskplan.js';
import { drawPendingBar } from './pendingbar.js';
import { pickFolder } from './movepicker.js';
import { openInfo as showInfo } from './fileinfo.js';
import { fileMenuItems } from './deskmenu.js';
import { attachLongPress, attachRubberBand } from './deskgestures.js';
import { clipboard } from './deskstate.js';
/**
 * ctx: {
 *   project, line, ref,            which version is shown (ref: full snapshot id)
 *   base: Tree, baseDirs: Set,     that version's files, and every folder in it
 *   pending,                       the shared list of pending changes (editmodel.pendingFor)
 *   dir, viewed,                   folder being shown; file open in the viewer, if any
 *   hrefFor(path), go(path),       link to / navigate to a folder or file
 *   edit: null | { line, createFrom, base, saved(line) },   null = read only
 *   readOnlyWhy,                   shown when edit is null
 *   meta, eraseFrom(path, isDir),  labels/notes; owner-only "erase from history"
 *   upload(dir, items?),           open the upload dialog aimed at a folder
 *   viewChanged()                  called after the pending changes change
 * }
 * Returns { el, staged(), currentDir(), editText(path), canEditText(entry) }.
 */
export function fileDesktop(ctx) {
    const { project, line, base, baseDirs, pending } = ctx;
    const canEdit = !!ctx.edit;
    const desk = {
        staged: base,
        view: uiPref('fileView', 'icons', ['icons', 'list']),
        sort: uiPref('fileSort', 'name', ['name', 'size', 'kind']),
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
    };
    const selected = desk.selected;
    // ---- parts of the page ----
    const flashEl = h('p', { class: 'flash', role: 'status', 'aria-live': 'polite', hidden: true });
    let flashTimer = 0;
    const flash = (text, bad = false) => {
        flashEl.textContent = text;
        flashEl.classList.toggle('bad', bad);
        flashEl.hidden = !text;
        clearTimeout(flashTimer);
        if (text)
            flashTimer = setTimeout(() => { flashEl.hidden = true; }, bad ? 7000 : 3500);
    };
    const fail = (err) => flash(err instanceof ApiError ? err.message : (err?.message || 'something went wrong'), true);
    const surface = h('div', { class: 'surface', role: 'listbox', 'aria-multiselectable': 'true', 'aria-label': 'Files', tabindex: '0' });
    const crumbs = h('nav', { class: 'crumbs', 'aria-label': 'Folder' });
    const count = h('span', { class: 'muted count', 'aria-live': 'polite' });
    const barBox = h('div', { class: 'pending-bar-box' });
    const el = h('div', { class: 'desktop' });
    // ---- staging a change ----
    /** Checks a new list of changes against the version; shows why not, or keeps it. */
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
    // ---- the shown list ----
    const listing = () => buildListing(desk.staged, ctx.dir, baseDirs, desk.sort);
    const STATE_MARK = { new: ['+', 'New, not saved yet'], edited: ['~', 'Edited, not saved yet'], moved: ['→', 'Moved or renamed, not saved yet'] };
    function itemEl(it) {
        const thumb = h('span', { class: 'thumb', 'aria-hidden': 'true' }, icon(it.isDir ? 'dir' : it.kind));
        if (!it.isDir && it.kind === 'image' && it.origin && !it.content)
            lazyThumbnail(thumb, urls.preview(project, ctx.ref, it.origin, 'thumb256'));
        // Audio shows its embedded cover art when it has some, the plain icon otherwise.
        if (!it.isDir && it.kind === 'audio' && it.origin && !it.content)
            lazyThumbnail(thumb, urls.preview(project, ctx.ref, it.origin, 'cover'), { quiet: true });
        const mark = STATE_MARK[it.state];
        const text = h('span', { class: 'fname-text' }, it.name);
        const name = h('span', { class: 'fname' }, text, mark && h('span', { class: `pmark ${it.state}`, title: mark[1] }, mark[0], h('span', { class: 'sr-only' }, ` (${mark[1].toLowerCase()})`)), !it.isDir && it.hash ? fileMarks(ctx.meta, it.hash) : null);
        const more = h('button', { type: 'button', class: 'more', tabindex: '-1', 'aria-label': `Actions for ${it.name}`, title: 'Actions' }, '⋯');
        const sizeText = it.isDir ? (desk.view === 'list' ? `${plural(it.count, 'file')} · ${fmtBytes(it.size)}` : plural(it.count, 'file')) : fmtBytes(it.size);
        const node = h('div', {
            class: `item ${it.isDir ? 'dir' : 'file'}${it.state ? ` is-${it.state}` : ''}${ctx.viewed === it.path ? ' viewing' : ''}`,
            role: 'option', 'aria-selected': 'false', tabindex: '-1', 'data-path': it.path,
            draggable: canEdit ? 'true' : 'false',
        }, thumb, name, h('span', { class: 'kind muted' }, kindLabel(it)), h('span', { class: 'size muted' }, sizeText), more);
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
    function render() {
        try {
            desk.staged = applyAll(base, pending.ops);
        }
        catch (e) {
            // The saved version changed under these edits, or storage held something stale: start clean.
            pending.set([]);
            desk.staged = base;
            flash(`your pending changes no longer fit this version and were dropped. (${e.message})`, true);
        }
        // Walk up to a folder that still exists (the one we were in may have been moved or deleted).
        let dir = ctx.dir;
        while (dir && !desk.staged.isDir(dir))
            dir = parentOf(dir);
        if (dir !== ctx.dir) {
            ctx.dir = dir;
            if (!desk.renaming)
                ctx.go(dir);
        }
        desk.items = listing();
        desk.byPath = new Map(desk.items.map((i) => [i.path, i]));
        desk.painted = null;
        for (const p of [...selected])
            if (!desk.items.some((i) => i.path === p))
                selected.delete(p);
        surface.className = `surface as-${desk.view}`;
        clear(surface);
        if (desk.view === 'list') {
            surface.append(h('div', { class: 'item-head', 'aria-hidden': 'true' }, h('span'), colHead('name', 'Name'), colHead('kind', 'Kind'), colHead('size', 'Size'), h('span')));
        }
        const audio = [];
        for (const it of desk.items) {
            surface.append(itemEl(it));
            if (!it.isDir && it.kind === 'audio' && it.origin && it.hash) {
                audio.push({ el: it.el, key: it.hash, url: urls.preview(project, ctx.ref, it.origin, 'waveform') });
            }
        }
        watchAudioRows(audio);
        if (!desk.items.length) {
            surface.append(h('p', { class: 'empty-folder muted' }, canEdit ? 'This folder is empty. Right-click for new folder or new text file, or drop files here.' : 'This folder is empty.'));
        }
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
        const b = h('button', { type: 'button', class: 'colhead', 'aria-pressed': String(desk.sort === key), tabindex: '-1', onclick: () => setSort(key) }, label, desk.sort === key ? ' ▾' : '');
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
        } // the page moved on: stop listening
        desk.items.forEach(markCurrent);
    });
    // Applies selection / cut / keyboard-focus state to the item elements. After the first paint
    // only the items whose state changed are touched, so a click costs O(changed), not O(folder).
    function paintSelection() {
        const cutNow = clipboard.value && clipboard.value.mode === 'cut' && clipboard.value.project === project && clipboard.value.line === line ? new Set(clipboard.value.paths) : new Set();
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
    /** What a command applies to: the selection, minus anything inside another selected folder. */
    const targets = () => {
        const paths = [...selected];
        return paths.filter((p) => !paths.some((q) => q !== p && within(p, q)));
    };
    function drawCrumbs() {
        clear(crumbs);
        const parts = ctx.dir ? ctx.dir.split('/') : [];
        const mk = (label, path) => {
            const a = h('a', { href: ctx.hrefFor(path), 'data-drop': path }, label);
            armDropTarget(a, path);
            return a;
        };
        crumbs.append(mk('root', ''));
        let acc = '';
        for (const part of parts) {
            acc = join(acc, part);
            crumbs.append(' / ', mk(part, acc));
        }
    }
    // ---- pending changes bar ----
    const drawBar = () => drawPendingBar(barBox, { pending, project, edit: ctx.edit });
    // ---- toolbar ----
    const seg = (key, label, group, get, set) => h('button', {
        type: 'button', class: 'button small', 'aria-pressed': String(get() === key), onclick: () => set(key),
    }, label);
    function setView(v) { desk.view = v; saveUiPref('fileView', v); render(); toolbar(); }
    function setSort(s) { desk.sort = s; saveUiPref('fileSort', s); render(); toolbar(); }
    const toolbarEl = h('div', { class: 'desk-toolbar' });
    function toolbar() {
        clear(toolbarEl);
        toolbarEl.append(h('div', { class: 'view-toggle', role: 'group', 'aria-label': 'Layout' }, seg('icons', 'icons', 'view', () => desk.view, setView), seg('list', 'list', 'view', () => desk.view, setView)), h('label', { class: 'picker' }, 'sort ', h('select', { 'aria-label': 'Sort by', onchange: (e) => setSort(e.target.value) }, ['name', 'size', 'kind'].map((k) => h('option', { value: k, selected: k === desk.sort }, k)))), h('span', { class: 'spacer' }), count);
        if (canEdit) {
            toolbarEl.append(h('button', { type: 'button', class: 'button small', onclick: () => newFolder() }, 'new folder'), h('button', { type: 'button', class: 'button small', onclick: () => newTextFile() }, 'new text file'), ctx.upload && h('button', { type: 'button', class: 'button small', onclick: () => ctx.upload(ctx.dir) }, 'upload here'));
        }
    }
    // ---- commands ----
    function open(it) {
        if (!it)
            return;
        ctx.go(it.path);
    }
    function newFolder(inDir = ctx.dir) {
        if (!canEdit)
            return refuse();
        const name = uniqueName(desk.staged, inDir, 'untitled folder');
        const path = join(inDir, name);
        if (stage({ op: 'mkdir', path })) {
            select([path]);
            startRename(path);
        }
    }
    function newTextFile(inDir = ctx.dir) {
        if (!canEdit)
            return refuse();
        const name = uniqueName(desk.staged, inDir, 'untitled.txt');
        const path = join(inDir, name);
        if (stage({ op: 'write', path, content: '' })) {
            select([path]);
            startRename(path);
        }
    }
    function removeSelected() {
        if (!canEdit)
            return refuse();
        const paths = targets();
        if (!paths.length)
            return;
        const ok = stage(...paths.map((path) => ({ op: 'delete', path })));
        if (ok) {
            selected.clear();
            flash(`${plural(paths.length, 'item')} deleted. It’s only removed from the next version; older versions keep it.`);
        }
    }
    function copyToClip(mode) {
        const paths = targets();
        if (!paths.length)
            return;
        if (mode === 'cut' && !canEdit)
            return refuse();
        clipboard.value = { project, line, mode, paths };
        paintSelection();
        flash(`${plural(paths.length, 'item')} ${mode === 'cut' ? 'cut' : 'copied'}. Open a folder and paste.`);
    }
    /** Stages `plan` (from deskplan.js) and selects what it made; says why when it can't. */
    function stagePlan(plan, { emptyText, after }) {
        if (plan.error)
            return flash(plan.error, true);
        if (!plan.ops.length)
            return emptyText ? flash(emptyText) : undefined;
        if (stage(...plan.ops))
            after(plan.ops);
    }
    function pasteInto(dir = ctx.dir) {
        if (!canEdit)
            return refuse();
        if (!clipboard.value || clipboard.value.project !== project || clipboard.value.line !== line) {
            return flash('nothing to paste here. cut or copy something in this project first.', true);
        }
        const cut = clipboard.value.mode === 'cut';
        stagePlan(planPaste(desk.staged, clipboard.value, dir), {
            emptyText: 'nothing to paste.',
            after: (ops) => {
                if (cut)
                    clipboard.value = null;
                select(ops.map((o) => o.to).filter((p) => parentOf(p) === ctx.dir), { focus: false });
            },
        });
    }
    function duplicate() {
        if (!canEdit)
            return refuse();
        stagePlan(planDuplicate(desk.staged, targets()), {
            after: (ops) => select(ops.map((o) => o.to), { focus: false }),
        });
    }
    function moveTo(paths, dir) {
        stagePlan(planMove(desk.staged, paths, dir), {
            after: () => { selected.clear(); paintSelection(); },
        });
    }
    function copyTo(paths, dir) {
        const ops = paths.map((from) => ({ op: 'copy', from, to: join(dir, baseName(from)) }));
        stage(...ops);
    }
    function movePicker() {
        if (!canEdit)
            return refuse();
        const paths = targets();
        if (!paths.length)
            return;
        pickFolder(desk.staged, paths, (dir) => moveTo(paths, dir));
    }
    // ---- rename, in place ----
    function startRename(path) {
        if (!canEdit)
            return refuse();
        const it = itemOf(path);
        if (!it)
            return;
        if (desk.renaming)
            return;
        const input = h('input', { type: 'text', class: 'rename-input', value: it.name, 'aria-label': `New name for ${it.name}`, spellcheck: 'false', autocomplete: 'off' });
        desk.renaming = { path };
        it.textEl.replaceWith(input);
        it.el.draggable = false;
        it.el.scrollIntoView({ block: 'nearest' });
        input.focus();
        const { stem } = it.isDir ? { stem: it.name } : splitName(it.name);
        input.setSelectionRange(0, stem.length);
        let finished = false;
        const done = (apply) => {
            if (finished)
                return;
            finished = true;
            const next = input.value.trim();
            desk.renaming = null;
            const restore = () => { it.el.draggable = canEdit; input.replaceWith(it.textEl); surface.focus({ preventScroll: true }); };
            if (!apply || next === it.name)
                return restore();
            const problem = nameProblem(next);
            if (problem) {
                flash(problem, true);
                desk.renaming = { path };
                finished = false;
                input.focus();
                return;
            }
            const to = join(parentOf(path), next);
            const clash = desk.items.find((o) => o.path !== path && o.name.toLowerCase() === next.toLowerCase());
            if (clash) {
                flash(`“${clash.name}” is already here.`, true);
                desk.renaming = { path };
                finished = false;
                input.focus();
                return;
            }
            if (commit(pending.withRenamed(path, to))) {
                select([to], { focus: false });
                desk.current = to;
                surface.focus({ preventScroll: true });
                if (ctx.viewed === path)
                    ctx.go(ctx.dir);
            }
            else
                restore();
        };
        input.addEventListener('keydown', (e) => {
            e.stopPropagation();
            if (e.key === 'Enter') {
                e.preventDefault();
                done(true);
            }
            else if (e.key === 'Escape') {
                e.preventDefault();
                done(false);
            }
        });
        input.addEventListener('blur', () => done(true));
        input.addEventListener('pointerdown', (e) => e.stopPropagation());
        input.addEventListener('dblclick', (e) => e.stopPropagation());
    }
    // ---- text editing ----
    const canEditText = (entry) => canEdit && entry && entry.kind === 'text';
    function editText(path) {
        const f = desk.staged.files.get(path);
        if (!f)
            return;
        if (!canEdit)
            return refuse();
        openTextEditor({
            path, size: f.size,
            load: async () => {
                if (f.content != null)
                    return f.content;
                const res = await fetch(urls.file(project, ctx.ref, f.origin), { credentials: 'same-origin' });
                if (!res.ok)
                    throw new Error(String(res.status));
                return res.text();
            },
            onKeep: (text) => { if (stage({ op: 'write', path, content: text }))
                flash('edit kept. it’s saved with the other changes.'); },
        });
    }
    // ---- info ----
    const openInfo = (paths) => showInfo({ staged: desk.staged, ref: ctx.ref, meta: ctx.meta, itemOf }, paths);
    function download(path) {
        const f = desk.staged.files.get(path);
        // A folder downloads as a zip of what the saved version holds under that name.
        const href = f ? (f.origin ? urls.file(project, ctx.ref, f.origin, true) : '') : (desk.staged.isDir(path) ? urls.zip(project, ctx.ref, path) : '');
        if (!href)
            return;
        const a = h('a', { href, download: f ? baseName(path) : `${baseName(path)}.zip` });
        document.body.append(a);
        a.click();
        a.remove();
    }
    // ---- menus ----
    const menuActions = {
        newFolder, newTextFile, pasteInto, setView, setSort, openInfo, targets, copyToClip, movePicker,
        duplicate, removeSelected, open, editText, download, startRename, fail,
        selectAll: () => select(desk.items.map((i) => i.path)),
    };
    function showMenu(x, y, restore) {
        const state = {
            sel: selectedItems(), items: desk.items, canEdit, hasClip: !!clipboard.value, view: desk.view, sort: desk.sort, staged: desk.staged, canEditText, ctx,
        };
        openMenu({ x, y, items: fileMenuItems(state, menuActions), label: 'File actions', restore: restore || surface });
    }
    // ---- mouse and touch ----
    surface.addEventListener('pointerdown', (e) => { desk.lastPointer = e.pointerType || 'mouse'; }, true);
    surface.addEventListener('click', (e) => {
        const node = e.target.closest('.item');
        if (!node || e.target.closest('input'))
            return;
        const it = itemOf(node.dataset.path);
        if (!it)
            return;
        if (desk.lastPointer === 'touch' && !e.shiftKey && !selected.size) {
            select([it.path]);
            open(it);
            return;
        }
        if (e.shiftKey && desk.anchor !== null) {
            selected.clear();
            for (const p of rangeBetween(desk.items, desk.anchor, it.path))
                selected.add(p);
            desk.current = it.path;
            paintSelection();
            node.focus();
        }
        else if (e.metaKey || e.ctrlKey) {
            if (selected.has(it.path))
                selected.delete(it.path);
            else
                selected.add(it.path);
            desk.anchor = it.path;
            desk.current = it.path;
            paintSelection();
            node.focus();
        }
        else if (desk.lastPointer === 'touch') {
            open(it);
        }
        else {
            select([it.path]);
        }
    });
    surface.addEventListener('dblclick', (e) => {
        const node = e.target.closest('.item');
        if (!node || e.target.closest('input,.more'))
            return;
        open(itemOf(node.dataset.path));
    });
    surface.addEventListener('contextmenu', (e) => {
        if (e.target.closest('input,textarea'))
            return;
        e.preventDefault();
        const node = e.target.closest('.item');
        if (node) {
            const it = itemOf(node.dataset.path);
            if (it && !selected.has(it.path))
                select([it.path], { focus: false });
        }
        else {
            selected.clear();
            paintSelection();
        }
        showMenu(e.clientX, e.clientY, node || surface);
    });
    attachLongPress(surface, (e, node) => {
        const it = node && itemOf(node.dataset.path);
        if (it && !selected.has(it.path))
            select([it.path], { focus: false });
        showMenu(e.clientX, e.clientY, node || surface);
    });
    attachRubberBand(surface, {
        selected,
        getItems: () => desk.items,
        paint: paintSelection,
        onClickAway: () => { selected.clear(); paintSelection(); surface.focus({ preventScroll: true }); },
    });
    // ---- drag and drop ----
    const MIME = 'application/x-stemma-paths';
    surface.addEventListener('dragstart', (e) => {
        const node = e.target.closest?.('.item');
        if (!node || !canEdit || desk.renaming) {
            e.preventDefault();
            return;
        }
        const it = itemOf(node.dataset.path);
        if (!it)
            return;
        if (!selected.has(it.path))
            select([it.path], { focus: false });
        e.dataTransfer.setData(MIME, JSON.stringify({ project, line, paths: targets() }));
        e.dataTransfer.effectAllowed = 'copyMove';
        for (const p of selected)
            itemOf(p)?.el.classList.add('dragging');
    });
    surface.addEventListener('dragend', () => {
        for (const i of desk.items)
            i.el.classList.remove('dragging');
        for (const n of el.querySelectorAll('.drop-target'))
            n.classList.remove('drop-target');
    });
    const ours = (e) => e.dataTransfer && [...e.dataTransfer.types].includes(MIME);
    const hasFiles = (e) => e.dataTransfer && [...e.dataTransfer.types].includes('Files');
    /** Makes `node` (a folder tile, a breadcrumb, the surface) accept dropped desk.items for folder `dir`. */
    function armDropTarget(node, dir) {
        node.addEventListener('dragover', (e) => {
            if (!canEdit)
                return;
            if (ours(e)) {
                e.preventDefault();
                e.dataTransfer.dropEffect = e.altKey ? 'copy' : 'move';
                node.classList.add('drop-target');
            }
            else if (hasFiles(e) && ctx.upload) {
                e.preventDefault();
                e.dataTransfer.dropEffect = 'copy';
                node.classList.add('drop-target');
            }
        });
        node.addEventListener('dragleave', (e) => { if (!node.contains(e.relatedTarget))
            node.classList.remove('drop-target'); });
        node.addEventListener('drop', async (e) => {
            node.classList.remove('drop-target');
            if (!canEdit)
                return;
            if (ours(e)) {
                e.preventDefault();
                e.stopPropagation();
                let data;
                try {
                    data = JSON.parse(e.dataTransfer.getData(MIME));
                }
                catch {
                    return;
                }
                if (data.project !== project || data.line !== line)
                    return flash('that belongs to another project or line.', true);
                if (e.altKey)
                    copyTo(data.paths, dir);
                else
                    moveTo(data.paths, dir);
            }
            else if (hasFiles(e) && ctx.upload) {
                e.preventDefault();
                e.stopPropagation(); // not the page-wide "upload a new version" drop
                ctx.upload(dir, e.dataTransfer);
            }
        });
    }
    // The surface itself means "this folder"; folder tiles arm themselves as they are made.
    armDropTarget(surface, ctx.dir);
    // ---- keyboard ----
    surface.addEventListener('keydown', (e) => {
        if (e.target.closest('input,textarea') || desk.renaming)
            return;
        const mod = e.metaKey || e.ctrlKey;
        const k = e.key;
        const i = desk.items.findIndex((x) => x.path === desk.current);
        const go = (n) => {
            if (!desk.items.length)
                return;
            const next = desk.items[Math.max(0, Math.min(desk.items.length - 1, n))];
            if (e.shiftKey) {
                if (desk.anchor === null)
                    desk.anchor = desk.current ?? next.path;
                selected.clear();
                for (const p of rangeBetween(desk.items, desk.anchor, next.path))
                    selected.add(p);
                desk.current = next.path;
                paintSelection();
                next.el.focus();
            }
            else {
                select([next.path]);
                desk.anchor = next.path;
            }
            e.preventDefault();
        };
        const cols = () => {
            if (desk.view === 'list' || !desk.items.length)
                return 1;
            const top = desk.items[0].el.offsetTop;
            return Math.max(1, desk.items.filter((x) => x.el.offsetTop === top).length);
        };
        const target = navIndex(k, { at: i, view: desk.view, count: desk.items.length, columns: cols });
        if (target !== null)
            go(target);
        else if (k === 'Enter' && !mod) {
            const it = itemOf(desk.current);
            if (it) {
                e.preventDefault();
                open(it);
            }
        }
        else if (k === ' ' && !mod) {
            const it = itemOf(desk.current);
            if (it && !it.isDir) {
                e.preventDefault();
                open(it);
            }
        }
        else if (k === 'F2') {
            e.preventDefault();
            if (targets().length === 1)
                startRename(targets()[0]);
        }
        else if (k === 'Delete' || k === 'Backspace') {
            e.preventDefault();
            if (selected.size)
                removeSelected();
        }
        else if (k === 'Escape') {
            selected.clear();
            clipboard.value = null;
            paintSelection();
        }
        else if (k === 'ContextMenu' || (k === 'F10' && e.shiftKey)) {
            e.preventDefault();
            const it = itemOf(desk.current);
            const r = (it?.el || surface).getBoundingClientRect();
            showMenu(r.left + 12, r.top + 12, it?.el || surface);
        }
        else if (mod && k.toLowerCase() === 'a') {
            e.preventDefault();
            select(desk.items.map((x) => x.path));
        }
        else if (mod && k.toLowerCase() === 'c') {
            e.preventDefault();
            copyToClip('copy');
        }
        else if (mod && k.toLowerCase() === 'x') {
            e.preventDefault();
            copyToClip('cut');
        }
        else if (mod && k.toLowerCase() === 'v') {
            e.preventDefault();
            pasteInto(targets().length === 1 && itemOf(targets()[0])?.isDir ? targets()[0] : ctx.dir);
        }
        else if (mod && k.toLowerCase() === 'd') {
            e.preventDefault();
            duplicate();
        }
        else if (mod && k.toLowerCase() === 'i') {
            e.preventDefault();
            openInfo(selected.size ? targets() : [ctx.dir]);
        }
        else if (mod && k.toLowerCase() === 'z' && !e.shiftKey && pending.ops.length) {
            e.preventDefault();
            pending.set(pending.ops.slice(0, -1));
        }
        else if (!mod && !e.altKey && k.length === 1) {
            // Type a few letters to jump to a name.
            const now = Date.now();
            desk.typed = typedSoFar(desk.typed, desk.typedAt, k, now);
            desk.typedAt = now;
            const hit = desk.items.find((x) => x.name.toLowerCase().startsWith(desk.typed));
            if (hit) {
                select([hit.path]);
                desk.anchor = hit.path;
            }
        }
    });
    // ---- put it together ----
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
    el.append(crumbs, toolbarEl, flashEl, barBox, surface);
    if (!canEdit && ctx.readOnlyWhy)
        el.append(h('p', { class: 'muted ro-note' }, ctx.readOnlyWhy));
    const guard = (e) => {
        if (!el.isConnected) {
            window.removeEventListener('beforeunload', guard);
            return;
        }
        if (pending.ops.length) {
            e.preventDefault();
            e.returnValue = '';
        }
    };
    window.addEventListener('beforeunload', guard);
    return { el, staged: () => desk.staged, currentDir: () => ctx.dir, editText, canEditText };
}
