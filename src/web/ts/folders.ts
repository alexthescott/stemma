// Folders: this computer's folders and the node they follow, inside the main app.
//
// The browser talks only to the Stemma on this computer (/api/local/*). That one holds the
// device token, reads the folders and talks to the node. Nothing here moves data by itself: every
// push, bring-in, stash and reconcile is a button, and anything that changes files shows a plan
// first. app.js routes `#/folders...` here; this module owns no page chrome and no router.
import { h, clear, windowBox, fmtBytes, fmtDate, fmtDuration } from './dom.js';
import { get, post } from './api.js';
import { instance } from './instance.js';
import type { ApiError } from './api.js';
import type { Kid } from './dom.js';
import type {
  ApplyDone, ApplyPlan, CompareFile, FolderBrowse, FolderDetail, FolderSummary, Interrupted, LocalActivity, LocalJob, LocalNode,
  LocalOverview, PlanConflict, PlanItem, TransferProgress,
} from './model.js';
import { enc, poll } from './util.js';

type Side = 'mine' | 'theirs';
type Choices = Record<string, string>;
type OnChoose = (path: string, value: string) => void;
type Redraw = () => void;
interface FinishedMarker { mark(finished: string[]): void }
interface FileRow { path: string; side: Side | 'both'; letter: string; kind?: string; op?: string }
type ComparePanel = ReturnType<typeof comparePanel>;
interface PushResult { branched?: boolean; line?: string }

let render: () => unknown = () => {};

// ---- small helpers --------------------------------------------------------------------------

const STATE: Record<string, string> = {
  synced: 'in sync',
  pending: 'changed here',
  behind: 'node is ahead',
  diverged: 'diverged',
  line_gone: 'line gone',
  offline: 'node not reachable',
  folder_missing: 'folder not found',
  never_synced: 'never synced',
  error: 'could not check',
};

export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
export const basename = (p: string) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p;
const AUDIO = /\.(wav|mp3|flac|m4a|aac|ogg|opus|aif|aiff)$/i;
const IMAGE = /\.(png|jpe?g|gif|webp)$/i;

export function ago(ts: number | null | undefined) {
  if (!ts) return 'never';
  const s = Math.max(0, Math.round(Date.now() / 1000 - ts));
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}

export const tag = (state: string) => h('span', { class: `sync-state ls-${state}` }, STATE[state] || state);

// Runs `work` for a button: disabled while it runs, errors shown in `errBox`.
async function act(btn: HTMLButtonElement, errBox: HTMLElement, work: () => Promise<unknown>) {
  btn.disabled = true;
  errBox.textContent = '';
  try { await work(); } catch (e) { errBox.textContent = (e as Error).message; } finally { btn.disabled = false; }
}

// ---- a transfer that was cut off ------------------------------------------------------------

function interruptedText(i: Interrupted) {
  if (!i.files_total) return 'nothing had moved yet.';
  const where = i.direction === 'up' ? 'on the node already' : 'here and checked';
  return `${i.files_done} of ${plural(i.files_total, 'file')} ${where} (${fmtBytes(i.bytes_done)} of ${fmtBytes(i.bytes_total)}).`;
}

const interruptedTag = () => h('span', { class: 'sync-state ls-diverged' }, 'interrupted');

