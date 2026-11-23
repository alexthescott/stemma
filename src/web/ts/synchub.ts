// The sync page: what is out of step, and what moves when. Ordered by urgency, not by kind of object:
//   map          this computer, the node, and the nodes linked to it, with what waits on each link
//   needs you    folders and lines that wait for a decision (diverged, line gone, node ahead, merged up)
//   safe moves   the pushes and bring-ins that lose nothing, reviewed as one plan, then run as planned
//   projects     one table: each project's folder here and where it stands on every linked node
//   not following   shared with you, nothing downloaded until you bring it in
//   setup        what this computer is, reach, nodes and accounts, one line each (syncsetup.ts has them)
// Nothing syncs by itself: every move is a button, and a plan is shown before files change.
// The old tab addresses (#/sync/folders, #/sync/projects) scroll to the table; the settings addresses
// (#/sync/nodes, ...) open the setup screen (app.ts). The drill-down screens of a single folder
// (#/folders/folder, plan, setup) keep their own routes.
import { h, windowBox } from './dom.js';
import { get, post } from './api.js';
import { legendPane, loadSyncData, peerState, projectWindow, STATES } from './sync.js';
import type { ProjectDetails, SyncData } from './sync.js';
import { folderAction, markLiveRows, stateNote, watchOverview } from './folderoverview.js';
import { activityBand, interruptedTag, interruptedText } from './foldertransfer.js';
import { instance, localFolders, machineAdmin } from './instance.js';
import type { BatchPlan, BatchRun, FolderSummary, LocalActivity, LocalOverview, ReachState, Role } from './model.js';
import { act, ago, sameDir, tag } from './folderkit.js';
import { enc, errorText } from './util.js';

export type HubTab = 'overview' | 'folders' | 'projects';

type Me = { role: Role; user: string | null };
const plural = (n: number, w: string) => `${n} ${w}${n === 1 ? '' : 's'}`;
const base = (p: string) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p;
/** More linked nodes than this fold into one column of the table. */
const MAX_PEER_COLUMNS = 4;

/** One line of the needs-you box: who, what is wrong, and the one button that starts putting it right. */
interface Need { project: string; where: string; text: string; label: string; primary: boolean; href?: string; onclick?: () => void }

/** What each waiting folder needs, as a sentence and the one button that starts it. */
function waiting(f: FolderSummary): Need | null {
  const folder = `#/folders/folder?dir=${enc(f.dir)}`;
  const need = (text: string, href: string, label: string, primary: boolean): Need => ({ project: f.project, where: base(f.dir), text, href, label, primary });
  switch (f.state) {
    case 'diverged':
      return need(`${f.merged_into ? `merged into ${f.merged_into} · ` : ''}diverged: ${plural(f.mine, 'file')} changed here, node +${f.behind}`,
        folder, f.merged_into ? `reconcile with ${f.merged_into}` : 'reconcile', true);
    case 'line_gone':
      return need(`line “${f.line}” was deleted on the node · files here are untouched`, folder, 'choose a line', true);
    case 'behind':
      return need(`${f.merged_into ? `merged into ${f.merged_into} · ` : ''}node is ahead by ${plural(f.behind, 'version')}`,
        `#/folders/plan?dir=${enc(f.dir)}`, `bring in ${f.behind}`, false);
    case 'pending':
    case 'synced':
      return f.merged_into ? need(`line “${f.line}” was merged into ${f.merged_into}`, folder, `follow ${f.merged_into}…`, false) : null;
    case 'never_synced':
      return need('linked, not synced yet: push it as the first version, or bring the node’s in', folder, 'open', false);
    default: return null;
  }
}

function needsYou(needs: Need[]) {
  if (!needs.length) return null;
  // Decisions first (diverged, line gone), then the rest.
  const rows = [...needs].sort((a, b) => Number(b.primary) - Number(a.primary));
  return windowBox(`needs you · ${rows.length}`, h('div', { class: 'hub-needs' }, rows.map((n) =>
    h('div', { class: `hub-need${n.primary ? ' hot' : ''}` },
      h('div', null, h('strong', null, n.project), ' ', h('span', { class: 'muted' }, n.where), h('br'), h('span', null, n.text)),
      n.href
        ? h('a', { class: `button small${n.primary ? ' primary' : ''}`, href: n.href }, n.label)
        : h('button', { class: `button small${n.primary ? ' primary' : ''}`, type: 'button', onclick: n.onclick }, n.label)))), 'hub-needs-win');
}

