import { h, clear, windowBox, fmtBytes, basename, plural, fmtTime } from './dom.js';
import { ApiError, get, post } from './api.js';
import { enc, errorText } from './util.js';
import type { ApplyDone, ApplyPlan, FolderBusy, FolderDetail, LocalActivity, PlanConflict, PlanFolders, PlanItem } from './model.js';
import { act, sameDir, stateLabel, wasCutOff } from './folderkit.js';
import type { Choices, OnChoose } from './folderkit.js';
import { activityBand, folderProgress } from './foldertransfer.js';

const conflictText: Record<string, string> = {
  both_modified: 'both changed it',
  both_added: 'both added a different file with this name',
  theirs_deleted: 'removed on the node, changed here',
  mine_deleted: 'removed here, changed on the node',
};

const stat = (n: number, text: string) => h('div', { class: 'ls-stat' }, h('strong', null, String(n)), text);

// A move is a delete and an add copied from the deleted name; both halves count once, as moved.
// A copy whose original stays is an add (that says where it came from).
function moveTest(items: PlanItem[]) {
  const gone = new Set(items.filter((i) => i.op === 'delete' && i.moved).map((i) => i.path));
  return (i: PlanItem) => (i.op === 'add' && !!i.from && gone.has(i.from)) || (i.op === 'delete' && !!i.moved);
}

const noFolders: PlanFolders = { made: [], removed: [] };

// An empty folder made or removed counts as added or deleted, and is listed with a trailing slash.
const folderItems = (dirs: string[], op: string): PlanItem[] => dirs.map((d) => ({ path: `${d}/`, op }));

function planStats(items: PlanItem[], conflicts: PlanConflict[], folders: PlanFolders) {
  const isMove = moveTest(items);
  const n = (op: string) => items.filter((i) => i.op === op && !isMove(i)).length;
  const moved = items.filter((i) => i.op === 'add' && isMove(i)).length;
  return h('div', { class: 'ls-stats' }, stat(n('add') + folders.made.length, 'added'), moved ? stat(moved, 'moved') : null, stat(n('replace'), 'replaced'), stat(n('delete') + folders.removed.length, 'deleted'), stat(conflicts.length, 'your choice'));
}

/** null when nothing comes from the node (a stash). */
function downloadLine(r: ApplyPlan) {
  if (r.download_bytes == null) return null;
  const copied = r.items.filter((i) => i.from).length;
  const what = r.download_bytes ? `${fmtBytes(r.download_bytes)} to download` : 'nothing to download';
  return h('p', { class: 'muted ls-download' }, copied ? `${what}. ${plural(copied, 'file')} the folder already has ${copied === 1 ? 'is' : 'are'} copied from where ${copied === 1 ? 'it is' : 'they are'}.` : `${what}.`);
}

function movesWindow(items: PlanItem[]) {
  const row = (i: PlanItem) => h('li', null, h('span', { class: 'muted' }, `${i.from} → `), i.path);
  return windowBox(`will be moved within the folder · ${items.length}`, h('ul', { class: 'plain' }, items.map(row)));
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
  const row = (i: PlanItem) => h('li', null, i.path, i.size != null ? h('span', { class: 'muted' }, ` · ${fmtBytes(i.size)}`) : null,
    i.from ? h('span', { class: 'muted' }, ` · from ${i.from}, not downloaded`) : null);
  return windowBox(`${title} · ${items.length}`, h('ul', { class: cls }, items.map(row)));
}

