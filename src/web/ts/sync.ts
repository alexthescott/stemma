// Sync: what this node holds, where it came from, and what a pull or push would do. Read-only
// until you press an action, and every action reuses the existing dialog (fetch, push, merge).
// Nothing here moves data by itself.
import { h, clear, windowBox, fmtDate } from './dom.js';
import { get, lastSeen } from './api.js';
import { getNodes, nodeUrls, ago, plural } from './jobs.js';
import { fetchPanel } from './fetchpanel.js';
import { openPushDialog } from './push.js';
import { openMergeDialog } from './merge.js';
import type { Kid } from './dom.js';
import type { LineCopy, NodesOverview, Project, ProjectLog, Role, Snapshot } from './model.js';
import { enc, errorText } from './util.js';

type Refresh = () => void;
interface StateInfo { label: string; help: string; action: 'pull' | 'push' | 'merge' | null }
type ProjectDetails = Project & { detail?: Project; error?: unknown };
type Heads = Map<string, Snapshot | null>;

// What each state means in words, and which action it offers.
const STATES: Record<string, StateInfo> = {
  in_sync:      { label: 'in sync',           help: 'Same version on both sides. Nothing to move.', action: null },
  fast_forward: { label: 'pull available',    help: 'The peer is ahead and you have nothing it lacks. A pull brings its versions here; your line is not moved until you merge or fast-forward it.', action: 'pull' },
  new:          { label: 'new from peer',     help: 'The peer has a line you do not have locally yet.', action: 'pull' },
  ahead:        { label: 'push available',    help: 'You are ahead; the peer lacks your versions. Push sends them, and the peer gets them as a copy named for you.', action: 'push' },
  diverged:     { label: 'diverged',          help: 'Both sides have versions the other lacks. Merging is your decision: pick files, or keep both as lines.', action: 'merge' },
  unknown:      { label: 'not checked',       help: 'This copy has no local line to compare with yet.', action: null },
};

const short = (id: string | null | undefined) => (id ? id.slice(0, 12) : '—');

const OVERVIEW = '/api/sync/overview';
/** Every project the caller can see, with its detail and the head of each local line (`heads`). */
type Overview = { projects: (Project & { detail: Project; heads: Record<string, Snapshot | null> })[] };

export async function syncView(root: HTMLElement, me: { role: Role; user: string | null }) {
  clear(root);
  root.append(h('div', { class: 'page-head' }, h('h1', null, 'sync'),
    h('span', { class: 'muted' }, 'what this node holds, what came from where, and what a push or pull would do')));
  const body = h('div');
  root.append(body);

  // Paint what this page last saw straight away, then replace it with the node's answer.
  const paint = (ov: Overview, nodes: NodesOverview | null) => {
    const details: ProjectDetails[] = ov.projects.map((p) => ({ ...p, detail: p.detail }));
    const heads: Heads = new Map();
    for (const p of ov.projects) {
      for (const [line, snap] of Object.entries(p.heads || {})) heads.set(`${p.name}\u0000${line}`, snap);
    }
    const refresh = () => syncView(root, me);
    body.replaceChildren(
      summary(details),
      legendPane(),
      ...(nodes ? [storeWindow(nodes)] : []),
      ...details.map((p) => projectWindow(p, heads, refresh)),
      ...(nodes ? [peersWindow(nodes, refresh)] : []));
  };

  const cached = lastSeen<Overview>(OVERVIEW);
  if (cached) paint(cached, me.role === 'admin' ? lastSeen<NodesOverview>(nodeUrls.list) ?? null : null);
  else body.append(h('p', { class: 'muted' }, 'reading the store…'));

  const [ov, nodes] = await Promise.all([
    get<Overview>(OVERVIEW),
    me.role === 'admin' ? getNodes().catch(() => null) : Promise.resolve(null),
  ]);
  paint(ov, nodes);
}

function summary(details: ProjectDetails[]) {
  let locals = 0, copies = 0, pulls = 0, pushes = 0, merges = 0;
  for (const p of details) {
    for (const l of p.detail?.lines || []) {
      if (l.remote) {
        copies++;
        const a = STATES[l.remote.state]?.action;
        if (a === 'pull') pulls++; else if (a === 'push') pushes++; else if (a === 'merge') merges++;
      } else locals++;
    }
  }
  const chip = (n: number, text: string) => h('span', { class: 'sync-chip' }, h('strong', null, String(n)), ' ', text);
  return windowBox('at a glance', [
    h('div', { class: 'sync-summary' },
      chip(details.length, plural(details.length, 'project')),
      chip(locals, plural(locals, 'local line')),
      chip(copies, plural(copies, 'copy', 'copies') + ' from peers'),
      chip(pulls, 'ready to pull'), chip(pushes, 'ready to push'), chip(merges, 'to merge')),
  ]);
}

function storeWindow(nodes: NodesOverview) {
  const n: Partial<NodesOverview['node']> = nodes.node || {};
  return windowBox('this node', [
    h('dl', { class: 'sync-kv' },
      h('dt', null, 'name'), h('dd', null, n.name || '—'),
      h('dt', null, 'fingerprint'), h('dd', null, h('code', null, n.fingerprint || '—')),
      h('dt', null, 'store'), h('dd', null, h('code', null, n.data_dir || 'set by --data-dir on the server')),
      h('dt', null, 'where copies live'), h('dd', null, 'as lines named line@node inside the project, in the store above. Your own lines are never overwritten by a pull.')),
  ]);
}

function projectWindow(p: ProjectDetails, heads: Heads, refresh: Refresh) {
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
        s?.author || '—',
        s ? fmtDate(s.timestamp) : '—',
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
  return out.length ? h('span', { class: 'sync-actions' }, ...out) : h('span', { class: 'muted' }, '—');
}

function peersWindow(nodes: NodesOverview, refresh: Refresh) {
  if (!nodes.peers?.length) {
    return windowBox('linked nodes', [h('p', { class: 'muted' }, 'no node is linked. ', h('a', { href: '#/sync/nodes' }, 'pair one under nodes'), '.')]);
  }
  return windowBox('linked nodes', nodes.peers.map((p) => h('div', { class: 'sync-peer' },
    h('h3', null, p.name),
    h('dl', { class: 'sync-kv' },
      h('dt', null, 'address'), h('dd', null, p.url || '—'),
      h('dt', null, 'fingerprint'), h('dd', null, h('code', null, p.fingerprint || '—'))),
    p.activity?.length
      ? table(['project', 'last', 'when'], p.activity.map((a) => [a.project, a.kind, `${fmtDate(a.at)} (${ago(a.at)})`]))
      : h('p', { class: 'muted' }, 'nothing fetched or pushed yet.'))));
}

// Reference, not content: closed until asked for.
function legendPane() {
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
