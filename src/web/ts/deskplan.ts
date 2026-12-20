import { byName } from './dom.js';
// Pure functions over editmodel.ts, tested with Node (tests/ui/deskplan.test.mjs); desktop.ts owns
// the elements and the state and calls these.
import {
  applyAll, listDir, uniqueName, parentOf, baseName, join, within,
} from './editmodel.js';
import type { EditOp, StagedFile, Tree } from './editmodel.js';
import { kindLabel } from './deskutil.js';

export type SortKey = 'name' | 'size' | 'kind' | 'items' | 'added' | 'changed' | 'by' | 'plays';
export const SORT_KEYS: SortKey[] = ['name', 'kind', 'items', 'size', 'added', 'changed', 'by', 'plays'];
/** The list view's optional columns, in the order they are drawn. Kept in `ui.fileColumns`
 *  (repo/prefs.rs, FILE_COLUMNS). */
export type ColumnKey = Exclude<SortKey, 'name'>;
export const COLUMN_KEYS: ColumnKey[] = ['kind', 'items', 'size', 'added', 'changed', 'by', 'plays'];
export const DEFAULT_COLUMNS: ColumnKey[] = ['kind', 'items', 'size', 'changed'];
/** Columns that need the version's history (`/dates`). */
export const DATED: ReadonlySet<SortKey> = new Set(['added', 'changed', 'by']);

/** The shown columns from the stored setting, in drawing order; the default when unset or bad. */
export function parseColumns(stored: string | undefined): ColumnKey[] {
  if (stored == null) return DEFAULT_COLUMNS;
  const shown = stored ? stored.split(',') : [];
  if (!shown.every((c) => (COLUMN_KEYS as string[]).includes(c))) return DEFAULT_COLUMNS;
  return COLUMN_KEYS.filter((c) => shown.includes(c));
}

/** When each saved file was added and last changed, and by whom, by its path in the version. */
export type DatesByPath = Map<string, { added: number; changed: number; by: string }>;
export interface ListingInfo { dates?: DatesByPath | null; plays?: (hash: string) => number }
export type DeskView = 'icons' | 'list';
export interface DeskItem {
  path: string;
  name: string;
  isDir: boolean;
  size: number;
  state: string;
  count?: number;
  kind?: string;
  /** Unix seconds; a folder takes the earliest of its files. Unknown until the dates load, and
   *  for anything not saved yet. */
  added?: number;
  /** A folder takes its most recently changed file, and that file's author. */
  changed?: number;
  by?: string;
  plays?: number;
  hash?: string | null;
  origin?: string | null;
  content?: string;
  el?: HTMLElement;
  textEl?: HTMLElement;
}
export type DrawnItem = DeskItem & { el: HTMLElement; textEl: HTMLElement };
export interface Clipboard { project: string; line: string; mode: 'cut' | 'copy'; paths: string[] }
export type ChangePlan = { ops: EditOp[]; error?: undefined } | { error: string; ops?: undefined };

// Biggest, newest and most played first; unknown values last.
const most = (pick: (i: DeskItem) => number | undefined) => (a: DeskItem, b: DeskItem) =>
  ((pick(b) ?? -1) - (pick(a) ?? -1)) || byName(a.name, b.name);
const SORTS: Record<SortKey, (a: DeskItem, b: DeskItem) => number> = {
  name: (a, b) => byName(a.name, b.name),
  size: most((i) => i.size),
  kind: (a, b) => byName(kindLabel(a), kindLabel(b)) || byName(a.name, b.name),
  items: most((i) => i.count),
  added: most((i) => i.added),
  changed: most((i) => i.changed),
  by: (a, b) => (!a.by === !b.by ? byName(a.by || '', b.by || '') : (a.by ? -1 : 1)) || byName(a.name, b.name),
  plays: most((i) => i.plays),
};

const dirsFirst = (a: DeskItem, b: DeskItem) => (a.isDir === b.isDir ? 0 : (a.isDir ? -1 : 1));

/** How a file differs from the saved version: 'new', 'edited', 'moved', or '' when untouched. */
function fileState(f: StagedFile) {
  if (f.edited) return f.origin ? 'edited' : 'new';
  if (!f.origin) return 'new';
  return f.origin !== f.path ? 'moved' : '';
}

/** A file's dates and plays, when it holds saved content. */
function fileFacts(f: StagedFile, info: ListingInfo) {
  const saved = !f.edited && f.origin ? info.dates?.get(f.origin) : undefined;
  const plays = f.file_hash && info.plays ? info.plays(f.file_hash) : undefined;
  return { added: saved?.added, changed: saved?.changed, by: saved?.by, plays };
}