function appliedWindow(done: ApplyDone, dir: string) {
  const a = done.applied;
  const f = done.folders ?? noFolders;
  const folderLine = f.made.length || f.removed.length
    ? `${plural(f.made.length, 'empty folder')} made, ${f.removed.length} removed.` : null;
  return windowBox('done', [
    h('p', null, `${plural(a.added, 'file')} added, ${plural(a.replaced, 'file')} replaced, ${plural(a.deleted, 'file')} deleted.`),
    folderLine ? h('p', null, folderLine) : null,
    a.moved ? h('p', { class: 'muted' }, `${plural(a.moved, 'file')} moved within the folder, copied here instead of downloaded.`) : null,
    done.trash ? h('p', { class: 'muted' }, `your own versions of ${plural(a.kept, 'file')} were kept in ${done.trash}`) : null,
    h('p', null, 'this folder now includes the node\'s changes plus what you kept. pushing is a separate step.'),
    h('a', { class: 'button primary', href: `#/folders/folder?dir=${enc(dir)}` }, 'review and push')]);
}

const busyOf = (e: unknown): FolderBusy | null =>
  e instanceof ApiError && e.status === 409 && e.body?.busy === true ? e.body as FolderBusy : null;

const clock = (secs: number) => fmtTime(secs, { seconds: true });

/** "a sync of this folder is already running (applying a plan, started 16:25:35)". */
export function busyText(b: FolderBusy) {
  const since = b.started ? `, started ${clock(b.started)}` : '';
  return `a sync of this folder is already running (${b.what || 'syncing'}${since})`;
}

// Another sync has the folder: nothing failed, so say it calmly and look again when it ends. No
// button: a retry could only queue a second sync.
function busyWindows(dir: string, b: FolderBusy, onDone: () => void) {
  let ended = false;
  const running = (a: LocalActivity) => a.busy.some((x) => sameDir(x.folder, dir)) || a.jobs.some((j) => sameDir(j.folder, dir));
  const band = activityBand((a) => { if (!ended && !running(a)) { ended = true; onDone(); } });
  return [band, windowBox('sync in progress', [
    h('p', { class: 'ls-busy', role: 'status' }, busyText(b), '.'),
    h('p', { class: 'muted' }, 'nothing has gone wrong and nothing needs doing. this page follows it and looks at the folder again when it finishes.')])];
}

function planWindows(r: ApplyPlan, choices: Choices, onChoose: OnChoose) {
  const ops = (op: string) => r.items.filter((i) => i.op === op);
  const decided = new Set(r.conflicts.map((c) => c.path));
  const isMove = moveTest(r.items);
  const plain = (op: string) => ops(op).filter((i) => !decided.has(i.path) && !isMove(i));
  const moves = ops('add').filter((i) => isMove(i) && !decided.has(i.path));
  const folders = r.folders ?? noFolders;
  const deletes = [...ops('delete').filter((i) => !i.moved), ...folderItems(folders.removed, 'delete')];
  const adds = [...plain('add'), ...folderItems(folders.made, 'add')];
  return [
    planStats(r.items, r.conflicts, folders),
    downloadLine(r),
    deletes.length ? fileListWindow('will be deleted', deletes, 'plain ls-del') : null,
    r.conflicts.length ? conflictsWindow(r.conflicts, choices, onChoose) : null,
    moves.length ? movesWindow(moves) : null,
    adds.length ? fileListWindow('will be added', adds) : null,
    plain('replace').length ? fileListWindow('will be replaced', plain('replace')) : null,
  ];
}

