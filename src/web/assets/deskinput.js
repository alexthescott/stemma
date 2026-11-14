// How a person drives the desktop: mouse and touch (select, open, right-click, long-press, rubber
// band), drag and drop (move, copy with Alt, drop files to upload), and the keyboard. Each handler
// only decides *what* the person meant and calls a command; the commands are in deskcommands.ts.
import { clipboard } from './deskstate.js';
import { navIndex, rangeBetween, typedSoFar } from './deskplan.js';
import { attachLongPress, attachRubberBand } from './deskgestures.js';
export function attachInput(d) {
    const { ctx, project, line, canEdit, pending, surface, flash, select, paintSelection, itemOf, targets, open, startRename, removeSelected, copyToClip, pasteInto, duplicate, openInfo, moveTo, copyTo, showMenu, } = d;
    // ---- mouse and touch ----
    surface.addEventListener('pointerdown', (e) => { d.lastPointer = e.pointerType || 'mouse'; }, true);
    surface.addEventListener('click', (e) => {
        const node = e.target.closest('.item');
        if (!node || e.target.closest('input'))
            return;
        const it = itemOf(node.dataset.path);
        if (!it)
            return;
        if (d.lastPointer === 'touch' && !e.shiftKey && !d.selected.size) {
            select([it.path]);
            open(it);
            return;
        }
        if (e.shiftKey && d.anchor !== null) {
            d.selected.clear();
            for (const p of rangeBetween(d.items, d.anchor, it.path))
                d.selected.add(p);
            d.current = it.path;
            paintSelection();
            node.focus();
        }
        else if (e.metaKey || e.ctrlKey) {
            if (d.selected.has(it.path))
                d.selected.delete(it.path);
            else
                d.selected.add(it.path);
            d.anchor = it.path;
            d.current = it.path;
            paintSelection();
            node.focus();
        }
        else if (d.lastPointer === 'touch') {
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
            if (it && !d.selected.has(it.path))
                select([it.path], { focus: false });
        }
        else {
            d.selected.clear();
            paintSelection();
        }
        showMenu(e.clientX, e.clientY, node || surface);
    });
    attachLongPress(surface, (e, node) => {
        const it = node && itemOf(node.dataset.path);
        if (it && !d.selected.has(it.path))
            select([it.path], { focus: false });
        showMenu(e.clientX, e.clientY, node || surface);
    });
    attachRubberBand(surface, {
        selected: d.selected,
        getItems: () => d.items,
        paint: paintSelection,
        onClickAway: () => { d.selected.clear(); paintSelection(); surface.focus({ preventScroll: true }); },
    });
    // ---- drag and drop ----
    const MIME = 'application/x-stemma-paths';
    surface.addEventListener('dragstart', (e) => {
        const node = e.target.closest?.('.item');
        if (!node || !canEdit || d.renaming) {
            e.preventDefault();
            return;
        }
        const it = itemOf(node.dataset.path);
        if (!it)
            return;
        if (!d.selected.has(it.path))
            select([it.path], { focus: false });
        e.dataTransfer.setData(MIME, JSON.stringify({ project, line, paths: targets() }));
        e.dataTransfer.effectAllowed = 'copyMove';
        for (const p of d.selected)
            itemOf(p)?.el.classList.add('dragging');
    });
    surface.addEventListener('dragend', () => {
        for (const i of d.items)
            i.el.classList.remove('dragging');
        for (const n of d.el.querySelectorAll('.drop-target'))
            n.classList.remove('drop-target');
    });
    const ours = (e) => e.dataTransfer && [...e.dataTransfer.types].includes(MIME);
    const hasFiles = (e) => e.dataTransfer && [...e.dataTransfer.types].includes('Files');
    /** Makes `node` (a folder tile, a breadcrumb, the surface) accept dropped d.items for folder `dir`. */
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
        if (e.target.closest('input,textarea') || d.renaming)
            return;
        const mod = e.metaKey || e.ctrlKey;
        const k = e.key;
        const i = d.items.findIndex((x) => x.path === d.current);
        const go = (n) => {
            if (!d.items.length)
                return;
            const next = d.items[Math.max(0, Math.min(d.items.length - 1, n))];
            if (e.shiftKey) {
                if (d.anchor === null)
                    d.anchor = d.current ?? next.path;
                d.selected.clear();
                for (const p of rangeBetween(d.items, d.anchor, next.path))
                    d.selected.add(p);
                d.current = next.path;
                paintSelection();
                next.el.focus();
            }
            else {
                select([next.path]);
                d.anchor = next.path;
            }
            e.preventDefault();
        };
        const cols = () => {
            if (d.view === 'list' || !d.items.length)
                return 1;
            const top = d.items[0].el.offsetTop;
            return Math.max(1, d.items.filter((x) => x.el.offsetTop === top).length);
        };
        const target = navIndex(k, { at: i, view: d.view, count: d.items.length, columns: cols });
        if (target !== null)
            go(target);
        else if (k === 'Enter' && !mod) {
            const it = itemOf(d.current);
            if (it) {
                e.preventDefault();
                open(it);
            }
        }
        else if (k === ' ' && !mod) {
            const it = itemOf(d.current);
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
            if (d.selected.size)
                removeSelected();
        }
        else if (k === 'Escape') {
            d.selected.clear();
            clipboard.value = null;
            paintSelection();
        }
        else if (k === 'ContextMenu' || (k === 'F10' && e.shiftKey)) {
            e.preventDefault();
            const it = itemOf(d.current);
            const r = (it?.el || surface).getBoundingClientRect();
            showMenu(r.left + 12, r.top + 12, it?.el || surface);
        }
        else if (mod && k.toLowerCase() === 'a') {
            e.preventDefault();
            select(d.items.map((x) => x.path));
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
            openInfo(d.selected.size ? targets() : [ctx.dir]);
        }
        else if (mod && k.toLowerCase() === 'z' && !e.shiftKey && pending.ops.length) {
            e.preventDefault();
            pending.set(pending.ops.slice(0, -1));
        }
        else if (!mod && !e.altKey && k.length === 1) {
            // Type a few letters to jump to a name.
            const now = Date.now();
            d.typed = typedSoFar(d.typed, d.typedAt, k, now);
            d.typedAt = now;
            const hit = d.items.find((x) => x.name.toLowerCase().startsWith(d.typed));
            if (hit) {
                select([hit.path]);
                d.anchor = hit.path;
            }
        }
    });
    return { armDropTarget };
}
