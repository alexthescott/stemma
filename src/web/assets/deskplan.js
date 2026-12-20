import { byName } from './dom.js';
// Pure functions over editmodel.ts, tested with Node (tests/ui/deskplan.test.mjs); desktop.ts owns
// the elements and the state and calls these.
import { applyAll, listDir, uniqueName, parentOf, baseName, join, within, } from './editmodel.js';
import { kindLabel } from './deskutil.js';
export const SORT_KEYS = ['name', 'kind', 'items', 'size', 'added', 'changed', 'by', 'plays'];
export const COLUMN_KEYS = ['kind', 'items', 'size', 'added', 'changed', 'by', 'plays'];
export const DEFAULT_COLUMNS = ['kind', 'items', 'size', 'changed'];
/** Columns that need the version's history (`/dates`). */
export const DATED = new Set(['added', 'changed', 'by']);
/** The shown columns from the stored setting, in drawing order; the default when unset or bad. */
export function parseColumns(stored) {
    if (stored == null)
        return DEFAULT_COLUMNS;
    const shown = stored ? stored.split(',') : [];
    if (!shown.every((c) => COLUMN_KEYS.includes(c)))
        return DEFAULT_COLUMNS;
    return COLUMN_KEYS.filter((c) => shown.includes(c));
}
// Biggest, newest and most played first; unknown values last.
const most = (pick) => (a, b) => ((pick(b) ?? -1) - (pick(a) ?? -1)) || byName(a.name, b.name);
const SORTS = {
    name: (a, b) => byName(a.name, b.name),
    size: most((i) => i.size),
    kind: (a, b) => byName(kindLabel(a), kindLabel(b)) || byName(a.name, b.name),
    items: most((i) => i.count),
    added: most((i) => i.added),
    changed: most((i) => i.changed),
    by: (a, b) => (!a.by === !b.by ? byName(a.by || '', b.by || '') : (a.by ? -1 : 1)) || byName(a.name, b.name),
    plays: most((i) => i.plays),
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
/** A file's dates and plays, when it holds saved content. */
function fileFacts(f, info) {
    const saved = !f.edited && f.origin ? info.dates?.get(f.origin) : undefined;
    const plays = f.file_hash && info.plays ? info.plays(f.file_hash) : undefined;
    return { added: saved?.added, changed: saved?.changed, by: saved?.by, plays };
}
/** Folders first, then by `sort`. */
export function buildListing(staged, dir, baseDirs, sort, info = {}) {
    const { dirs, files } = listDir(staged, dir, baseDirs);
    const folders = new Map(dirs.map((d) => [d.name, {
            path: d.path, name: d.name, isDir: true, size: d.size, count: d.count, state: d.state,
        }]));
    // A folder's dates and plays sum up the files anywhere inside it.
    const prefix = dir ? `${dir}/` : '';
    for (const [k, f] of staged.files) {
        if (!k.startsWith(prefix))
            continue;
        const rest = k.slice(prefix.length);
        const slash = rest.indexOf('/');
        if (slash === -1)
            continue;
        const d = folders.get(rest.slice(0, slash));
        const x = fileFacts(f, info);
        if (x.added != null && (d.added == null || x.added < d.added))
            d.added = x.added;
        if (x.changed != null && (d.changed == null || x.changed > d.changed)) {
            d.changed = x.changed;
            d.by = x.by;
        }
        if (x.plays != null)
            d.plays = (d.plays || 0) + x.plays;
    }
    const items = [
        ...folders.values(),
        ...files.map((f) => ({
            path: f.path, name: f.name, isDir: false, size: f.size, kind: f.kind, hash: f.file_hash,
            origin: f.origin, content: f.content, state: fileState(f), ...fileFacts(f, info),
        })),
    ];
    const byChosenSort = SORTS[sort];
    return items.sort((a, b) => dirsFirst(a, b) || byChosenSort(a, b));
}
/** Plays one change per path over a trial copy of `staged`, so each sees the ones before it.
  *  `opFor` returns null to skip a path or throws to refuse; the first refusal becomes `{ error }`. */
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
export function planPaste(staged, clip, dir) {
    const cutting = clip.mode === 'cut';
    return planSequence(staged, clip.paths, (trial, from) => {
        if (!trial.exists(from))
            return null;
        if (cutting && parentOf(from) === dir)
            return null;
        if (cannotNest(dir, from))
            throw new Error('A folder can’t be pasted into itself.');
        const name = uniqueName(trial, dir, baseName(from), cutting ? '' : ' copy');
        return { op: cutting ? 'move' : 'copy', from, to: join(dir, name) };
    });
}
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
/** An item index not yet clamped to the list, or null for any other key. `at` is -1 for none;
  *  `columns()` is asked only when a vertical arrow needs it. */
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
const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];
/** "4 h ago" within the week, "12 nov" this year, "12 nov 2025" before. Local time. */
export function shortWhen(ts, now = Date.now() / 1000) {
    if (ts == null)
        return '–';
    const s = now - ts;
    if (s < 60)
        return 'just now';
    if (s < 3600)
        return `${Math.floor(s / 60)} min ago`;
    if (s < 86400)
        return `${Math.floor(s / 3600)} h ago`;
    if (s < 7 * 86400)
        return `${Math.floor(s / 86400)} d ago`;
    const d = new Date(ts * 1000);
    const year = d.getFullYear() === new Date(now * 1000).getFullYear() ? '' : ` ${d.getFullYear()}`;
    return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`;
}