export async function planView(root: HTMLElement, dir: string, kind: string | null) {
  const reapply = kind === 'reapply';
  const endpoint = reapply ? '/api/local/reapply' : '/api/local/apply';
  const f = await get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`);
  const err = h('p', { class: 'error' });
  const choices: Choices = {};
  const label = (f.theirs[0] && f.theirs[0].author) || 'theirs';
  const folderLink = `#/folders/folder?dir=${enc(dir)}`;
  const hasPlan = (now: FolderDetail) => reapply ? !!now.stash : now.state === 'behind' || now.state === 'diverged';
  const settled = (now: FolderDetail) => reapply ? !now.stash : now.state === 'synced' || now.state === 'pending';

  root.append(
    h('div', { class: 'muted' }, h('a', { href: '#/folders' }, 'sync'), ' / ', h('a', { href: folderLink }, basename(dir)), ' / plan'),
    h('h1', null, reapply ? 'put your stash back' : 'review before anything changes'),
    h('p', null, 'this is exactly what will happen to ', h('span', { class: 'ls-path' }, dir), '. nothing has happened yet. anything that would be replaced and that the node has never seen is kept in the recovery folder first.'),
    err);
  const body = h('div');
  root.append(body);

  // Set from the click until the answer: the plan cannot change, or be sent twice, while it is applied.
  let applying = false;
  const choose: OnChoose = (path, value) => {
    if (applying) return;
    choices[path] = value;
    draw().catch((e) => { err.textContent = errorText(e); });
  };
  const showBusy = (b: FolderBusy) => {
    err.textContent = '';
    clear(body);
    body.append(...busyWindows(dir, b, () => { recheck().catch((e) => { err.textContent = errorText(e); }); }));
  };
  // No plan to show: it was applied already (a reload, or opened from history), or another sync did it.
  const nothingLeft = (now: FolderDetail, title: string) => {
    clear(body);
    body.append(windowBox(title, [
      h('p', { class: 'ls-noplan' }, `this folder is ${stateLabel(now.state)}. there is no plan left to apply here.`),
      h('a', { class: 'button primary', href: folderLink }, 'open the folder')]));
  };
  async function recheck() {
    const now = await get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`);
    if (hasPlan(now)) { await draw(); return; }
    nothingLeft(now, 'the other sync finished');
  }
  // The answer comes only when every file is in place, so the plan gives way at once to the
  // transfer's progress (from the activity feed) and comes back if the apply fails.
  const applyNow = async () => {
    if (applying) return;
    applying = true;
    const plan = [...body.childNodes];
    const progress = folderProgress(dir);
    body.replaceChildren(windowBox(reapply ? 'putting your changes back' : 'applying the plan', [
      h('p', { class: 'ls-applying', role: 'status' }, reapply ? 'putting your stashed changes back into the folder.' : 'bringing the node\'s changes into the folder.'),
      progress.box,
      h('p', { class: 'muted' }, 'it keeps going if you leave this page; the folder\'s page shows it too.')]));
    let done: ApplyDone;
    try { done = await post<ApplyDone>(endpoint, { dir, choices, label, yes: true }); } catch (e) {
      const busy = busyOf(e);
      if (busy) { showBusy(busy); return; }
      if (!await wasCutOff(dir)) { body.replaceChildren(...plan); throw e; }
      location.hash = folderLink; // the folder's page says what arrived and offers resume
      return;
    } finally { applying = false; progress.stop(); }
    clear(body);
    body.append(appliedWindow(done, dir));
  };
  let asked = 0;
  async function draw() {
    const mine = ++asked;
    let r: ApplyPlan;
    try { r = await post<ApplyPlan>(endpoint, { dir, choices, label }); } catch (e) {
      if (mine !== asked) return;
      const busy = busyOf(e);
      if (!busy) throw e;
      showBusy(busy);
      return;
    }
    if (mine !== asked || applying) return; // a later choice has its own plan on the way
    const open = r.unresolved.length;
    const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', disabled: open > 0 ? true : null, onclick: () => act(go, err, applyNow) },
      open > 0 ? `choose for ${plural(open, 'file')} first` : 'apply this plan');
    clear(body);
    body.append(...planWindows(r, choices, choose).filter(Boolean) as Node[],
      windowBox('apply', h('div', { class: 'ls-row' }, go, h('a', { class: 'button', href: folderLink }, 'cancel, change nothing'))));
  }
  // Asking for a plan the node has nothing for is refused, so a folder already at the node's version
  // is told so calmly; any other state asks, and the refusal says why.
  if (settled(f)) { nothingLeft(f, 'nothing to bring in'); return; }
  await draw();
}