// Whether a transfer that just failed left something to carry on from.
const wasCutOff = (dir: string) => get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`).then((f) => !!f.interrupted, () => false);

function resumeButton(dir: string, err: HTMLElement, redo: Redraw, cls = 'button small primary') {
  const b: HTMLButtonElement = h('button', { class: cls, type: 'button', onclick: () => act(b, err, async () => {
    const { job } = await post<{ job: string }>('/api/local/resume', { dir });
    // The "syncing now" band draws the progress; this only waits for the job to finish.
    await watchJob(job, h('div'));
    redo();
  }) }, 'resume');
  return b;
}

function interruptedWindow(dir: string, i: Interrupted, err: HTMLElement, redo: Redraw) {
  return windowBox('transfer interrupted', [
    h('p', null, interruptedText(i), ' what already moved is kept, and resume carries on from there.'),
    h('p', { class: 'muted' }, i.error),
    h('div', { class: 'ls-row' }, resumeButton(dir, err, redo, 'button primary'))]);
}

// A button that asks "sure?" in place before doing something that replaces files.
function confirmButton(label: string, question: string, onYes: () => unknown, cls = '') {
  const slot = h('span', { class: 'ls-confirm' });
  const ask = h('button', { class: `button ${cls}`.trim(), type: 'button', onclick: () => {
    clear(slot);
    slot.append(h('span', { class: 'muted' }, `${question} `),
      h('button', { class: 'button small', type: 'button', onclick: onYes }, 'yes'),
      ' ',
      h('button', { class: 'button small', type: 'button', onclick: () => { clear(slot); slot.append(ask); } }, 'no'));
  } }, label);
  slot.append(ask);
  return slot;
}

// Picks a folder on this computer (a browser cannot show real paths, so this asks the local
// server to list them). `onPick` gets the chosen path; a new name typed below it is created later.
function pickFolder(start: string, onPick: (path: string) => void) {
  const overlay = h('div', { class: 'ls-modal', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'choose a folder' });
  const body = h('div', { class: 'ls-modal-body' });
  overlay.append(body);
  document.body.append(overlay);
  const close = () => overlay.remove();
  async function show(path: string | null | undefined) {
    clear(body);
    let r: FolderBrowse;
    try { r = await get<FolderBrowse>(`/api/local/browse${path ? `?path=${enc(path)}` : ''}`); } catch (e) {
      body.append(h('p', { class: 'error' }, (e as Error).message), h('button', { class: 'button small', type: 'button', onclick: close }, 'close'));
      return;
    }
    const name = h('input', { type: 'text', placeholder: 'or a new folder name', 'aria-label': 'new folder name' });
    body.append(
      h('p', null, h('strong', null, r.path)),
      h('p', { class: 'muted' }, 'click a folder to open it. "use" below picks the folder that is open, so open the one you want first.'),
      h('div', { class: 'ls-row' },
        r.parent ? h('button', { class: 'button small', type: 'button', onclick: () => show(r.parent) }, 'up') : null,
        h('button', { class: 'button small', type: 'button', onclick: () => show(r.home) }, 'home')),
      h('ul', { class: 'ls-dirs plain' }, r.dirs.map((d) =>
        h('li', null, h('button', { class: 'ls-dir', type: 'button', onclick: () => show(`${r.path.replace(/[\\/]$/, '')}/${d}`) }, `${d}/`)))),
      name,
      h('div', { class: 'ls-row' },
        h('button', { class: 'button primary', type: 'button', onclick: () => {
          const n = name.value.trim();
          close();
          onPick(n ? `${r.path.replace(/[\\/]$/, '')}/${n}` : r.path);
        } }, 'use this folder'),
        h('button', { class: 'button', type: 'button', onclick: close }, 'cancel')));
  }
  show(start);
}

// Pushes a folder. When the safety check refuses because most files would be removed, say so and
// offer to go ahead for a person who means it, instead of leaving them with an error they cannot act on.
async function pushDir(dir: string, err: HTMLElement, redo: Redraw) {
  try {
    return await post<PushResult>('/api/local/push', { dir });
  } catch (e) {
    if (await wasCutOff(dir)) { redo(); return null; } // the page now offers resume, and says why
    if ((e as ApiError).status !== 409 || !/would remove/.test((e as Error).message)) throw e;
    err.textContent = (e as Error).message.replace(/\s*If it is really what you want, run again with --force\./, '');
    err.after(confirmButton('push anyway', 'remove those files from the node\'s next version?', async () => {
      try { await post('/api/local/push', { dir, force: true }); redo(); } catch (x) { err.textContent = (x as Error).message; }
    }));
    return null;
  }
}

// ---- overview -------------------------------------------------------------------------------

function stateNote(f: FolderSummary) {
  const merged = f.merged_into && f.state !== 'line_gone' ? ` · merged into ${f.merged_into}` : '';
  return stateNoteBase(f) + merged;
}

function stateNoteBase(f: FolderSummary) {
  switch (f.state) {
    case 'synced': return 'same as the node, nothing changed here';
    case 'pending': return `${plural(f.mine, 'file')} differ from the node. the node has not moved.`;
    case 'behind': return `${plural(f.behind, 'new version')} on the node`;
    case 'diverged': return `${plural(f.mine, 'file')} changed here · node +${f.behind}`;
    case 'line_gone': return `line "${f.line}" was deleted on the node · files here are untouched`;
    default: return f.detail || '';
  }
}

// The overview keeps its "checked N ago" label current, and looks again when the person comes back
// to the page after the look is more than a minute old. Only one overview is watched at a time: a
// redraw replaces the previous watch first.
const OVERVIEW_STALE_SECS = 60;
let stopOverviewWatch = () => {};
let lastOverviewReturn = 0;

function watchOverview(root: HTMLElement, checkedAt: number, label: HTMLElement, redraw: () => unknown) {
  stopOverviewWatch();
  const timer = setInterval(() => {
    if (!root.isConnected) { stopOverviewWatch(); return; }
    label.textContent = `checked ${ago(checkedAt)}`;
  }, 15_000);
  const back = () => {
    if (!root.isConnected) { stopOverviewWatch(); return; }
    const now = Date.now();
    if (document.visibilityState !== 'visible' || now - lastOverviewReturn < 5_000) return;
    if (now / 1000 - checkedAt < OVERVIEW_STALE_SECS) return;
    lastOverviewReturn = now;
    redraw();
  };
  document.addEventListener('visibilitychange', back);
  window.addEventListener('focus', back);
  stopOverviewWatch = () => {
    clearInterval(timer);
    document.removeEventListener('visibilitychange', back);
    window.removeEventListener('focus', back);
    stopOverviewWatch = () => {};
  };
}

async function overviewView(root: HTMLElement) {
  const ov = await get<LocalOverview>('/api/local/overview');
  if (!ov.remotes.length) {
    // Inside the sync page there is nothing to leave for: say how to start instead of navigating away.
    if (root.classList.contains('hub-section')) {
      root.append(windowBox('folders on this computer', h('p', { class: 'muted' }, 'no node is connected to this computer yet. ', h('a', { href: '#/folders/setup' }, 'set up a folder'), ' to keep a project beside your files.')));
      return;
    }
    // A computer with no store and no node is new here: ask what it is for before asking for an address.
    location.hash = instance().kind === 'client' ? '#/welcome' : '#/folders/setup';
    return;
  }
  const refresh = () => render();
  const err = h('p', { class: 'error' });

  const count = (s: string) => ov.folders.filter((f) => f.state === s).length;
  const chip = (n: number, text: string) => h('span', { class: 'sync-chip' }, h('strong', null, String(n)), ' ', text);
  // Looks at every folder now, then redraws. Reading only: nothing moves until a push or pull.
  const refreshBtn: HTMLButtonElement = h('button', { class: 'button primary sync-refresh', type: 'button', onclick: () => act(refreshBtn, err, async () => { await post('/api/local/check'); refresh(); }) }, 'refresh');
  const checked = h('span', { class: 'sync-checked muted' }, `checked ${ago(ov.checked_at)}`);
  watchOverview(root, ov.checked_at ?? 0, checked, refresh);

  // notFollowingWindow is null when every shared project is followed: filter it out, not "null".
  root.append(...[
    h('div', { class: 'page-head sync-head' }, h('h1', null, 'sync'),
      h('div', { class: 'sync-head-actions' }, checked, refreshBtn)),
    h('p', { class: 'muted sync-note' }, `follows ${plural(ov.folders.length, 'project')} · the look is read-only, nothing moves until you press push or pull`),
    activityBand(markLiveRows),
    err,
    windowBox('at a glance', h('div', { class: 'sync-summary' },
      chip(count('synced'), 'in sync'), chip(count('pending'), 'changed here'), chip(count('behind'), 'node is ahead'),
      chip(count('diverged'), 'diverged'), chip(ov.folders.filter((f) => ['folder_missing', 'error', 'offline', 'line_gone'].includes(f.state)).length, 'need a look'),
      // Live: counted from the same activity reading that marks the rows, and hidden when nothing moves.
      h('span', { class: 'sync-chip live-count', hidden: true }, h('strong', null, '0'), ' syncing now'))),
    foldersWindow(ov, err, refresh),
    notFollowingWindow(ov),
    computerWindow(ov, root.classList.contains('hub-section')),
  ].filter(Boolean) as Node[]);
}

function foldersWindow(ov: LocalOverview, err: HTMLElement, refresh: Redraw) {
  if (!ov.folders.length) {
    return windowBox('synced folders', h('p', { class: 'muted' }, 'no folders yet. bring a project in below.'));
  }
  const rows = ov.folders.map((f) => {
    const action = (() => {
      if (f.interrupted) return resumeButton(f.dir, err, refresh);
      if (f.state === 'pending') {
        const b: HTMLButtonElement = h('button', { class: 'button small', type: 'button', onclick: () => act(b, err, async () => { if (await pushDir(f.dir, err, refresh)) refresh(); }) }, `push ${plural(f.mine, 'file')}`);
        return b;
      }
      if (f.state === 'behind') return h('a', { class: 'button small', href: `#/folders/plan?dir=${enc(f.dir)}` }, `bring in ${f.behind}`);
      if (f.state === 'diverged') return h('a', { class: 'button small primary', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'reconcile');
      if (f.state === 'folder_missing') return h('a', { class: 'button small primary', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'locate or remove');
      if (f.state === 'line_gone') return h('a', { class: 'button small primary', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'choose a line');
      if (f.merged_into) return h('a', { class: 'button small', href: `#/folders/folder?dir=${enc(f.dir)}` }, `follow ${f.merged_into}…`);
      return h('a', { class: 'button small', href: `#/folders/folder?dir=${enc(f.dir)}` }, 'open');
    })();
    // The row names its project and state so the live "syncing now" band can mark it while it moves.
    return h('tr', { class: f.state === 'diverged' ? 'ls-hot' : null, 'data-project': f.project, 'data-state': f.state },
      h('td', null, h('strong', null, f.project), ' ', h('span', { class: 'sync-state' }, f.line), h('br'), h('span', { class: 'muted ls-path' }, f.dir)),
      h('td', null, f.interrupted ? interruptedTag() : tag(f.state), h('br'), h('span', { class: 'muted' }, f.interrupted ? interruptedText(f.interrupted) : stateNote(f))),
      h('td', { class: 'muted' }, f.stash ? 'stash waiting' : ago(f.last_synced_at)),
      h('td', null, action));
  });
  return windowBox('synced folders', h('div', { class: 'sync-table-wrap' },
    h('table', { class: 'sync-table' },
      h('thead', null, h('tr', null, ['project and folder', 'state', 'last synced', ''].map((t) => h('th', null, t)))),
      h('tbody', null, rows))));
}

