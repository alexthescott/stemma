// Folders on this computer that follow a project, shown where the project is: its own page shows
// the node's version next to the local one, and the project list shows what follows what.
// All of it is read-only decoration; changing anything happens in the folders screens.
import { h, shortId } from './dom.js';
import { get } from './api.js';
import { plural, basename, tag } from './folderkit.js';
import { localFolders } from './instance.js';
import type { FolderDetail, FolderSummary, LocalOverview, Snapshot } from './model.js';
import { enc } from './util.js';

const LETTER: Record<string, string> = { added: 'A', modified: 'M', deleted: 'D' };
const SHOWN = 8; // changed files listed before "and N more"

/** The last look at this computer's folders. Never waits on a new look (one starts in the background
 * when there is none yet). Null when this page has no folders to show or the local side did not answer. */
export async function localLook() {
  if (!localFolders()) return null; // opened from another device: no folders here to show
  try { return await get<LocalOverview>('/api/local/overview?peek=1'); } catch { return null; }
}

/** project name -> [{ dir, state, mine, behind }] from a look. */
export function followsFrom(ov: LocalOverview | null) {
  const follows = new Map<string, FolderSummary[]>();
  for (const f of ov?.folders || []) {
    if (!follows.has(f.project)) follows.set(f.project, []);
    follows.get(f.project)!.push(f);
  }
  return follows;
}

/** One line for a project card: where it lives here, and how it stands. */
export function followLine(folders: FolderSummary[]) {
  return h('span', { class: 'ls-follow' },
    folders.map((f, i) => h('span', null, i ? ' · ' : '', h('span', { class: 'muted' }, `on this computer: ${basename(f.dir)} `), tag(f.state))));
}

function stateText(f: FolderDetail) {
  switch (f.state) {
    case 'synced': return 'same as the node; nothing changed here';
    case 'pending': return `${plural(f.mine.length, 'file')} changed here, not pushed`;
    case 'behind': return `the node is ahead by ${plural(f.theirs.length, 'version')}`;
    case 'diverged': return `${plural(f.mine.length, 'file')} changed here and the node is ahead by ${plural(f.theirs.length, 'version')}`;
    case 'line_gone': return `its line was deleted on the node; files here are untouched`;
    default: return f.detail || '';
  }
}

function actions(f: FolderDetail) {
  const open = `#/folders/folder?dir=${enc(f.dir)}`;
  const link = (href: string, text: string, cls = 'button small') => h('a', { class: cls, href }, text);
  switch (f.state) {
    case 'pending': return [link(open, `push ${plural(f.mine.length, 'file')}…`, 'button small primary')];
    case 'behind': return [link(`#/folders/plan?dir=${enc(f.dir)}`, `bring in ${f.theirs.length}`, 'button small primary')];
    case 'diverged': return [link(open, 'reconcile', 'button small primary')];
    case 'folder_missing': return [link(open, 'locate or remove', 'button small primary')];
    case 'line_gone': return [link(open, 'follow another line…', 'button small primary')];
    default: return f.merged_into ? [link(open, `follow ${f.merged_into}…`)] : [link(open, 'open')];
  }
}

function changedFiles(f: FolderDetail) {
  if (!f.mine.length) return null;
  const rows = f.mine.slice(0, SHOWN).map((m) => h('li', null, h('span', { class: 'ls-letter' }, LETTER[m.kind]), ' ', m.path));
  const more = f.mine.length - SHOWN;
  return h('ul', { class: 'plain ls-changed' }, rows, more > 0 ? h('li', { class: 'muted' }, `and ${more} more`) : null);
}

// Row three of the project header: the node's copy on the left, the folder on this computer on the
// right, and between them the state and the one action that fits it. The node's side is the project's
// own newest version on the line the folder follows (`head`, from the log the page already has).
function copiesRow(f: FolderDetail, head: Snapshot | null | undefined) {
  const merged = f.merged_into && f.state !== 'line_gone' ? h('span', { class: 'badge line-note' }, `merged into ${f.merged_into}`) : null;
  const node = h('div', { class: 'copy node-copy' }, h('div', { class: 'muted' }, 'on the node'),
    f.state === 'line_gone'
      ? h('div', null, h('strong', null, f.line), ' \u00b7 deleted')
      : head
        ? h('div', null, h('strong', null, f.line), ' \u00b7 ', head.message || '(no message)', ' ', merged)
        : h('div', { class: 'muted' }, 'no versions yet'),
    head && f.state !== 'line_gone' ? h('div', { class: 'muted' }, `${head.author} \u00b7 ${shortId(head.id)}`) : null,
    f.theirs?.length ? h('div', { class: 'muted' }, `${plural(f.theirs.length, 'version')} since this computer's copy`) : null);
  const middle = h('div', { class: `copy-mid state-${f.state}` },
    tag(f.state),
    ...actions(f),
    h('span', { class: 'muted copy-note' }, stateText(f)));
  const local = h('div', { class: 'copy local-copy' }, h('div', { class: 'muted' }, 'on this computer'),
    h('div', null, h('strong', null, basename(f.dir))),
    h('div', { class: 'muted ls-path' }, f.base ? `${f.dir} \u00b7 matched ${shortId(f.base)}` : f.dir),
    f.mine.length ? h('details', null, h('summary', null, plural(f.mine.length, 'file') + ' changed'), changedFiles(f)) : null);
  return h('div', { class: 'copies local-folder-win' }, node, middle, local);
}

// A project nobody here keeps a copy of: say so, and how to start.
function notKeptRow(name: string, head: Snapshot | null | undefined, line: string) {
  return h('div', { class: 'copies local-folder-win not-kept' },
    h('div', { class: 'copy node-copy' }, h('div', { class: 'muted' }, 'on the node'),
      head ? h('div', null, h('strong', null, line), ' \u00b7 ', head.message || '(no message)') : h('div', { class: 'muted' }, 'no versions yet')),
    h('div', { class: 'copy-mid' }, h('a', { class: 'button small', href: `#/folders/bring?project=${enc(name)}` }, 'bring in to a folder\u2026')),
    h('div', { class: 'copy local-copy muted' }, h('div', null, 'on this computer'), h('div', null, 'not kept here. the files stay on the node.')));
}

// Worst first: the state a project's chip shows when several folders follow it.
const URGENCY = ['diverged', 'line_gone', 'folder_missing', 'error', 'offline', 'pending', 'behind', 'never_synced', 'synced'];

/**
 * The rows for a project's sync drawer: one per folder here that follows it, or a "not kept here"
 * row if this computer can answer and none does (nothing if it cannot), and the one state that sums
 * them up: the most urgent of the folders, `not_kept`, or null. `headFor(line)` gives the newest
 * version of a line, since a folder follows its own line, which may not be the one the page shows.
 */
export async function localFolderStatus(name: string, headFor: (line: string) => Promise<Snapshot | null | undefined>, currentLine = 'main') {
  const none = { rows: [] as HTMLElement[], state: null as string | null };
  if (!localFolders()) return none;
  let r: { folders: FolderDetail[] };
  try { r = await get<{ folders: FolderDetail[] }>(`/api/local/project?name=${enc(name)}`); } catch { return none; }
  if (!r.folders.length) return { rows: [notKeptRow(name, await headFor(currentLine), currentLine)], state: 'not_kept' };
  const rank = (s: string) => { const i = URGENCY.indexOf(s); return i < 0 ? 0 : i; };
  const state = r.folders.map((f) => f.state).sort((a, b) => rank(a) - rank(b))[0];
  return { rows: await Promise.all(r.folders.map(async (f) => copiesRow(f, await headFor(f.line)))), state };
}