// ---- the map ------------------------------------------------------------------------------------

const mapBox = (kind: string, name: string, note: string, dashed = false) =>
  h('div', { class: `hub-map-box${dashed ? ' dashed' : ''}` }, h('span', { class: 'muted' }, kind), h('strong', null, name), h('span', { class: 'muted' }, note));
const mapLink = (top: string, bottom: string, hot = false, dashed = false) =>
  h('div', { class: `hub-map-link${hot ? ' hot' : ''}${dashed ? ' dashed' : ''}` }, h('strong', null, top), h('span', { class: 'rule' }), h('span', { class: 'muted' }, bottom));

function hubMap(ov: LocalOverview | null, data: SyncData | null, needCount: number, pushCount: number) {
  const parts: HTMLElement[] = [];
  const client = instance().kind === 'client';
  const folders = ov?.folders.length ?? 0;
  const peers = data?.nodes?.peers ?? [];
  if (client) {
    const remote = ov?.remotes[0];
    parts.push(mapBox('this computer', 'syncing folders only', plural(folders, 'folder')));
    parts.push(mapLink(needCount ? `${needCount} need you` : 'in step', remote ? `signed in as ${remote.user}` : 'not signed in', needCount > 0));
    parts.push(mapBox('node · holds every version', remote ? remote.server.replace(/^https?:\/\//, '') : 'no node yet',
      remote ? `scope: ${remote.scope === 'node' ? 'everything shared with you' : 'projects you bring in'}` : 'connect one under setup'));
  } else {
    const n = data?.nodes?.node;
    parts.push(mapBox('this node · holds every version', n?.name || 'this node',
      `${plural(data?.details.length ?? 0, 'project')}${folders ? ` · ${plural(folders, 'folder')} on this computer` : ''}`));
  }
  if (peers.length) {
    parts.push(mapLink(pushCount ? `${pushCount} to push` : 'in step', 'by hand only', false, true));
    parts.push(mapBox('linked nodes', plural(peers.length, 'node'), peers.map((p) => p.name).join(' · '), true));
  }
  return h('div', { class: 'hub-map' }, ...parts);
}

// ---- the projects table -------------------------------------------------------------------------

/** One row of the table: a project, and (on a computer with folders) one of the folders following it. */
interface Row { project: string; folder: FolderSummary | null; first: boolean; detail: ProjectDetails | null }

function buildRows(ov: LocalOverview | null, data: SyncData | null): Row[] {
  const byProject = new Map<string, FolderSummary[]>();
  for (const f of ov?.folders ?? []) byProject.set(f.project, [...(byProject.get(f.project) ?? []), f]);
  // "projects i bring in": a sync-only computer lists only what it follows. The scope is a label that
  // stays, so a person who chose "everything shared with me" sees them all.
  const followedOnly = instance().kind === 'client' && ov?.remotes[0]?.scope === 'projects';
  const rows: Row[] = [];
  const seen = new Set<string>();
  for (const d of data?.details ?? []) {
    seen.add(d.name);
    const fs = byProject.get(d.name) ?? [];
    if (!fs.length) {
      if (!followedOnly) rows.push({ project: d.name, folder: null, first: true, detail: d });
      continue;
    }
    fs.forEach((f, i) => rows.push({ project: d.name, folder: f, first: i === 0, detail: d }));
  }
  for (const [name, fs] of byProject) {
    if (seen.has(name)) continue;
    fs.forEach((f, i) => rows.push({ project: name, folder: f, first: i === 0, detail: null }));
  }
  return rows;
}

/** A project against one node: a word and a glyph (drawn by the stylesheet from the class), and a
 *  button that opens the row's details when there is a move to make. */
function peerCell(row: Row, peer: string, open: (project: string) => void) {
  const st = row.detail ? peerState(row.detail, peer) : null;
  if (!st) return h('span', { class: 'sync-state sync-none' }, 'not there');
  const info = STATES[st] || STATES.unknown;
  if (!info.action) return h('span', { class: `sync-state sync-${st}`, title: info.help }, info.label);
  return h('button', { class: `sync-state sync-${st} cell-btn`, type: 'button', title: info.help, onclick: () => open(row.project) }, info.label);
}

/** The folded column, for more nodes than fit: how many of them have a move for this project. */
function foldedPeerCell(row: Row, peers: string[], open: (project: string) => void) {
  const states = peers.map((p) => (row.detail ? peerState(row.detail, p) : null));
  const moves = states.filter((s) => s && STATES[s]?.action).length;
  const diverged = states.filter((s) => s === 'diverged').length;
  if (!moves) return h('span', { class: 'sync-state sync-in_sync' }, `${plural(peers.length, 'node')} · in step`);
  return h('button', { class: `sync-state ${diverged ? 'sync-diverged' : 'sync-ahead'} cell-btn`, type: 'button', onclick: () => open(row.project) },
    `${plural(peers.length, 'node')} · ${diverged ? `${diverged} diverged` : `${moves} to move`}`);
}

function projectsTable(opts: {
  ov: LocalOverview | null; data: SyncData | null; mine: boolean; err: HTMLElement; again: () => unknown;
}) {
  const { ov, data, mine, err, again } = opts;
  const rows = buildRows(ov, data);
  const peers = data?.nodes?.peers.map((p) => p.name) ?? [];
  const folded = peers.length > MAX_PEER_COLUMNS;
  if (!rows.length) {
    return windowBox('projects', h('p', { class: 'muted' }, mine ? 'no folders yet. bring a project in below.' : 'no projects yet.'), 'hub-projects-win');
  }
  // Each row can open its details below it: the lines, their heads and the pull, push and merge
  // buttons of every copy from a linked node.
  const detailRows = new Map<string, HTMLElement>();
  const open = (project: string) => {
    const tr = detailRows.get(project);
    if (!tr) return;
    tr.hidden = !tr.hidden;
    if (!tr.hidden) tr.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
  };
  const columns = ['project', ...(mine ? ['folder on this computer'] : []),
    ...(folded ? ['linked nodes'] : peers), ''];
  const span = columns.length;
  const trs: HTMLElement[] = [];
  for (const row of rows) {
    const f = row.folder;
    const cells: HTMLElement[] = [h('td', null, h('a', { href: `#/p/${enc(row.project)}` }, h('strong', null, row.project)))];
    if (mine) {
      cells.push(f
        ? h('td', null, f.interrupted ? interruptedTag() : tag(f.state), h('br'), h('span', { class: 'muted' }, f.interrupted ? interruptedText(f.interrupted) : stateNote(f)), h('br'), h('span', { class: 'muted ls-path' }, f.dir))
        : h('td', null, h('span', { class: 'sync-state sync-none' }, 'not following'), h('br'), h('span', { class: 'muted' }, 'nothing is downloaded until you bring it in')));
    }
    if (row.first) {
      cells.push(...(folded ? [h('td', null, foldedPeerCell(row, peers, open))] : peers.map((p) => h('td', null, peerCell(row, p, open)))));
    } else {
      cells.push(...(folded ? [h('td')] : peers.map(() => h('td'))));
    }
    cells.push(h('td', null, f ? folderAction(f, err, again)
      : mine ? h('a', { class: 'button small', href: `#/folders/bring?project=${enc(row.project)}` }, 'bring in…')
        : h('a', { class: 'button small', href: `#/p/${enc(row.project)}` }, 'open')));
    // The row names its project and state so the live "syncing now" band can mark it while it moves.
    const attrs: Record<string, string | null> = f
      ? { class: f.state === 'diverged' ? 'ls-hot' : null, 'data-project': f.project, 'data-dir': f.dir, 'data-state': f.state }
      : { 'data-project': row.project };
    cells.forEach((c, i) => c.setAttribute('data-label', columns[i]));
    const tr = h('tr', attrs, cells);
    trs.push(tr);
    if (row.first && row.detail && data && !detailRows.has(row.project)) {
      const body = h('td', { colspan: String(span) });
      const detailTr = h('tr', { class: 'hub-detail', hidden: true }, body);
      body.append(projectWindow(row.detail, data.heads, () => { void again(); }));
      detailRows.set(row.project, detailTr);
      trs.push(detailTr);
    }
  }
  const table = h('div', { class: 'sync-table-wrap' }, h('table', { class: 'sync-table hub-table' },
    h('thead', null, h('tr', null, columns.map((c) => h('th', { scope: 'col' }, c)))),
    h('tbody', null, trs)));
  return windowBox('projects', [
    h('p', { class: 'muted' }, mine
      ? 'one row per project: its folder here, and where it stands on each linked node'
      : 'one row per project, and where it stands on each linked node'),
    table,
    h('p', { class: 'muted hub-glyphs' }, '■ waits for you  ▣ a move is available  □ in step  ▨ not set up')], 'hub-projects-win');
}

// ---- safe moves ---------------------------------------------------------------------------------

const moveText = (m: BatchPlan['moves'][number]) =>
  m.kind === 'push' ? `push ${plural(m.count, 'file')} of ${m.project} to the node` : `bring in ${plural(m.count, 'version')} of ${m.project}`;

/** The bar that offers the batch, and the plan it opens: what would be done, what is left out and
 *  why, one button to do exactly that. A plan is for the folders as they are now: if one changed
 *  since it was shown, running it is refused and the new plan is shown instead. */
function safeMoves(folders: FolderSummary[], again: () => unknown) {
  const ready = folders.filter((f) => !f.interrupted);
  const pushes = ready.filter((f) => f.state === 'pending').length;
  const bringIns = ready.filter((f) => f.state === 'behind').length;
  if (!pushes && !bringIns) return null;
  const slot = h('div', { class: 'hub-plan-slot' });
  const err = h('p', { class: 'error', role: 'alert' });
  const summary = [pushes ? `${plural(pushes, 'folder')} to push` : '', bringIns ? `${plural(bringIns, 'folder')} to bring in` : ''].filter(Boolean).join(' · ');

  const showPlan = async (notice = '') => {
    slot.replaceChildren(h('p', { class: 'muted' }, 'looking at every folder…'));
    let plan: BatchPlan;
    try { plan = await post<BatchPlan>('/api/local/batch/plan', {}); } catch (e) { slot.replaceChildren(h('p', { class: 'error' }, errorText(e))); return; }
    const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', disabled: plan.moves.length ? null : true, onclick: () => act(go, err, async () => {
      err.textContent = '';
      let run: BatchRun;
      try { run = await post<BatchRun>('/api/local/batch/run', { moves: plan.moves }); } catch (e) {
        if ((e as { status?: number }).status === 409) { await showPlan('something changed since this plan was made. this is the new one; nothing was moved.'); return; }
        throw e;
      }
      const bad = run.results.filter((r) => !r.ok);
      slot.replaceChildren(windowBox('done', [
        h('p', null, `${plural(run.results.length - bad.length, 'move')} done${bad.length ? `, ${bad.length} failed` : ''}.`),
        ...bad.map((r) => h('p', { class: 'error' }, `${r.project}: ${r.error}`)),
        h('button', { class: 'button primary', type: 'button', onclick: () => { void again(); } }, 'ok')]));
    }) }, plan.moves.length ? `do ${plural(plan.moves.length, 'move')}` : 'nothing to do');
    slot.replaceChildren(windowBox('the plan', [
      notice ? h('p', { class: 'muted' }, notice) : null,
      plan.moves.length
        ? h('ul', { class: 'plain' }, plan.moves.map((m) => h('li', null, moveText(m))))
        : h('p', { class: 'muted' }, 'no safe moves right now.'),
      ...(plan.skipped.length ? [h('p', { class: 'muted' }, 'left out, for you to decide:'),
        h('ul', { class: 'plain' }, plan.skipped.map((s) => h('li', null, h('strong', null, s.project), ' ', h('span', { class: 'muted' }, s.reason))))] : []),
      h('div', { class: 'ls-row' }, go, h('button', { class: 'button', type: 'button', onclick: () => slot.replaceChildren() }, 'cancel, change nothing')),
      err]));
  };
  return h('div', { class: 'hub-safe' },
    windowBox('safe moves', [
      h('div', { class: 'ls-row' },
        h('span', null, h('strong', null, summary), h('br'),
          h('span', { class: 'muted' }, 'only moves that lose nothing of yours. a diverged folder is never in here. you see the whole plan, then confirm.')),
        h('button', { class: 'button', type: 'button', onclick: () => { err.textContent = ''; void showPlan(); } }, 'review the plan'))], 'hub-safe-win'),
    slot);
}