// Shows "syncing" on the folder rows whose project is moving files right now, and the stored state
// again once it stops. Called on every activity reading, so the list agrees with the band above it.
function markLiveRows(a: LocalActivity) {
  const busy = new Set([...a.jobs.map((j) => j.project), ...a.busy.map((b) => b.project)]);
  for (const c of document.querySelectorAll<HTMLElement>('.live-count')) {
    c.hidden = busy.size === 0;
    const n = c.querySelector('strong');
    if (n) n.textContent = String(busy.size);
  }
  for (const tr of document.querySelectorAll<HTMLElement>('tr[data-project]')) {
    const cell = tr.children[1];
    const stateTag = cell && cell.querySelector<HTMLElement>('.sync-state');
    if (!stateTag) continue;
    const live = busy.has(tr.dataset.project!);
    if (live === (stateTag.dataset.live === '1')) continue;
    const next = live
      ? h('span', { class: 'sync-state ls-syncing', 'data-live': '1' }, 'syncing')
      : tag(tr.dataset.state!);
    stateTag.replaceWith(next);
  }
}

function notFollowingWindow(ov: LocalOverview) {
  if (!ov.not_following.length) return null;
  const items = ov.not_following.map((p) =>
    h('li', { class: 'ls-nf' },
      h('span', null, h('strong', null, p.project), ' ', h('span', { class: 'sync-state' }, 'not following'), h('br'),
        h('span', { class: 'muted' }, 'nothing is downloaded until you bring it in')),
      h('a', { class: 'button small', href: `#/folders/bring?project=${enc(p.project)}` }, 'bring in…')));
  return windowBox(`shared with you, not following · ${ov.not_following.length}`, h('ul', { class: 'plain' }, items));
}

// Where this computer's settings live: the sync page's nodes section on a node, the set up page on
// a computer with no store.
function computerWindow(ov: LocalOverview, inHub: boolean) {
  const r = ov.remotes[0];
  return windowBox('this computer', h('dl', { class: 'sync-kv' },
    h('dt', null, 'node'), h('dd', null, r.server, r.error ? h('span', { class: 'error' }, ` · ${r.error}`) : null),
    h('dt', null, 'signed in as'), h('dd', null, `${r.user} on ${r.device}`),
    h('dt', null, 'keeps'), h('dd', null, ov.mode === 'node' ? 'files and full history (own node)' : 'files only (folder sync)'),
    h('dt', null, 'change'), h('dd', null, h('a', { href: inHub ? '#/sync/nodes' : '#/folders/setup' }, inHub ? 'nodes' : 'set up'))));
}

// ---- one folder -----------------------------------------------------------------------------

const KIND_LETTER: Record<string, string> = { added: 'A', modified: 'M', deleted: 'D', add: 'A', replace: 'M', delete: 'D' };

// Every file that differs, with which side changed it.
function fileRows(f: FolderDetail) {
  const rows: FileRow[] = [];
  if (f.plan) {
    for (const c of f.plan.conflicts) rows.push({ path: c.path, side: 'both', letter: 'M', kind: c.kind });
    for (const i of f.plan.apply) rows.push({ path: i.path, side: 'theirs', letter: KIND_LETTER[i.op], op: i.op });
    for (const m of f.plan.mine_only) rows.push({ path: m.path, side: 'mine', letter: KIND_LETTER[m.kind], op: m.kind });
  } else {
    for (const m of f.mine) rows.push({ path: m.path, side: 'mine', letter: KIND_LETTER[m.kind], op: m.kind });
  }
  return rows.sort((a, b) => a.path.localeCompare(b.path));
}

// Does each side have this file?
function existsOn(row: FileRow) {
  if (row.side === 'both') return { mine: row.kind !== 'mine_deleted', theirs: row.kind !== 'theirs_deleted' };
  if (row.side === 'theirs') return { mine: row.op !== 'add', theirs: row.op !== 'delete' };
  return { mine: row.op !== 'deleted', theirs: row.op !== 'added' };
}

function media(dir: string, path: string, side: Side) {
  const src = `/api/local/file?dir=${enc(dir)}&path=${enc(path)}&side=${side}`;
  if (AUDIO.test(path)) return h('audio', { controls: true, preload: 'none', src, 'aria-label': `${side === 'mine' ? 'this folder' : 'the node'}: ${path}` });
  if (IMAGE.test(path)) return h('img', { class: 'ls-img', src, alt: `${side === 'mine' ? 'this folder' : 'the node'}: ${path}`, loading: 'lazy' });
  return h('a', { class: 'button small', href: src, download: basename(path) }, 'download');
}

function previewWindow(dir: string, row: FileRow | null) {
  if (!row) return windowBox('preview', h('p', { class: 'muted' }, 'choose a file to compare its two versions.'));
  const has = existsOn(row);
  const side = (label: string, key: Side) => h('div', { class: 'ls-side' }, h('strong', null, label),
    has[key] ? media(dir, row.path, key) : h('p', { class: 'muted' }, key === 'mine' ? 'not in this folder' : 'not on the node'));
  return windowBox(row.path, h('div', { class: 'ls-sides' }, side('this folder', 'mine'), side('on the node', 'theirs')));
}

// The folder's line was merged into another, or deleted. Following another line changes no file:
// the folder then shows how it differs from that line, with the usual plan.
function lineWindow(dir: string, f: FolderDetail, err: HTMLElement, redo: Redraw) {
  const gone = f.state === 'line_gone';
  if (!gone && !f.merged_into) return null;
  const target = f.merged_into || 'main';
  const follow: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', onclick: () => act(follow, err, async () => {
    await post('/api/local/follow-line', { dir, line: target });
    redo();
  }) }, `follow ${target}…`);
  const restore: HTMLButtonElement = h('button', { class: 'button', type: 'button', onclick: () => act(restore, err, async () => {
    await post('/api/local/restore-line', { dir });
    redo();
  }) }, `restore \u201c${f.line}\u201d`);
  return windowBox(gone ? 'its line was deleted' : 'its line was merged',
    h('div', { class: 'stack' },
      h('p', null, gone
        ? `\u201c${f.line}\u201d was deleted on the node. every file here is untouched. you can follow another line, or bring the line back (a deleted line is kept for 14 days).`
        : `\u201c${f.line}\u201d was merged into \u201c${f.merged_into}\u201d. you can follow \u201c${f.merged_into}\u201d instead; you see what differs before any file changes.`),
      h('div', { class: 'row wrap' }, follow, gone ? restore : null)));
}