/** Folders first, then by `sort`. */
export function buildListing(staged: Tree, dir: string, baseDirs: Set<string>, sort: SortKey, info: ListingInfo = {}): DeskItem[] {
  const { dirs, files } = listDir(staged, dir, baseDirs);
  const folders = new Map<string, DeskItem>(dirs.map((d) => [d.name, {
    path: d.path, name: d.name, isDir: true, size: d.size, count: d.count, state: d.state!,
  }]));
  // A folder's dates and plays sum up the files anywhere inside it.
  const prefix = dir ? `${dir}/` : '';
  for (const [k, f] of staged.files) {
    if (!k.startsWith(prefix)) continue;
    const rest = k.slice(prefix.length);
    const slash = rest.indexOf('/');
    if (slash === -1) continue;
    const d = folders.get(rest.slice(0, slash))!;
    const x = fileFacts(f, info);
    if (x.added != null && (d.added == null || x.added < d.added)) d.added = x.added;
    if (x.changed != null && (d.changed == null || x.changed > d.changed)) { d.changed = x.changed; d.by = x.by; }
    if (x.plays != null) d.plays = (d.plays || 0) + x.plays;
  }
  const items: DeskItem[] = [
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
export function planSequence(staged: Tree, paths: string[], opFor: (trial: Tree, path: string) => EditOp | null): ChangePlan {
  const ops: EditOp[] = [];
  let trial = staged;
  try {
    for (const path of paths) {
      const op = opFor(trial, path);
      if (!op) continue;
      trial = applyAll(trial, [op]);
      ops.push(op);
    }
  } catch (e) {
    return { error: (e as Error).message };
  }
  return { ops };
}

const cannotNest = (dir: string, from: string) => dir === from || within(dir, from);

export function planPaste(staged: Tree, clip: Clipboard, dir: string) {
  const cutting = clip.mode === 'cut';
  return planSequence(staged, clip.paths, (trial, from) => {
    if (!trial.exists(from)) return null;
    if (cutting && parentOf(from) === dir) return null;
    if (cannotNest(dir, from)) throw new Error('A folder can’t be pasted into itself.');
    const name = uniqueName(trial, dir, baseName(from), cutting ? '' : ' copy');
    return { op: cutting ? 'move' : 'copy', from, to: join(dir, name) };
  });
}

export function planDuplicate(staged: Tree, paths: string[]) {
  return planSequence(staged, paths, (trial, from) => ({
    op: 'copy',
    from,
    to: join(parentOf(from), uniqueName(trial, parentOf(from), baseName(from), ' copy')),
  }));
}

/** Moves each path into `dir`, keeping its name; paths already there are left alone. */
export function planMove(staged: Tree, paths: string[], dir: string) {
  return planSequence(staged, paths, (_trial, from) => {
    if (parentOf(from) === dir) return null;
    if (cannotNest(dir, from)) throw new Error('A folder can’t go inside itself.');
    return { op: 'move', from, to: join(dir, baseName(from)) };
  });
}

/** The paths from `anchor` to `target` in display order, whichever comes first. */
export function rangeBetween(items: DeskItem[], anchor: string, target: string) {
  const a = items.findIndex((i) => i.path === anchor);
  const b = items.findIndex((i) => i.path === target);
  return items.slice(Math.min(a, b), Math.max(a, b) + 1).map((i) => i.path);
}

/** An item index not yet clamped to the list, or null for any other key. `at` is -1 for none;
  *  `columns()` is asked only when a vertical arrow needs it. */
export function navIndex(key: string, { at, view, count, columns }: { at: number; view: DeskView; count: number; columns: () => number }) {
  const from = (step: number) => (at < 0 ? 0 : at + step);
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
export function typedSoFar(previous: string, previousAt: number, key: string, now: number, gapMs = 700) {
  const letter = key.toLowerCase();
  return now - previousAt > gapMs ? letter : previous + letter;
}

const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];
/** "4 h ago" within the week, "12 nov" this year, "12 nov 2025" before. Local time. */
export function shortWhen(ts: number | undefined, now = Date.now() / 1000) {
  if (ts == null) return '–';
  const s = now - ts;
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 7 * 86400) return `${Math.floor(s / 86400)} d ago`;
  const d = new Date(ts * 1000);
  const year = d.getFullYear() === new Date(now * 1000).getFullYear() ? '' : ` ${d.getFullYear()}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`;
}
