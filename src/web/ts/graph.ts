// The version graph: every line of a project drawn together, so forks and merges are visible.
// Layout is in graphlayout.js; this only draws it. All text goes through textContent.
import { h, fmtDate } from './dom.js';
import { get, urls } from './api.js';
import { layoutGraph, edgePath, simplifyHistory } from './graphlayout.js';
import type { ProjectLog, Snapshot } from './model.js';
import type { PageTarget } from './project.js';

interface GraphDrawOptions { headsAt: Map<string, string[]>; currentSnap?: string; snapParam: string; go(next: PageTarget): void; pick?: string }
interface GraphPanelOptions extends GraphDrawOptions {
  project: string;
  line: string;
  /** A folder or file: only the versions that changed it, still joined up as a graph. */
  path?: string;
}

const COL_W = 16;
const ROW_H = 58;
const NS = 'http://www.w3.org/2000/svg';

function svg(tag: string, attrs: Record<string, string | number>) {
  const el = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v as string);
  return el;
}

/** Fetches the whole graph and draws it. Returns the element immediately; it fills in when ready. */
export function graphPanel({ project, line, path, headsAt, currentSnap, snapParam, go, pick }: GraphPanelOptions) {
  const box = h('div', { class: 'graph' }, h('p', { class: 'muted' }, 'loading the graph…'));
  Promise.all([
    get<ProjectLog>(urls.log(project, line, true)),
    path ? get<ProjectLog>(urls.log(project, line, true, path)) : null,
  ]).then(([all, touching]) => {
    const snapshots = touching ? simplifyHistory(all.snapshots, new Set(touching.snapshots.map((s) => s.id))) : all.snapshots;
    if (touching && !snapshots.length) { box.replaceChildren(h('p', { class: 'muted' }, 'no version changed this.')); return; }
    box.replaceChildren(...drawGraph(snapshots, { headsAt, currentSnap, snapParam, go, pick }));
    // A version picked on the rail: bring it into view and to the keyboard.
    const picked = box.querySelector<HTMLElement>('.graph-row.picked');
    picked?.scrollIntoView({ block: 'nearest' });
    picked?.focus({ preventScroll: true });
  }, () => {
    box.replaceChildren(h('p', { class: 'error' }, 'could not load the graph.'));
  });
  return box;
}

export function drawGraph(snapshots: Snapshot[], { headsAt, currentSnap, snapParam, go, pick }: GraphDrawOptions) {
  if (!snapshots.length) return [h('p', { class: 'muted' }, 'nothing here yet.')];
  const g = layoutGraph(snapshots);
  const width = g.lanes * COL_W + COL_W / 2;
  const height = snapshots.length * ROW_H;
  const cls = (lane: number) => `g-lane-${lane % 6}`;
  const x = (c: number) => COL_W / 2 + c * COL_W;

  const canvas = svg('svg', {
    class: 'graph-canvas', width, height, viewBox: `0 0 ${width} ${height}`, 'aria-hidden': 'true',
  });
  // Edges first so dots sit on top of them.
  for (const e of g.edges) {
    canvas.append(svg('path', {
      d: edgePath(e, { colW: COL_W, rowH: ROW_H }),
      class: `g-edge ${cls(e.lane)}`,
      fill: 'none',
    }));
  }
  snapshots.forEach((s, i) => {
    const col = g.rows[i].col;
    const isCurrent = s.id === currentSnap;
    canvas.append(svg('circle', {
      cx: x(col), cy: i * ROW_H + ROW_H / 2, r: s.parents.length > 1 ? 6 : 5,
      class: `g-dot ${cls(col)}${isCurrent ? ' current' : ''}${s.parents.length > 1 ? ' merge' : ''}`,
    }));
  });

  const rows = snapshots.map((s) => {
    const lines = headsAt.get(s.id) || [];
    const isCurrent = s.id === currentSnap;
    return h('li', { style: { height: `${ROW_H}px` } },
      h('button', {
        type: 'button',
        class: `graph-row${isCurrent ? ' current' : ''}${s.id === pick ? ' picked' : ''}`,
        'data-snap': s.id,
        title: `${s.message || '(no message)'}\n${s.author} \u00b7 ${fmtDate(s.timestamp)} \u00b7 ${s.id.slice(0, 12)}`,
        'aria-current': isCurrent && snapParam ? 'true' : null,
        onclick: () => go({ snap: s.id }),
      },
        h('span', { class: 'graph-msg' }, s.message || '(no message)'),
        h('span', { class: 'muted graph-meta' },
          lines.map((l) => h('span', { class: 'badge line' }, l)),
          s.parents.length > 1 && h('span', { class: 'badge' }, 'merge'),
          `${s.author} \u00b7 ${new Date(s.timestamp * 1000).toLocaleDateString(undefined, { dateStyle: 'medium' })}`)));
  });

  const list = h('ol', { class: 'graph-list', style: { paddingLeft: `${width + 6}px` } }, rows);
  return [h('div', { class: 'graph-wrap' }, canvas, list)];
}