// States with nothing to compare: say so instead of showing empty columns.
function nothingToCompare(f: FolderDetail) {
  const text = ({
    folder_missing: 'the folder cannot be found. is a drive unplugged? it will show up again when the folder does.',
    never_synced: 'this folder has not been synced yet.',
    error: f.detail,
    synced: 'this folder matches the node and nothing has changed here.',
  } as Record<string, string | undefined>)[f.state];
  if (text === undefined) return null;
  return windowBox(f.state === 'synced' ? 'in sync' : 'this folder', h('p', null, f.detail || text));
}

function changesWindows(f: FolderDetail) {
  const kinds = ['added', 'modified', 'deleted'];
  const mine = f.mine.length
    ? h('p', null, kinds.map((k) => {
      const n = f.mine.filter((m) => m.kind === k).length;
      return n ? h('span', null, `${n} ${k}`, h('br')) : null;
    }))
    : h('p', { class: 'muted' }, 'nothing changed here');
  const theirs = f.theirs.length
    ? h('ul', { class: 'plain ls-versions' }, f.theirs.map((v) =>
      h('li', null, h('strong', null, v.message || '(no message)'), h('br'), h('span', { class: 'muted' }, `${v.author} · ${fmtDate(v.timestamp)}`))))
    : h('p', { class: 'muted' }, 'nothing newer on the node');
  return [
    windowBox(`this folder · ${plural(f.mine.length, 'file')} changed`, mine),
    windowBox(`on the node · +${f.theirs.length}`, theirs),
  ];
}

