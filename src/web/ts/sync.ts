import { machineAdmin } from './instance.js';
import { h, clear, windowBox, fmtDate, plural } from './dom.js';
import { get, lastSeen } from './api.js';
import { getNodes, nodeUrls } from './jobs.js';
import { fetchPanel } from './fetchpanel.js';
import { openPushDialog } from './push.js';
import { openMergeDialog } from './merge.js';
import type { Kid } from './dom.js';
import type { LineCopy, NodesOverview, Project, ProjectLog, Role, Snapshot } from './model.js';
import { enc, errorText } from './util.js';

type Refresh = () => void;
export interface StateInfo { label: string; help: string; action: 'pull' | 'push' | 'merge' | null }
export type ProjectDetails = Project & { detail?: Project; error?: unknown };
export type Heads = Map<string, Snapshot | null>;

export const STATES: Record<string, StateInfo> = {
  in_sync:      { label: 'in sync',           help: 'same version on both sides. nothing to move.', action: null },
  fast_forward: { label: 'pull available',    help: 'the peer is ahead and you have nothing it lacks. a pull brings its versions here; your line is not moved until you merge or fast-forward it.', action: 'pull' },
  new:          { label: 'new from peer',     help: 'the peer has a line you do not have locally yet.', action: 'pull' },
  ahead:        { label: 'push available',    help: 'you are ahead; the peer lacks your versions. push sends them, and the peer gets them as a copy named for you.', action: 'push' },
  diverged:     { label: 'diverged',          help: 'both sides have versions the other lacks. merging is your decision: pick files, or keep both as lines.', action: 'merge' },
  unknown:      { label: 'not checked',       help: 'this copy has no local line to compare with yet.', action: null },
};

const short = (id: string | null | undefined) => (id ? id.slice(0, 12) : '–');

const OVERVIEW = '/api/sync/overview';
type Overview = { projects: (Project & { detail: Project; heads: Record<string, Snapshot | null> })[] };

/** `nodes`: null except for an admin. */
export interface SyncData { details: ProjectDetails[]; heads: Heads; nodes: NodesOverview | null; nodesError?: unknown }

export async function loadSyncData(me: { role: Role; user: string | null }): Promise<SyncData> {
  let nodesError: unknown;
  const [ov, nodes] = await Promise.all([
    get<Overview>(OVERVIEW),
    machineAdmin(me.role) ? getNodes().catch((e: unknown) => { nodesError = e; return null; }) : Promise.resolve(null),
  ]);
  const details: ProjectDetails[] = ov.projects.map((p) => ({ ...p, detail: p.detail }));
  const heads: Heads = new Map();
  for (const p of ov.projects) {
    for (const [line, snap] of Object.entries(p.heads || {})) heads.set(`${p.name}\u0000${line}`, snap);
  }
  return { details, heads, nodes, nodesError };
}

/** The state that most needs a person, or null when that node holds no copy. */
export function peerState(p: ProjectDetails, peer: string): string | null {
  const rank = ['diverged', 'fast_forward', 'new', 'ahead', 'in_sync', 'unknown'];
  let best: string | null = null;
  for (const l of p.detail?.lines || []) {
    const r = l.remote;
    if (!r || r.peer !== peer) continue;
    if (best === null || rank.indexOf(r.state) < rank.indexOf(best)) best = r.state;
  }
  return best;
}

export function projectWindow(p: ProjectDetails, heads: Heads, refresh: Refresh) {
  if (p.error) {
    return windowBox(p.name, [h('p', { class: 'error' }, errorText(p.error))]);
  }
  const lines = p.detail!.lines || [];
  const locals = lines.filter((l) => !l.remote);
  const copies = lines.filter((l) => l.remote);
  const lineNames = locals.map((l) => l.name);
  const slot = h('div', { class: 'sync-slot' });
  const parts = [
    h('p', { class: 'muted' }, `${p.access || 'member'} · ${plural(locals.length, 'local line')} · ${plural(copies.length, 'copy', 'copies')} from peers`),
    h('h3', null, 'local lines'),
    table(['line', 'head', 'by', 'when', 'message'], locals.map((l) => {
      const s = heads.get(`${p.name}\u0000${l.name}`);
      return [
        h('code', null, l.name),
        h('code', { title: s?.id || '' }, short(s?.id || l.head)),
        s?.author || '–',
        s ? fmtDate(s.timestamp) : '–',
        s?.message || '',
      ];
    })),
  ];
  if (copies.length) {
    parts.push(h('h3', null, 'copies from peers'));
    parts.push(table(['copy', 'from', 'state', 'what you can do'], copies.map((l) => {
      const r = l.remote!;
      const st = STATES[r.state] || STATES.unknown;
      return [
        h('code', null, l.name),
        `${r.peer || 'unpaired node'}${r.line ? ` · its ${r.line}` : ''}`,
        h('span', { class: `sync-state sync-${r.state}`, title: st.help }, st.label),
        actions(p.name, l.name, r, st, lineNames, refresh, slot),
      ];
    })));
    parts.push(slot);
  } else {
    parts.push(h('p', { class: 'muted' }, 'no copies from peers yet. pair a node and pull to see its lines here.'));
  }
  return windowBox(p.name, parts);
}

function actions(project: string, copy: string, r: LineCopy, st: StateInfo, lineNames: string[], refresh: Refresh, slot: HTMLElement) {
  const out: HTMLElement[] = [];
  if (st.action === 'pull' && r.peer) {
    out.push(h('button', { class: 'button small', type: 'button', onclick: () => {
      const panel = fetchPanel(r.peer!, project, refresh);
      slot.replaceChildren(h('h3', null, `pull from ${r.peer}`), panel);
      panel.check?.();
    } }, 'pull from ' + r.peer));
  }
  if (st.action === 'push' && r.peer) {
    out.push(h('button', { class: 'button small', type: 'button', onclick: () =>
      openPushDialog({ project, peer: r.peer!, lines: [r.local || copy.split('@')[0]], onDone: refresh }) }, 'push…'));
  }
  if (st.action === 'merge' || st.action === 'pull') {
    const into = r.local || copy.split('@')[0];
    if (lineNames.includes(into)) {
      out.push(h('button', { class: 'button small', type: 'button', onclick: () =>
        openMergeDialog({ project, into, lines: lineNames, from: copy, onDone: refresh }) }, 'compare & merge…'));
    }
  }
  return out.length ? h('span', { class: 'sync-actions' }, ...out) : h('span', { class: 'muted' }, '–');
}

export function legendPane() {
  return h('details', { class: 'info-pane' },
    h('summary', null, 'ⓘ what the states mean'),
    h('dl', { class: 'sync-legend' }, ...Object.entries(STATES).flatMap(([k, s]) => [
      h('dt', null, h('span', { class: `sync-state sync-${k}` }, s.label)),
      h('dd', null, s.help),
    ])));
}

function table(head: string[], rows: Kid[][]) {
  return h('div', { class: 'sync-table-wrap' }, h('table', { class: 'sync-table' },
    h('thead', null, h('tr', null, head.map((c) => h('th', { scope: 'col' }, c)))),
    h('tbody', null, rows.map((cells) => h('tr', null, cells.map((c) => h('td', null, c)))))));
}
