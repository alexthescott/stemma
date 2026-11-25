// The plan: what bringing a node's changes in (or taking theirs) would do, shown before anything is touched.
import { h, clear, windowBox, fmtBytes } from './dom.js';
import { ApiError, get, post } from './api.js';
import { enc } from './util.js';
import type { ApplyDone, ApplyPlan, FolderBusy, FolderDetail, LocalActivity, PlanConflict, PlanItem } from './model.js';
import { act, basename, plural, sameDir, stateLabel, wasCutOff } from './folderkit.js';
import type { Choices, OnChoose } from './folderkit.js';
import { activityBand } from './foldertransfer.js';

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
    a.moved ? h('p', { class: 'muted' }, `${plural(a.moved, 'file')} moved within the folder, copied here instead of downloaded.`) : null,
    done.trash ? h('p', { class: 'muted' }, `your own versions of ${plural(a.kept, 'file')} were kept in ${done.trash}`) : null,
    h('p', null, 'this folder now includes the node\'s changes plus what you kept. pushing is a separate step.'),
    h('a', { class: 'button primary', href: `#/folders/folder?dir=${enc(dir)}` }, 'review and push')]);
}

/** The answer a folder's sync routes give while another sync of it runs, or null for any other error. */
const busyOf = (e: unknown): FolderBusy | null =>
  e instanceof ApiError && e.status === 409 && e.body?.busy === true ? e.body as FolderBusy : null;

const clock = (secs: number) => new Date(secs * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });

/** "a sync of this folder is already running (applying a plan, started 16:25:35)". */
export function busyText(b: FolderBusy) {
  const since = b.started ? `, started ${clock(b.started)}` : '';
  return `a sync of this folder is already running (${b.what || 'syncing'}${since})`;
}

// Another sync has the folder (a plan being applied from another window, the background watch):
// nothing failed, so this is said calmly, with that sync's progress, and the folder is looked at
// again once it ends. There is nothing to press: a retry could only queue a second sync.
function busyWindows(dir: string, b: FolderBusy, onDone: () => void) {
  let ended = false;
  const running = (a: LocalActivity) => a.busy.some((x) => sameDir(x.folder, dir)) || a.jobs.some((j) => sameDir(j.folder, dir));
  const band = activityBand((a) => { if (!ended && !running(a)) { ended = true; onDone(); } });
  return [band, windowBox('sync in progress', [
    h('p', { class: 'ls-busy', role: 'status' }, busyText(b), '.'),
    h('p', { class: 'muted' }, 'nothing has gone wrong and nothing needs doing. this page follows it and looks at the folder again when it finishes.')])];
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
    draw().catch((e) => { err.textContent = (e as Error).message; });
  };
  const showBusy = (b: FolderBusy) => {
    err.textContent = '';
    clear(body);
    body.append(...busyWindows(dir, b, () => { recheck().catch((e) => { err.textContent = (e as Error).message; }); }));
  };
  // Where the folder stands when there is no plan to show: it was applied already (the page
  // reloaded, or opened again from history), or another sync brought the changes in.
  const nothingLeft = (now: FolderDetail, title: string) => {
    clear(body);
    body.append(windowBox(title, [
      h('p', { class: 'ls-noplan' }, `this folder is ${stateLabel(now.state)}. there is no plan left to apply here.`),
      h('a', { class: 'button primary', href: folderLink }, 'open the folder')]));
  };
  // After another sync of the folder ends: the fresh plan if there is still something to bring in,
  // otherwise where the folder stands now.
  async function recheck() {
    const now = await get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`);
    if (hasPlan(now)) { await draw(); return; }
    nothingLeft(now, 'the other sync finished');
  }
  const applyNow = async () => {
    if (applying) return;
    applying = true;
    let done: ApplyDone;
    try { done = await post<ApplyDone>(endpoint, { dir, choices, label, yes: true }); } catch (e) {
      const busy = busyOf(e);
      if (busy) { showBusy(busy); return; }
      if (!await wasCutOff(dir)) throw e;
      location.hash = folderLink; // the folder's page says what arrived and offers resume
      return;
    } finally { applying = false; }
    clear(body);
    body.append(appliedWindow(done, dir));
  };
  async function draw() {
    let r: ApplyPlan;
    try { r = await post<ApplyPlan>(endpoint, { dir, choices, label }); } catch (e) {
      const busy = busyOf(e);
      if (!busy) throw e;
      showBusy(busy);
      return;
    }
    const open = r.unresolved.length;
    const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', disabled: open > 0 ? true : null, onclick: () => act(go, err, applyNow) },
      open > 0 ? `choose for ${plural(open, 'file')} first` : 'apply this plan');
    clear(body);
    body.append(...planWindows(r, choices, choose).filter(Boolean) as Node[],
      windowBox('apply', h('div', { class: 'ls-row' }, go, h('a', { class: 'button', href: folderLink }, 'cancel, change nothing'))));
  }
  // Asking for a plan the node has nothing for is refused, so a folder already at the node's
  // version is told so calmly instead. Any other state (offline, line gone...) asks, and the
  // refusal says why.
  if (settled(f)) { nothingLeft(f, 'nothing to bring in'); return; }
  await draw();
}