// The files that differ, filterable by who changed them, with a side-by-side preview of the one
// picked. Returns the two windows; the state they share stays in here.
function fileBrowser(dir: string, rows: FileRow[]) {
  let selected: FileRow | null = null;
  let filter = 'all';
  const list = h('div');
  const previewSlot = h('div');
  const showPreview = () => { clear(previewSlot); previewSlot.append(previewWindow(dir, selected)); };
  const fileButton = (r: FileRow) => h('button', {
    class: `ls-file${selected === r ? ' sel' : ''}`, type: 'button',
    onclick: () => { selected = r; drawList(); showPreview(); },
  },
  h('span', { class: 'ls-letter' }, r.letter), h('span', { class: 'ls-name' }, r.path),
  h('span', { class: `sync-state ${r.side === 'both' ? 'ls-diverged' : ''}` }, r.side === 'both' ? 'conflict' : r.side));
  function drawList() {
    clear(list);
    const shown = rows.filter((r) => filter === 'all' || r.side === filter);
    list.append(shown.length ? h('ul', { class: 'ls-files plain' }, shown.map((r) => h('li', null, fileButton(r)))) : h('p', { class: 'muted' }, 'none'));
  }
  const count = (s: string) => rows.filter((r) => s === 'all' || r.side === s).length;
  const filters = h('div', { class: 'ls-row' }, ['all', 'mine', 'theirs', 'both'].map((s) =>
    h('button', { class: 'button small', type: 'button', 'aria-pressed': s === filter ? 'true' : 'false', onclick: (e) => {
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
function folderTools(dir: string, f: FolderDetail, err: HTMLElement) {
  const stop = confirmButton('stop following', 'stop following this project? nothing on this computer or the node is deleted.', async () => {
    try { await post('/api/local/unfollow', { dir }); location.hash = '#/folders'; } catch (e) { err.textContent = (e as Error).message; }
  });
  const missing = f.state === 'folder_missing';
  const locate = h('button', { class: 'button primary', type: 'button', onclick: () => pickFolder(dir, (chosen) => act(locate, err, async () => {
    const r = await post<{ dir: string }>('/api/local/relink', { dir, new_dir: chosen });
    location.hash = `#/folders/folder?dir=${enc(r.dir)}`;
  })) }, 'locate folder…');
  return windowBox(missing ? 'moved or deleted?' : 'this link', [
    h('p', { class: 'muted' }, missing
      ? 'if you moved the folder, point this link at its new place. if it is gone for good, stop following; you can bring the project in again to a new folder.'
      : 'stop following to forget this folder here. the files stay where they are.'),
    h('div', { class: 'ls-row' }, missing ? locate : null, stop)]);
}

async function folderView(root: HTMLElement, dir: string) {
  const f = await get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`);
  const err = h('p', { class: 'error' });
  const redo = () => render();
  const name = basename(dir);

  root.append(
    h('div', { class: 'muted' }, h('a', { href: '#/folders' }, 'sync'), ` / ${name}`),
    h('div', { class: 'page-head' }, h('h1', null, name), tag(f.state)),
    h('p', { class: 'muted ls-path' }, dir),
    err);
  // Filled in below, once the folder's comparison exists, so a transfer started in another window
  // still marks this folder's rows as they land.
  const band = h('div');
  root.append(band);
  if (f.interrupted) root.append(interruptedWindow(dir, f.interrupted, err, redo));
  if (f.stash) root.append(stashWindow(dir, f, err, redo));

  if (f.state === 'never_synced') {
    const pane: FinishedMarker = { mark: () => {} };
    const section = neverSyncedWindow(dir, f, err, redo, pane);
    band.replaceWith(activityBand(markLiveRows, (project, p) => { if (project === f.project) pane.mark(p.finished); }));
    root.append(section, folderTools(dir, f, err));
    return;
  }
  band.replaceWith(activityBand(markLiveRows));
  const moved = lineWindow(dir, f, err, redo);
  if (moved) root.append(moved);
  const settled = f.state === 'line_gone' ? changesWindows(f) : nothingToCompare(f);
  if (settled) { root.append(...[settled].flat(), folderTools(dir, f, err)); return; }

  const [left, right] = [changesWindows(f), fileBrowser(dir, fileRows(f))];
  // Some states offer no action; `append(null)` would write the word "null" into the page.
  root.append(...[
    h('div', { class: 'ls-cols' }, h('div', { class: 'ls-col' }, left), h('div', { class: 'ls-col wide' }, right)),
    actionsWindow(dir, f, err, redo),
    folderTools(dir, f, err),
  ].filter(Boolean) as Node[]);
}

// A folder linked to a project that has never come down: what the node has against what is here,
// and a bring-in that settles the files that differ.
function neverSyncedWindow(dir: string, f: FolderDetail, err: HTMLElement, redo: Redraw, slot: Partial<FinishedMarker> = {}) {
  const pane = comparePanel(f.server, f.project, { value: dir }, f.line);
  slot.mark = pane.mark;
  const note = h('div', { class: 'ls-transfer', role: 'status' });
  const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', onclick: () => act(go, err, async () => {
    const choices = pane.settled();
    if (choices === null) { err.textContent = 'choose what to keep for each file that differs'; return; }
    note.textContent = 'starting…';
    const { job } = await post<{ job: string }>('/api/local/adopt', { dir, choices });
    // The band above the list draws the progress; this note only waits for the job to finish.
    try { await watchJob(job, h('div'), (p) => pane.mark(p.finished)); } catch (e) {
      if (!await wasCutOff(dir)) throw e;
    }
    redo();
  }) }, 'bring in from the node');
  // With nothing on the node there is nothing to bring in: this folder's files are the first version.
  const first: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', onclick: () => act(first, err, async () => {
    if (await pushDir(dir, err, redo)) redo();
  }) }, 'push as the first version');
  pane.run().then(() => { if (pane.noVersions()) go.replaceWith(first); });
  // The bring-in and its progress sit above the list, so they are the first thing on the page.
  return windowBox('not synced yet', [
    h('p', { class: 'muted' }, f.interrupted
      ? 'this project is partway down. files appear here once all of them have arrived and been checked.'
      : 'nothing from the node has come down to this folder yet. the list below shows what the node has and what is already here.'),
    f.interrupted ? null : h('div', { class: 'ls-row' }, go),
    note,
    pane.el]);
}

function actionsWindow(dir: string, f: FolderDetail, err: HTMLElement, redo: Redraw) {
  const cards: HTMLElement[] = [];
  const card = (title: string, text: string, ...controls: Kid[]) => h('div', { class: 'ls-opt' }, h('h3', null, title), h('p', null, text), h('div', { class: 'ls-row' }, controls));
  if (f.state === 'pending') {
    const b: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', onclick: () => act(b, err, async () => { if (await pushDir(dir, err, redo)) redo(); }) }, `push ${plural(f.mine.length, 'file')}`);
    cards.push(card('push', 'send what changed here to the node as the next version of this line.', b));
  }
  if (f.state === 'behind') {
    cards.push(card('bring in', `bring the node's ${plural(f.theirs.length, 'new version')} into this folder. you review a plan first.`,
      h('a', { class: 'button primary', href: `#/folders/plan?dir=${enc(dir)}` }, 'review plan')));
  }
  if (f.state === 'diverged') {
    cards.push(card('bring in theirs and merge…', 'apply the node\'s newer versions without losing your changes. you choose mine, theirs or both for each conflict, and review a plan of every file first.',
      h('a', { class: 'button primary', href: `#/folders/plan?dir=${enc(dir)}` }, 'review plan')));
    const push: HTMLButtonElement = h('button', { class: 'button', type: 'button', onclick: () => act(push, err, async () => {
      const r = await pushDir(dir, err, redo);
      if (!r) return;
      err.textContent = r.branched ? `sent to its own line on the node: ${r.line}` : '';
      redo();
    }) }, 'push mine as its own line');
    cards.push(card('push mine alongside', 'send this folder to the node on a line of its own. the node\'s main is not touched and this folder stays as it is.', push));
    const stash: HTMLButtonElement = h('button', { class: 'button', type: 'button', onclick: () => act(stash, err, async () => { await post('/api/local/stash', { dir }); redo(); }) }, 'stash and update');
    cards.push(card('stash my changes', 'set your changed files aside in the recovery folder and bring this folder to the node\'s newest version. reapply them later.', stash));
    const take = (pushFirst: boolean) => async () => { await post('/api/local/take-theirs', { dir, push_first: pushFirst }); redo(); };
    cards.push(card('take theirs', 'make this folder match the node. your changes are pushed to their own line first, so nothing is lost.',
      confirmButton('push mine, then take theirs', 'replace this folder\'s files?', take(true))));
  }
  if (!cards.length) return null;
  return windowBox('what do you want to do?', h('div', { class: 'ls-opts' }, cards));
}

function stashWindow(dir: string, f: FolderDetail, err: HTMLElement, redo: Redraw) {
  const discard = confirmButton('discard stash', 'forget it? the copies stay in the recovery folder.', async () => {
    try { await post('/api/local/discard-stash', { dir }); redo(); } catch (e) { err.textContent = (e as Error).message; }
  });
  return windowBox('stashed changes', [
    h('p', null, `${plural(f.stash!.files, 'file')} changed${f.stash!.removed ? ` and ${plural(f.stash!.removed, 'file')} removed` : ''} were set aside ${ago(f.stash!.taken_at)}.`),
    h('div', { class: 'ls-row' }, h('a', { class: 'button primary', href: `#/folders/plan?dir=${enc(dir)}&kind=reapply` }, 'reapply…'), discard)]);
}

// ---- the plan -------------------------------------------------------------------------------

const conflictText: Record<string, string> = {
  both_modified: 'both changed it',
  both_added: 'both added a different file with this name',
  theirs_deleted: 'removed on the node, changed here',
  mine_deleted: 'removed here, changed on the node',
};

const stat = (n: number, text: string) => h('div', { class: 'ls-stat' }, h('strong', null, String(n)), text);

function planStats(items: PlanItem[], conflicts: PlanConflict[]) {
  const n = (op: string) => items.filter((i) => i.op === op).length;
  return h('div', { class: 'ls-stats' }, stat(n('add'), 'added'), stat(n('replace'), 'replaced'), stat(n('delete'), 'deleted'), stat(conflicts.length, 'your choice'));
}

const CHOICES = [['mine', 'mine'], ['theirs', 'theirs'], ['both', 'keep both']];

function conflictsWindow(conflicts: PlanConflict[], choices: Choices, onChoose: OnChoose) {
  const row = (c: PlanConflict) => h('li', { class: 'ls-conflict' },
    h('div', null, h('strong', null, c.path), h('br'), h('span', { class: 'muted' }, conflictText[c.kind])),
    h('div', { class: 'ls-row', role: 'group', 'aria-label': `choice for ${c.path}` }, CHOICES.map(([value, text]) =>
      h('button', {
        class: 'button small', type: 'button', 'aria-pressed': choices[c.path] === value ? 'true' : 'false',
        onclick: () => onChoose(c.path, value),
      }, text))));
  return windowBox(`your choice · ${conflicts.length}`, h('ul', { class: 'plain' }, conflicts.map(row)));
}

function fileListWindow(title: string, items: PlanItem[], cls = 'plain') {
  const row = (i: PlanItem) => h('li', null, i.path, i.size != null ? h('span', { class: 'muted' }, ` · ${fmtBytes(i.size)}`) : null);
  return windowBox(`${title} · ${items.length}`, h('ul', { class: cls }, items.map(row)));
}

function appliedWindow(done: ApplyDone, dir: string) {
  const a = done.applied;
  return windowBox('done', [
    h('p', null, `${plural(a.added, 'file')} added, ${plural(a.replaced, 'file')} replaced, ${plural(a.deleted, 'file')} deleted.`),
    done.trash ? h('p', { class: 'muted' }, `your own versions of ${plural(a.kept, 'file')} were kept in ${done.trash}`) : null,
    h('p', null, 'this folder now includes the node\'s changes plus what you kept. pushing is a separate step.'),
    h('a', { class: 'button primary', href: `#/folders/folder?dir=${enc(dir)}` }, 'review and push')]);
}

// The plan's contents, from one preview call: what will be deleted, what needs a choice, and
// what is added or replaced without one.
function planWindows(r: ApplyPlan, choices: Choices, onChoose: OnChoose) {
  const ops = (op: string) => r.items.filter((i) => i.op === op);
  const decided = new Set(r.conflicts.map((c) => c.path));
  const plain = (op: string) => ops(op).filter((i) => !decided.has(i.path));
  return [
    planStats(r.items, r.conflicts),
    ops('delete').length ? fileListWindow('will be deleted', ops('delete'), 'plain ls-del') : null,
    r.conflicts.length ? conflictsWindow(r.conflicts, choices, onChoose) : null,
    plain('add').length ? fileListWindow('will be added', plain('add')) : null,
    plain('replace').length ? fileListWindow('will be replaced', plain('replace')) : null,
  ];
}

async function planView(root: HTMLElement, dir: string, kind: string | null) {
  const reapply = kind === 'reapply';
  const endpoint = reapply ? '/api/local/reapply' : '/api/local/apply';
  const f = await get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`);
  const err = h('p', { class: 'error' });
  const choices: Choices = {};
  const label = (f.theirs[0] && f.theirs[0].author) || 'theirs';
  const folderLink = `#/folders/folder?dir=${enc(dir)}`;

  root.append(
    h('div', { class: 'muted' }, h('a', { href: '#/folders' }, 'sync'), ' / ', h('a', { href: folderLink }, basename(dir)), ' / plan'),
    h('h1', null, reapply ? 'put your stash back' : 'review before anything changes'),
    h('p', null, 'this is exactly what will happen to ', h('span', { class: 'ls-path' }, dir), '. nothing has happened yet. anything that would be replaced and that the node has never seen is kept in the recovery folder first.'),
    err);
  const body = h('div');
  root.append(body);

  const choose: OnChoose = (path, value) => { choices[path] = value; draw().catch((e) => { err.textContent = (e as Error).message; }); };
  const applyNow = async () => {
    let done: ApplyDone;
    try { done = await post<ApplyDone>(endpoint, { dir, choices, label, yes: true }); } catch (e) {
      if (!await wasCutOff(dir)) throw e;
      location.hash = folderLink; // the folder's page says what arrived and offers resume
      return;
    }
    clear(body);
    body.append(appliedWindow(done, dir));
  };
  async function draw() {
    const r = await post<ApplyPlan>(endpoint, { dir, choices, label });
    const open = r.unresolved.length;
    const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', disabled: open > 0 ? true : null, onclick: () => act(go, err, applyNow) },
      open > 0 ? `choose for ${plural(open, 'file')} first` : 'apply this plan');
    clear(body);
    body.append(...planWindows(r, choices, choose).filter(Boolean) as Node[],
      windowBox('apply', h('div', { class: 'ls-row' }, go, h('a', { class: 'button', href: folderLink }, 'cancel, change nothing'))));
  }
  await draw();
}

// ---- this computer, and bringing one project in ----------------------------------------------

// The settings of this computer as a whole: which node it is signed in to, whether it keeps
// history of its own, and which node it tries first. On a node they sit in the sync page's nodes
// section; on a computer with no store this is the "set up" page. Bringing a project into a folder
// is not here: that is a page of its own, reached from the project.
async function setupView(root: HTMLElement, params: URLSearchParams) {
  // Old links asked this page to bring a project in.
  const project = params.get('project');
  if (project) { location.replace(`#/folders/bring?project=${enc(project)}`); return; }
  const err = h('p', { class: 'error' });
  root.append(h('div', { class: 'page-head' }, h('h1', null, 'this computer'),
    h('span', { class: 'muted' }, 'the node this computer syncs folders with. to put a project in a folder, use “bring in…” beside it.')), err);
  root.append(...await thisComputerWindows(err));
}

/** Connect (when no node is signed in yet), or what this computer keeps and which node it uses. */
export async function thisComputerWindows(err: HTMLElement): Promise<Node[]> {
  const ov = await get<LocalOverview>('/api/local/overview');
  if (!ov.remotes.length) return [connectWindow(err)];
  const r = ov.remotes[0];
  const radio = (name: string, value: string, current: string, title: string, text: string, onchange: (value: string) => void) => h('label', { class: `ls-card${current === value ? ' sel' : ''}` },
    h('input', { type: 'radio', name, value, checked: current === value ? true : null, onchange: () => onchange(value) }),
    h('span', null, h('strong', null, title), h('br'), h('span', { class: 'muted' }, text)));
  const save = async (fn: () => Promise<unknown>) => { try { await fn(); render(); } catch (e) { err.textContent = (e as Error).message; } };
  return [
    windowBox('connected', h('div', { class: 'ls-row' },
      h('span', null, h('strong', null, r.server), ' ', h('span', { class: 'muted' }, `signed in as ${r.user}`)),
      r.error ? h('span', { class: 'error' }, r.error) : null)),
    windowBox('this computer keeps', h('div', { class: 'ls-cards' },
      radio('mode', 'folder', ov.mode, 'files only', 'real folders for your daw. history stays on the node. if you diverge, you reconcile here.', (v) => save(() => post('/api/local/mode', { mode: v }))),
      radio('mode', 'node', ov.mode, 'files and full history', 'this computer runs its own store and can pair with other nodes (set up with stemma init).', (v) => save(() => post('/api/local/mode', { mode: v }))))),
    await nodeOrderWindow(err),
  ];
}

// One project into one folder on this computer: pick the folder, see what will happen to it, press
// bring in. Nothing else is on this page, so it is clear what is being asked.
async function bringView(root: HTMLElement, project: string) {
  const err = h('p', { class: 'error' });
  let ov = await get<LocalOverview>('/api/local/overview');
  // The overview is from the last look; a project made since isn't in it yet. Look again once.
  const known = (o: LocalOverview) => o.folders.some((f) => f.project === project) || o.not_following.some((x) => x.project === project);
  if (ov.remotes.length && !known(ov)) {
    try { ov = await post<LocalOverview>('/api/local/check'); } catch { /* say "not found" below */ }
  }
  root.append(
    h('div', { class: 'muted' }, h('a', { href: '#/folders' }, 'sync'), ' / ', h('a', { href: `#/p/${enc(project)}` }, project), ' / bring in'),
    h('h1', null, `bring ${project} into a folder`),
    h('p', null, 'keeps the project as ordinary files in a folder on this computer, for your daw. the history stays on the node; when the files change here, you push them as a new version.'),
    err);
  if (!ov.remotes.length) { root.append(connectWindow(err)); return; }
  const r = ov.remotes[0];
  const followed = ov.folders.find((f) => f.project === project);
  if (followed) {
    root.append(windowBox('already here', h('p', null, `${project} is already in `, h('span', { class: 'ls-path' }, followed.dir), '. ',
      h('a', { href: `#/folders/folder?dir=${enc(followed.dir)}` }, 'open that folder'))));
    return;
  }
  const p = ov.not_following.find((x) => x.project === project);
  if (!p) {
    root.append(windowBox('not found', h('p', { class: 'muted' }, `the node at ${r.server} doesn’t share a project called “${project}” with ${r.user}.`)));
    return;
  }
  const dir: HTMLInputElement = h('input', { type: 'text', id: 'bring-dir', value: p.suggested_dir, autocomplete: 'off', onchange: () => panel.run() });
  const panel = comparePanel(r.server, p.project, dir);
  const note = h('div', { class: 'muted', role: 'status' });
  const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', onclick: () => act(go, err, async () => {
    const choices = panel.settled();
    if (choices === null) { err.textContent = 'choose what to keep for each file that differs first'; return; }
    note.className = 'muted';
    note.textContent = 'starting…';
    try {
      const { job } = await post<{ job: string }>('/api/local/follow/start', { server: r.server, project: p.project, dir: dir.value.trim(), choices });
      await watchJob(job, note);
    } catch (e) {
      const resumeDir = (e as { resumeDir?: string | null }).resumeDir;
      note.replaceChildren((e as Error).message, ...(resumeDir ? [' ', h('a', { href: `#/folders/folder?dir=${enc(resumeDir)}` }, 'what arrived is kept: resume…')] : []));
      note.className = 'error';
      return;
    }
    location.hash = '#/folders';
  }) }, `bring in ${p.project}`);
  root.append(
    windowBox('1 · which folder', [
      h('label', { for: 'bring-dir' }, 'folder on this computer'),
      h('div', { class: 'ls-row' }, dir,
        h('button', { class: 'button small', type: 'button', onclick: () => pickFolder(dir.value, (chosen) => { dir.value = chosen; panel.run(); }) }, 'choose…')),
      h('p', { class: 'muted hint' }, 'or paste a path: in Finder, select the folder and press \u2325\u2318C (copy as pathname).'),
      h('ul', { class: 'muted ls-explain' },
        h('li', null, 'an empty or new folder: the project’s files are downloaded into it.'),
        h('li', null, 'a folder that already has the files: they are compared first, and matching files are not downloaded again.'),
        h('li', null, 'a file that differs: you choose which to keep, below. nothing is overwritten without a choice.'),
        h('li', null, 'a file only in your folder: it stays, ready to push as a new version.'))]),
    windowBox('2 · what will happen', panel.el),
    windowBox('3 · bring it in', [h('div', { class: 'ls-row' }, go, h('a', { class: 'button', href: '#/folders' }, 'cancel')), note]));
  await panel.run();
}

