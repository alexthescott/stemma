// Each command stages a change (nothing reaches the store until "save version"), so they all go
// through `d.stage`.
import { h, plural } from './dom.js';
import { getText, urls } from './api.js';
import { clipboard } from './deskstate.js';
import { openTextEditor } from './texteditor.js';
import { uniqueName, nameProblem, parentOf, baseName, join, splitName } from './editmodel.js';
import { planPaste, planDuplicate, planMove } from './deskplan.js';
import { pickFolder } from './movepicker.js';
import { openInfo as showInfo } from './fileinfo.js';
import { openConvertDialog } from './convert.js';
export function makeCommands(d) {
    const { ctx, project, line, canEdit, pending, surface, flash, stage, commit, refuse, select, paintSelection, itemOf, targets } = d;
    function open(it) {
        if (!it)
            return;
        ctx.go(it.path);
    }
    function newFolder(inDir = ctx.dir) {
        if (!canEdit)
            return refuse();
        const name = uniqueName(d.staged, inDir, 'untitled folder');
        const path = join(inDir, name);
        if (stage({ op: 'mkdir', path })) {
            select([path]);
            startRename(path);
        }
    }
    function newTextFile(inDir = ctx.dir) {
        if (!canEdit)
            return refuse();
        const name = uniqueName(d.staged, inDir, 'untitled.txt');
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
            d.selected.clear();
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
    /** Selects what `plan` made; says why when it can't. */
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
        stagePlan(planPaste(d.staged, clipboard.value, dir), {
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
        stagePlan(planDuplicate(d.staged, targets()), {
            after: (ops) => select(ops.map((o) => o.to), { focus: false }),
        });
    }
    function moveTo(paths, dir) {
        stagePlan(planMove(d.staged, paths, dir), {
            after: () => { d.selected.clear(); paintSelection(); },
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
        pickFolder(d.staged, paths, (dir) => moveTo(paths, dir));
    }
    function startRename(path) {
        if (!canEdit)
            return refuse();
        const it = itemOf(path);
        if (!it)
            return;
        if (d.renaming)
            return;
        const input = h('input', { type: 'text', class: 'rename-input', value: it.name, 'aria-label': `New name for ${it.name}`, spellcheck: 'false', autocomplete: 'off' });
        d.renaming = { path };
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
            d.renaming = null;
            const restore = () => { it.el.draggable = canEdit; input.replaceWith(it.textEl); surface.focus({ preventScroll: true }); };
            if (!apply || next === it.name)
                return restore();
            const problem = nameProblem(next);
            if (problem) {
                flash(problem, true);
                d.renaming = { path };
                finished = false;
                input.focus();
                return;
            }
            const to = join(parentOf(path), next);
            const clash = d.items.find((o) => o.path !== path && o.name.toLowerCase() === next.toLowerCase());
            if (clash) {
                flash(`“${clash.name}” is already here.`, true);
                d.renaming = { path };
                finished = false;
                input.focus();
                return;
            }
            if (commit(pending.withRenamed(path, to))) {
                select([to], { focus: false });
                d.current = to;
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
    const canEditText = (entry) => canEdit && entry && entry.kind === 'text';
    function editText(path) {
        const f = d.staged.files.get(path);
        if (!f)
            return;
        if (!canEdit)
            return refuse();
        openTextEditor({
            path, size: f.size,
            load: async () => {
                if (f.content != null)
                    return f.content;
                return getText(urls.file(project, ctx.ref, f.origin));
            },
            onKeep: (text) => { if (stage({ op: 'write', path, content: text }))
                flash('edit kept. it’s saved with the other changes.'); },
        });
    }
    const openInfo = (paths) => showInfo({ staged: d.staged, ref: ctx.ref, meta: ctx.meta, itemOf }, paths);
    function download(path) {
        const f = d.staged.files.get(path);
        // A folder downloads as a zip of what the saved version holds under that name.
        const href = f ? (f.origin ? urls.file(project, ctx.ref, f.origin, true) : '') : (d.staged.isDir(path) ? urls.zip(project, ctx.ref, path) : '');
        if (!href)
            return;
        const a = h('a', { href, download: f ? baseName(path) : `${baseName(path)}.zip` });
        document.body.append(a);
        a.click();
        a.remove();
    }
    /** Lands next to the original, under a name not yet taken when the person adds it. */
    function convert(it, format) {
        if (!it.origin)
            return;
        openConvertDialog({
            project, ref: ctx.ref, path: it.origin, format,
            add: canEdit ? (id, size, name) => {
                const dir = parentOf(it.path);
                const path = join(dir, uniqueName(d.staged, dir, name));
                if (!stage({ op: 'converted', path, id, size }))
                    return false;
                select([path], { focus: false });
                flash(`${baseName(path)} added. it’s saved with the other changes.`);
                return true;
            } : null,
        });
    }
    return {
        convert, open, newFolder, newTextFile, removeSelected, copyToClip, pasteInto, duplicate, moveTo, copyTo,
        movePicker, startRename, canEditText, editText, openInfo, download,
    };
}
