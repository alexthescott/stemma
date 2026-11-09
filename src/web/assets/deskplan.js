// The file desktop's decisions, with no page in sight: what a folder lists, which changes a
// paste / duplicate / move would stage, where an arrow key lands. Pure functions over the model in
// editmodel.js, so they can be tested with Node (tests/ui/deskplan.test.mjs). desktop.js owns the
// elements and the state and calls these.
import { applyAll, listDir, uniqueName, parentOf, baseName, join, within, } from './editmodel.js';
import { byName, kindLabel } from './deskutil.js';
const SORTS = {
    name: (a, b) => byName(a.name, b.name),
    size: (a, b) => (b.size - a.size) || byName(a.name, b.name),
    kind: (a, b) => byName(kindLabel(a), kindLabel(b)) || byName(a.name, b.name),
};
const dirsFirst = (a, b) => (a.isDir === b.isDir ? 0 : (a.isDir ? -1 : 1));
/** How a file differs from the saved version: 'new', 'edited', 'moved', or '' when untouched. */
function fileState(f) {
    if (f.edited)
        return f.origin ? 'edited' : 'new';
    if (!f.origin)
        return 'new';
    return f.origin !== f.path ? 'moved' : '';
}
/** What `dir` shows, folders first, ordered by `sort` ('name' | 'size' | 'kind'). */
export function buildListing(staged, dir, baseDirs, sort) {
    const { dirs, files } = listDir(staged, dir, baseDirs);
    const items = [
        ...dirs.map((d) => ({
            path: d.path, name: d.name, isDir: true, size: d.size, count: d.count, state: d.state,
        })),
        ...files.map((f) => ({
            path: f.path, name: f.name, isDir: false, size: f.size, kind: f.kind, hash: f.file_hash,
            origin: f.origin, content: f.content, state: fileState(f),
        })),
    ];
    const byChosenSort = SORTS[sort];
    return items.sort((a, b) => dirsFirst(a, b) || byChosenSort(a, b));
}
/**
 * Plays one change per path over a trial copy of `staged`, so each sees the ones before it.
 * `opFor(trial, path)` returns the change, or null to skip that path, or throws to refuse.
 * Returns `{ ops }`, or `{ error }` with the plain-words reason the first refusal gave.
 */
export function planSequence(staged, paths, opFor) {
    const ops = [];
    let trial = staged;
    try {
        for (const path of paths) {
            const op = opFor(trial, path);
            if (!op)
                continue;
            trial = applyAll(trial, [op]);
            ops.push(op);
        }
    }
    catch (e) {
        return { error: e.message };
    }
    return { ops };
}
const cannotNest = (dir, from) => dir === from || within(dir, from);
/** Pasting what was cut (`clip.mode === 'cut'`) or copied into `dir`. */
export function planPaste(staged, clip, dir) {
    const cutting = clip.mode === 'cut';
    return planSequence(staged, clip.paths, (trial, from) => {
        if (!trial.exists(from))
            return null;
        if (cutting && parentOf(from) === dir)
            return null; // already there
        if (cannotNest(dir, from))
            throw new Error('A folder can’t be pasted into itself.');
        const name = uniqueName(trial, dir, baseName(from), cutting ? '' : ' copy');
        return { op: cutting ? 'move' : 'copy', from, to: join(dir, name) };
    });
}
/** Copies each path next to itself under a free "… copy" name. */
export function planDuplicate(staged, paths) {
    return planSequence(staged, paths, (trial, from) => ({
        op: 'copy',
        from,
        to: join(parentOf(from), uniqueName(trial, parentOf(from), baseName(from), ' copy')),
    }));
}
/** Moves each path into `dir`, keeping its name; paths already there are left alone. */
export function planMove(staged, paths, dir) {
    return planSequence(staged, paths, (_trial, from) => {
        if (parentOf(from) === dir)
            return null;
        if (cannotNest(dir, from))
            throw new Error('A folder can’t go inside itself.');
        return { op: 'move', from, to: join(dir, baseName(from)) };
    });
}
/** The paths from `anchor` to `target` in display order, whichever comes first. */
export function rangeBetween(items, anchor, target) {
    const a = items.findIndex((i) => i.path === anchor);
    const b = items.findIndex((i) => i.path === target);
    return items.slice(Math.min(a, b), Math.max(a, b) + 1).map((i) => i.path);
}
/**
 * Where an arrow / Home / End key points, as an item index (not yet clamped to the list), or
 * null for any other key. `at` is the current index (-1 for none); `columns()` is how many
 * items fit on a row, asked only when a vertical arrow needs it.
 */
export function navIndex(key, { at, view, count, columns }) {
    const from = (step) => (at < 0 ? 0 : at + step);
    switch (key) {
        case 'ArrowDown': return from(columns());
        case 'ArrowUp': return from(-columns());
        case 'ArrowRight': return view === 'icons' ? from(1) : null;
        case 'ArrowLeft': return view === 'icons' ? from(-1) : null;
        case 'Home': return 0;
        case 'End': return count - 1;
        default: return null;
    }
}
/** Letters typed to jump to a name pile up until `gapMs` passes without one. */
export function typedSoFar(previous, previousAt, key, now, gapMs = 700) {
    const letter = key.toLowerCase();
    return now - previousAt > gapMs ? letter : previous + letter;
}
