// The plan: what bringing a node's changes in (or taking theirs) would do, shown before anything is touched.
import { h, clear, windowBox, fmtBytes } from './dom.js';
import { get, post } from './api.js';
import { enc } from './util.js';
import type { ApplyDone, ApplyPlan, FolderDetail, PlanConflict, PlanItem } from './model.js';
import { act, basename, plural, wasCutOff } from './folderkit.js';
import type { Choices, OnChoose } from './folderkit.js';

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