// ---- not following, and the setup summary -----------------------------------------------------------

function notFollowing(ov: LocalOverview | null, shown: Set<string>) {
  const rest = (ov?.not_following ?? []).filter((p) => !shown.has(p.project));
  if (!rest.length) return null;
  return windowBox(`shared with you, not following · ${rest.length}`, h('ul', { class: 'plain' }, rest.map((p) =>
    h('li', { class: 'ls-nf' },
      h('span', null, h('strong', null, p.project), ' ', h('span', { class: 'sync-state' }, 'not following'), h('br'),
        h('span', { class: 'muted' }, 'nothing is downloaded until you bring it in')),
      h('a', { class: 'button small', href: `#/folders/bring?project=${enc(p.project)}` }, 'bring in…')))));
}

/** Each setting at a glance, as a link to its section of the setup screen. */
function setupSummary(opts: { admin: boolean; mine: boolean; hosting: boolean; ov: LocalOverview | null; data: SyncData | null }) {
  const { admin, mine, hosting, ov, data } = opts;
  const cards: HTMLElement[] = [];
  const card = (id: string, kind: string, value: string, note: string) => {
    const value$ = h('strong', null, value);
    cards.push(h('a', { class: 'hub-setup-card', href: `#/sync/${id}` }, h('span', { class: 'muted' }, kind), value$, h('span', { class: 'muted' }, note)));
    return value$;
  };
  if (admin || mine) {
    card('computer', 'this computer', instance().kind !== 'client' && instance().store ? 'hosting a node' : 'syncing folders only',
      instance().kind !== 'client' && instance().store ? 'other computers sign in and sync with it' : 'every version stays on the node');
  }
  if (hosting) {
    const v = card('reach', 'reach', '…', 'who can reach this node');
    get<ReachState>('/api/reach').then((r) => { v.textContent = r.mode === 'local' ? 'only this computer' : r.mode === 'tailnet' ? 'my tailnet' : 'the internet'; }, () => { v.textContent = 'not known'; });
  }
  if (admin) {
    const n = data?.nodes?.peers ?? [];
    card('nodes', 'nodes', n.length ? `${n.length} linked` : 'none linked', n.length ? n.map((p) => p.name).join(' · ') : 'exchange versions by hand');
  }
  if (mine || hosting) {
    const r = ov?.remotes[0];
    card('accounts', 'accounts', r ? `signed in as ${r.user}` : 'who is signed in where', r ? (r.scope === 'node' ? 'everything shared with me' : 'projects i bring in') : 'and who may sign in here');
  }
  if (!cards.length) return null;
  return h('section', { class: 'hub-setup' },
    h('div', { class: 'hub-setup-head' }, h('h2', null, 'setup'), h('span', { class: 'muted' }, 'set once, read here at a glance')),
    h('div', { class: 'hub-setup-cards' }, cards));
}