function connectWindow(err: HTMLElement) {
  const url = h('input', { type: 'text', id: 'c-url', placeholder: 'studio-mini.local:9000', autocomplete: 'off', inputmode: 'url' });
  const user = h('input', { type: 'text', id: 'c-user', autocomplete: 'username' });
  const pass = h('input', { type: 'password', id: 'c-pass', autocomplete: 'current-password' });
  const go = h('button', { class: 'button primary', type: 'submit' }, 'connect');
  const form = h('form', { class: 'ls-form', onsubmit: (e) => {
    e.preventDefault();
    act(go, err, async () => {
      await post('/api/local/connect', { url: url.value.trim(), user: user.value.trim(), password: pass.value });
      pass.value = '';
      render();
    });
  } },
  h('label', { for: 'c-url' }, 'node address'), url,
  h('label', { for: 'c-user' }, 'name'), user,
  h('label', { for: 'c-pass' }, 'password'), pass,
  go);
  return windowBox('connect to a node', [h('p', { class: 'muted' }, 'the node is the other stemma, for example the one on your mac mini. its address is shown where it runs.'), form]);
}

// Transfer speed from the byte counter: bytes per second over the last few seconds, so the number
// settles instead of jumping with each poll. Each call takes the counter as it is now.
function speedMeter() {
  const samples: { t: number; b: number }[] = [];
  return (bytesDone: number) => {
    const now = Date.now();
    samples.push({ t: now, b: bytesDone });
    while (samples.length > 2 && now - samples[0].t > 5000) samples.shift();
    const first = samples[0];
    const secs = (now - first.t) / 1000;
    return secs >= 0.5 ? (bytesDone - first.b) / secs : 0;
  };
}

