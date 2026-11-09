// Folders on this computer that follow a project, shown where the project is: its own page shows
// the node's version next to the local one, and the project list shows what follows what.
// All of it is read-only decoration; changing anything happens in the folders screens.
import { h, windowBox, fmtDate, shortId } from './dom.js';
import { get } from './api.js';
import { plural, basename, tag } from './folders.js';
import type { FolderDetail, FolderSummary, LocalOverview, Snapshot } from './model.js';

const enc = encodeURIComponent;
const LETTER: Record<string, string> = { added: 'A', modified: 'M', deleted: 'D' };
const SHOWN = 8; // changed files listed before "and N more"

/** project name -> [{ dir, state, mine, behind }] from the last look. Never waits on a new look. */
export async function localFollows() {
  const follows = new Map<string, FolderSummary[]>();
  try {
    const ov = await get<LocalOverview>('/api/local/overview?peek=1');
    for (const f of ov.folders || []) {
      if (!follows.has(f.project)) follows.set(f.project, []);
      follows.get(f.project)!.push(f);
    }
  } catch { /* no local side here (or not signed in to it): nothing to show */ }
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
    case 'pending': return [link(open, 'push…', 'button small primary')];
    case 'behind': return [link(`#/folders/plan?dir=${enc(f.dir)}`, `bring in ${f.theirs.length}`, 'button small primary')];
    case 'diverged': return [link(open, 'reconcile', 'button small primary')];
    case 'folder_missing': return [link(open, 'locate or remove', 'button small primary')];
    case 'line_gone': return [link(open, 'choose a line', 'button small primary')];
    default: return f.merged_into ? [link(open, `follow ${f.merged_into}…`)] : [link(open, 'open')];
  }
}

function changedFiles(f: FolderDetail) {
  if (!f.mine.length) return null;
  const rows = f.mine.slice(0, SHOWN).map((m) => h('li', null, h('span', { class: 'ls-letter' }, LETTER[m.kind]), ' ', m.path));
  const more = f.mine.length - SHOWN;
  return h('ul', { class: 'plain ls-changed' }, rows, more > 0 ? h('li', { class: 'muted' }, `and ${more} more`) : null);
}

// The node's side is the project's own newest version on the line the folder follows (`head`, from
// the log the page already has); the folder's side is what the comparison found.
function folderWindow(f: FolderDetail, head: Snapshot | null | undefined) {
  const node = h('div', { class: 'ls-side' }, h('strong', null, `on the node · ${f.line}`),
    head
      ? h('p', null, h('strong', null, head.message || '(no message)'), h('br'),
        h('span', { class: 'muted' }, `${head.author} · ${fmtDate(head.timestamp)} · ${shortId(head.id)}`))
      : h('p', { class: 'muted' }, 'no versions yet'),
    f.theirs?.length ? h('p', { class: 'muted' }, `${plural(f.theirs.length, 'version')} newer than this computer has`) : null);
  const local = h('div', { class: 'ls-side' }, h('strong', null, 'on this computer'),
    h('p', { class: 'ls-path' }, f.dir),
    h('p', null, tag(f.state), ' ', h('span', { class: 'muted' }, stateText(f))),
    f.base ? h('p', { class: 'muted' }, `last matched ${shortId(f.base)}`) : null,
    changedFiles(f));
  return windowBox(`this computer ▸ ${basename(f.dir)}`, [
    h('div', { class: 'ls-sides' }, node, local),
    h('div', { class: 'ls-row' }, actions(f))], 'local-folder-win');
}

/**
 * The windows for a project's page: one per folder here that follows it (none if there is none).
 * `headFor(line)` gives the newest version of a line, since a folder follows its own line, which
 * may not be the one the page is showing.
 */
export async function localFolderWindows(name: string, headFor: (line: string) => Promise<Snapshot | null | undefined>) {
  let r: { folders: FolderDetail[] };
  try { r = await get<{ folders: FolderDetail[] }>(`/api/local/project?name=${enc(name)}`); } catch { return []; }
  return Promise.all(r.folders.map(async (f) => folderWindow(f, await headFor(f.line))));
}