// ---- the page -----------------------------------------------------------------------------------

export async function syncHubView(root: HTMLElement, tab: HubTab, me: Me, again: () => unknown) {
  const admin = machineAdmin(me.role);
  // This computer's folders: only from a browser on it. On a node they are its host's, so its admin
  // only; on a sync-only computer they are the person's own, whatever their role on the node.
  const mine = localFolders() && (admin || instance().kind === 'client');
  // Who can reach this node: its admin, at the node's own computer (a change there needs the passkey).
  const hosting = admin && instance().kind === 'host' && !!instance().store;

  const [ov, activity, data] = await Promise.all([
    mine ? get<LocalOverview>('/api/local/overview').catch(() => null) : Promise.resolve(null),
    mine ? get<LocalActivity>('/api/local/activity').catch(() => null) : Promise.resolve(null),
    loadSyncData(me).catch(() => null),
  ]);
  const err = h('p', { class: 'error', role: 'alert' });
  // A folder some process is syncing right now needs nothing from the person.
  const moving = (f: FolderSummary) => !!activity?.busy.some((b) => sameDir(b.folder, f.dir));
  const folders = ov?.folders ?? [];

  // Needs you: folders first, then the lines that diverged from a linked node.
  const needs: Need[] = folders.filter((f) => !moving(f)).map(waiting).filter((n): n is Need => !!n);
  const table = projectsTable({ ov, data, mine, err, again });
  const openRow = (project: string) => {
    for (const t of table.querySelectorAll<HTMLElement>('tr[data-project]')) {
      if (t.dataset.project === project) { const d = t.nextElementSibling as HTMLElement | null; if (d?.classList.contains('hub-detail')) { d.hidden = false; d.scrollIntoView({ block: 'nearest', behavior: 'smooth' }); } return; }
    }
  };
  for (const d of data?.details ?? []) {
    for (const p of data?.nodes?.peers ?? []) {
      if (peerState(d, p.name) === 'diverged') {
        needs.push({ project: d.name, where: p.name, text: `diverged from ${p.name}: both sides have versions the other lacks. merging is your decision.`,
          label: 'merge…', primary: true, onclick: () => openRow(d.name) });
      }
    }
  }
  const pushCount = (data?.details ?? []).reduce((n, d) => n + (data?.nodes?.peers ?? []).filter((p) => {
    const s = peerState(d, p.name);
    return s && STATES[s]?.action === 'push';
  }).length, 0);

  const checked = h('span', { class: 'sync-checked muted' }, ov ? `checked ${ago(ov.checked_at)}` : '');
  const lookNow: HTMLButtonElement = h('button', { class: 'button', type: 'button', onclick: () => act(lookNow, err, async () => { await post('/api/local/check'); await again(); }) }, 'look now');
  if (ov) watchOverview(root, ov.checked_at ?? 0, checked, () => { void again(); });
  const shown = new Set(buildRows(ov, data).map((r) => r.project));
  const setup = setupSummary({ admin, mine, hosting, ov, data });

  const notes: HTMLElement[] = [];
  if (mine && ov && !ov.remotes.length && !ov.folders.length) {
    notes.push(windowBox('folders on this computer', h('p', { class: 'muted' }, 'no node is connected to this computer yet. ', h('a', { href: '#/folders/setup' }, 'set up a folder'), ' to keep a project beside your files.')));
  } else if (mine && ov && !ov.remotes.length) {
    notes.push(windowBox('no node signed in', h('p', null, 'these folders follow a node this computer is not signed in to. ', h('a', { href: '#/folders/setup' }, 'sign in'), ' to sync them; nothing in them changes meanwhile.')));
  }

  root.replaceChildren(
    h('div', { class: 'page-head sync-head' }, h('h1', null, 'sync'),
      h('div', { class: 'sync-head-actions' }, checked, ...(mine ? [lookNow] : []),
        ...(setup ? [h('a', { class: 'button', href: '#/sync/setup' }, 'setup')] : []))),
    h('p', { class: 'muted sync-note' }, 'what is out of step, and what moves when · nothing syncs by itself'),
    ...(mine ? [activityBand(markLiveRows)] : []),
    err,
    hubMap(ov, data, needs.length, pushCount),
    ...notes,
    ...[needsYou(needs), ...(mine ? [safeMoves(folders, again)] : [])].filter((n): n is HTMLElement => !!n),
    h('div', { class: 'hub-section', id: 'hub-projects' }, table),
    ...[notFollowing(ov, shown), setup].filter((n): n is HTMLElement => !!n),
    h('div', { class: 'hub-section' }, legendPane()));
  if (tab !== 'overview') document.getElementById('hub-projects')?.scrollIntoView({ block: 'start' });
}