// A transfer, the way a download manager shows it: a bar, bytes and files moved, the speed, the
// time left, and the file in hand. Before the totals are known (connecting, comparing) it says so
// instead of showing an empty bar.
function transferView(p: TransferProgress, bps: number) {
  if (!p.files_total) return h('span', { class: 'muted' }, 'preparing…');
  const bar = p.bytes_total
    ? h('progress', { max: p.bytes_total, value: p.bytes_done, 'aria-label': 'bytes brought in' })
    : h('progress', { max: p.files_total, value: p.files_done, 'aria-label': 'files brought in' });
  const left = p.bytes_total - p.bytes_done;
  const eta = bps >= 1024 && left > 0 ? `${fmtDuration(left / bps)} left` : '';
  return h('div', { class: 'ls-progress' }, bar,
    h('div', { class: 'ls-stats' },
      h('span', null, `${fmtBytes(p.bytes_done)} of ${fmtBytes(p.bytes_total)}`),
      h('span', { class: 'ls-speed' }, bps >= 1024 ? `${fmtBytes(bps)}/s` : ''),
      h('span', null, eta),
      h('span', null, `${p.files_done} of ${plural(p.files_total, 'file')}`)),
    p.current && p.files_done < p.files_total ? h('div', { class: 'muted ls-name' }, p.current) : null);
}

// Polls a background job, drawing its progress into `note`, until it finishes. `onTick` is given
// each progress reading, so the page can update what the transfer has reached. Rejects with the
// job's own error if it failed.
async function watchJob(id: string, note: HTMLElement, onTick: (progress: TransferProgress) => void = () => {}) {
  const speed = speedMeter();
  const finished = await poll(async () => {
    const j = await get<LocalJob>(`/api/local/job?id=${id}`);
    if (j.status === 'failed') throw Object.assign(new Error(j.error), { resumeDir: j.resume_dir });
    clear(note);
    if (j.status !== 'done') {
      note.append(transferView(j.progress, speed(j.progress.bytes_done - j.progress.bytes_resumed)));
      onTick(j.progress);
    }
    return j;
  }, (j) => j.status === 'done', { every: 400, immediate: true });
  return finished!;
}

// "Syncing now": every transfer this server is running, with its progress, and every folder a sync
// is moving files for in another process (the background watch, the CLI). It polls, so a second
// window on the same server sees what the first one started. `onProgress(project, progress)` is
// told each reading, so a page can update the rows it shows for that project.
function activityBand(onActivity: (activity: LocalActivity) => void = () => {}, onProgress: (project: string, progress: TransferProgress) => void = () => {}) {
  const box = h('div', { class: 'ls-activity', role: 'status' });
  const meters = new Map<string, (bytesDone: number) => number>(); // job id -> speed meter, kept while the job runs
  const draw = (a: LocalActivity) => {
    const rows: HTMLElement[] = [];
    const named = new Set<string>();
    const live = new Set(a.jobs.map((j) => j.job));
    for (const id of meters.keys()) if (!live.has(id)) meters.delete(id);
    for (const j of a.jobs) {
      named.add(j.project);
      if (!meters.has(j.job)) meters.set(j.job, speedMeter());
      const bps = j.progress.files_total ? meters.get(j.job)!(j.progress.bytes_done - j.progress.bytes_resumed) : 0;
      onProgress(j.project, j.progress);
      rows.push(h('div', { class: 'ls-activity-row' },
        h('strong', null, j.project), h('span', { class: 'muted ls-path' }, j.folder),
        transferView(j.progress, bps)));
    }
    for (const b of a.busy) {
      if (named.has(b.project)) continue;
      rows.push(h('div', { class: 'ls-activity-row' },
        h('strong', null, b.project), h('span', { class: 'muted ls-path' }, b.folder),
        h('span', { class: 'muted' }, 'syncing in the background, or in another window')));
    }
    box.replaceChildren(...(rows.length ? [windowBox('syncing now', rows)] : []));
    onActivity(a);
    return rows.length;
  };
  let busy = false;
  void poll(async () => {
    if (!box.isConnected) return; // the page has moved on
    try {
      busy = draw(await get<LocalActivity>('/api/local/activity')) > 0;
    } catch { /* the server is busy or away; try again shortly */ }
  }, () => !box.isConnected, { every: (i) => (i === 0 ? 0 : busy ? 1000 : 4000) });
  return box;
}

// Compares a folder that is not followed yet with the node's line, and lets the person choose what
// to keep where the two differ. Read-only until "bring in" is pressed.
const COMPARE_LABEL: Record<string, string> = { same: 'same', node_only: 'node only', downloaded: 'downloaded', local_only: 'this folder only', differs: 'differs' };

function comparePanel(server: string, project: string, dirInput: { value: string }, line: string | null = null) {
  const box = h('div', { class: 'ls-compare' });
  const choices = new Map<string, string>();
  const statusCells = new Map<string, { el: HTMLElement; status: string }>(); // path -> { el, status } of each row's compared cell
  let differing: string[] = [];
  let noVersions = false; // the project has nothing saved yet: every file here is the folder's own
  const run = async () => {
    const dir = dirInput.value.trim();
    choices.clear();
    statusCells.clear();
    differing = [];
    if (!dir) { box.replaceChildren(h('p', { class: 'muted' }, 'choose a folder to compare it with the node.')); return; }
    box.replaceChildren(h('p', { class: 'muted' }, 'comparing…'));
    try {
      const lineQ = line ? `&line=${enc(line)}` : '';
      const c = await get<{ head: string | null; files: CompareFile[] }>(`/api/local/compare?server=${enc(server)}&project=${enc(project)}&dir=${enc(dir)}${lineQ}`);
      const counts: Record<CompareFile['status'], number> = { same: 0, node_only: 0, local_only: 0, differs: 0 };
      for (const f of c.files) counts[f.status] += 1;
      differing = c.files.filter((f) => f.status === 'differs').map((f) => f.path);
      noVersions = !c.head;
      const chip = (n: number, text: string) => h('span', { class: 'sync-chip' }, h('strong', null, String(n)), ' ', text);
      const rows = c.files.map((f) => {
        const cell = f.status === 'differs'
          ? h('select', { 'aria-label': `keep for ${f.path}`, onchange: (e) => choices.set(f.path, e.target.value) },
            h('option', { value: '' }, 'choose…'),
            h('option', { value: 'mine' }, 'keep this folder\u2019s'),
            h('option', { value: 'theirs' }, 'take the node\u2019s'),
            h('option', { value: 'both' }, 'keep both'))
          : null;
        const status = h('span', { class: `sync-state ls-${f.status === 'same' ? 'synced' : f.status === 'differs' ? 'diverged' : 'pending'}` }, COMPARE_LABEL[f.status]);
        statusCells.set(f.path, { el: status, status: f.status });
        return h('tr', null, h('td', null, f.path), h('td', null, status), h('td', null, cell));
      });
      box.replaceChildren(
        noVersions ? h('p', { class: 'muted' }, 'nothing has been saved to this project yet, so there is nothing to download. the folder follows it, and pushing its files makes the first version.') : '',
        h('div', { class: 'sync-summary' },
          chip(counts.node_only, 'to come in'), chip(counts.local_only, 'only in this folder (kept, ready to push)'),
          chip(counts.same, 'already the same'), chip(counts.differs, 'differ, choose')),
        c.files.length ? h('div', { class: 'sync-table-wrap' }, h('table', { class: 'sync-table' },
          h('thead', null, h('tr', null, ['file', 'compared', 'keep'].map((t) => h('th', null, t)))),
          h('tbody', null, rows))) : h('p', { class: 'muted' }, 'nothing in this folder and nothing on the node.'));
    } catch (e) {
      box.replaceChildren(h('p', { class: 'error' }, (e as Error).message));
    }
  };
  // The choices that the bring-in sends; null when a differing file still has no choice.
  const settled = () => {
    const out: Choices = {};
    for (const path of differing) {
      const v = choices.get(path);
      if (!v) return null;
      out[path] = v;
    }
    return out;
  };
  // Files the transfer has brought in show as downloaded, instead of "node only".
  const mark = (finished: string[]) => {
    for (const path of finished) {
      const c = statusCells.get(path);
      if (!c || c.status !== 'node_only') continue;
      c.status = 'downloaded';
      c.el.textContent = COMPARE_LABEL.downloaded;
      c.el.className = 'sync-state ls-synced';
    }
  };
  return { el: box, run, settled, mark, noVersions: () => noVersions };
}

// Which signed-in node this computer tries first. The first one that answers is used; the rest
// are tried in this order when it does not.
async function nodeOrderWindow(err: HTMLElement) {
  const data = await get<{ nodes: LocalNode[] }>('/api/local/nodes');
  const rows = data.nodes.map((n, i) => {
    const move = (to: number) => async () => {
      const order = data.nodes.map((x) => x.server);
      [order[i], order[to]] = [order[to], order[i]];
      try { await post('/api/local/nodes/order', { order }); render(); } catch (e) { err.textContent = (e as Error).message; }
    };
    return h('li', { class: 'ls-nodeorder' },
      h('span', null, h('strong', null, `${n.rank}. ${n.user}`), ' ', h('span', { class: 'ls-path' }, n.server), ' ',
        h('span', { class: `sync-state ${n.reachable ? 'ls-synced' : 'ls-offline'}` }, n.reachable ? 'answers' : 'unreachable'),
        n.in_use ? h('span', { class: 'sync-state' }, ' in use') : null),
      h('span', { class: 'ls-row' },
        i > 0 ? h('button', { class: 'button small', type: 'button', onclick: move(i - 1) }, 'try first') : null,
        i < data.nodes.length - 1 ? h('button', { class: 'button small', type: 'button', onclick: move(i + 1) }, 'try later') : null));
  });
  return windowBox('nodes this computer uses', rows.length
    ? [h('p', { class: 'muted' }, 'folders sync with the first node that answers, in this order. nothing moves between them by itself.'), h('ul', { class: 'plain' }, rows)]
    : h('p', { class: 'muted' }, 'no node is signed in yet. connect one above.'));
}

// ---- entry ----------------------------------------------------------------------------------

// Draws the folders page for `#/folders/<sub>?<params>` into `root`. `again` redraws the same
// route (after a push, say). `params` is a plain object of the query string.
export async function foldersView(root: HTMLElement, sub: string, params: Record<string, string>, again: () => unknown) {
  render = again;
  const q = new URLSearchParams(params);
  if (sub === 'setup') await setupView(root, q);
  else if (sub === 'bring') await bringView(root, q.get('project') || '');
  else if (sub === 'folder') await folderView(root, q.get('dir') || '');
  else if (sub === 'plan') await planView(root, q.get('dir') || '', q.get('kind'));
  else await overviewView(root);
}
