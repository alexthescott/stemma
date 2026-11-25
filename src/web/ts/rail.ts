// The narrow history rail beside the files: the project's versions as a graph to glance at.
// Hovering (or focusing) a version shows a card with what it is; clicking opens the full
// history with that version picked. Which lines are drawn is decided in raillayout.js.
// On a phone the rail sits under the files at full width, and with no hover each row says
// what it is beside the graph, in rows tall enough to tap.
// All text goes through textContent.
import { h, fmtDate, shortId } from './dom.js';
import { get, urls } from './api.js';
import { layoutGraph, edgePath } from './graphlayout.js';
import { lineOwners, shownLines, foldRail, divergedFrom } from './raillayout.js';
import { icon } from './icons.js';
import type { Project, ProjectLog, Snapshot } from './model.js';

export interface RailOptions {
  project: string;
  detail: Project;
  line: string;
  currentSnap?: string;
  /** Open the full history, with `snap` picked if a version was clicked. */
  onOpen(snap?: string): void;
}

const COL_W = 14;
const ROW_H = 30;
const ROW_H_PHONE = 44; // a touch target
/** Matches the stylesheet's phone layout (style.css, "phones"). */
const PHONE = '(max-width: 900px)';
const GUTTER = 16; // room for the markers of folded lines
const PAD = 10;
const MIN_W = 72;
const MAX_ROWS = 40; // older versions are in the full history
const NS = 'http://www.w3.org/2000/svg';

function svg(tag: string, attrs: Record<string, string | number>) {
  const el = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  return el;
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? '' : 's'}`;

export function historyRail(o: RailOptions) {
  const body = h('div', { class: 'rail-body' }, h('p', { class: 'muted rail-wait' }, '…'));
  const el = h('section', { class: 'win history-rail', 'aria-label': 'History' },
    h('button', { type: 'button', class: 'button icon-only rail-open', 'aria-label': 'Open the full history, every line', title: 'full history', onclick: () => o.onOpen() }, icon('widen')),
    body);
  const phone = matchMedia(PHONE);
  let snapshots: Snapshot[] | null = null;
  const draw = () => {
    // Redrawn when the width crosses the phone layout (rows change height); stop once the rail is gone.
    if (!el.isConnected && snapshots) { phone.removeEventListener('change', draw); return; }
    if (snapshots) body.replaceChildren(...drawRail(snapshots, o, el, phone.matches ? ROW_H_PHONE : ROW_H));
  };
  phone.addEventListener('change', draw);
  get<ProjectLog>(urls.log(o.project, o.line, true)).then(
    (log) => { snapshots = log.snapshots; draw(); },
    () => body.replaceChildren(h('p', { class: 'error rail-wait' }, 'could not load')));
  return el;
}

function drawRail(all: Snapshot[], o: RailOptions, frame: HTMLElement, ROW_H: number) {
  if (!all.length) return [h('p', { class: 'muted rail-wait' }, 'no versions yet')];
  const lines = o.detail.lines;
  const owner = lineOwners(all, lines, o.line);
  const rail = foldRail(all, owner, shownLines(all, lines, o.line), lines);
  const versions = rail.versions.slice(0, MAX_ROWS);
  const g = layoutGraph(versions);
  const left = PAD + (rail.folded.length ? GUTTER : 0);
  const width = Math.max(MIN_W, left + g.lanes * COL_W + PAD);
  // The rail's width beside the files; on a phone, where each row's text starts.
  frame.style.setProperty('--rail-w', `${width}px`);
  frame.style.setProperty('--rail-row-h', `${ROW_H}px`);
  const x = (c: number) => left + COL_W / 2 + c * COL_W;
  const y = (r: number) => r * ROW_H + ROW_H / 2;

  const byId = new Map(all.map((s) => [s.id, s]));
  const headOf = new Map<string, string[]>();
  for (const l of lines) if (l.head) headOf.set(l.head, [...(headOf.get(l.head) || []), l.name]);
  const diverged = new Set(lines.filter((l) => divergedFrom(l, o.line)).map((l) => l.name));
  const count = new Map<string, number>();
  for (const name of owner.values()) count.set(name, (count.get(name) || 0) + 1);
  const latest = (name: string) => {
    const head = lines.find((l) => l.name === name)?.head;
    const s = head && byId.get(head);
    return s ? fmtDate(s.timestamp) : '';
  };
  const tone = (id: string) => {
    const l = owner.get(id) || '';
    return l === o.line ? ' cur' : diverged.has(l) ? ' div' : '';
  };

  const canvas = svg('svg', { class: 'rail-canvas', width, height: versions.length * ROW_H, 'aria-hidden': 'true' });
  for (const e of g.edges) {
    canvas.append(svg('path', { d: edgePath(e, { colW: COL_W, rowH: ROW_H, pad: left + COL_W / 2 }), class: `r-edge${tone(versions[e.from].id)}`, fill: 'none' }));
  }
  versions.forEach((s, i) => {
    const cx = x(g.rows[i].col), cy = y(i);
    const stub = rail.stubs.get(s.id);
    if (stub) {
      canvas.append(svg('rect', { x: PAD - 2, y: cy - 4, width: 8, height: 8, class: 'r-stub' }));
      canvas.append(svg('path', { d: `M${PAD + 6} ${cy}H${cx - 5}`, class: 'r-stub-tick', fill: 'none' }));
    }
    const isHead = headOf.has(s.id);
    const cls = `r-dot${tone(s.id)}${isHead ? ' head' : ''}${s.id === o.currentSnap ? ' viewing' : ''}`;
    canvas.append(isHead && diverged.has(owner.get(s.id) || '')
      ? svg('path', { d: `M${cx} ${cy - 6}L${cx + 6} ${cy}L${cx} ${cy + 6}L${cx - 6} ${cy}Z`, class: `${cls} diamond` })
      : svg('rect', { x: cx - 5, y: cy - 5, width: 10, height: 10, class: cls }));
  });

  const rows = versions.map((s) => {
    const own = owner.get(s.id) || '';
    const heads = headOf.get(s.id) || [];
    const stub = rail.stubs.get(s.id) || [];
    const when = fmtDate(s.timestamp);
    const msg = s.message || '(no message)';
    const branchText = stub.map((l) => `${l} (${plural(count.get(l) || 0, 'version')} · ${latest(l)})`).join(', ');
    return h('li', { class: 'rail-item' },
      h('button', {
        type: 'button', class: 'rail-row', 'data-snap': s.id,
        'aria-label': `${own ? `${own}: ` : ''}${msg}, ${s.author}, ${when}${stub.length ? `; ${stub.join(', ')} branch here` : ''}`,
        onclick: () => o.onOpen(s.id),
      },
      // Shown on a phone only (no hover there for the card).
      h('span', { class: 'rail-line', 'aria-hidden': 'true' },
        h('span', { class: 'rail-line-msg' }, msg),
        h('span', { class: 'rail-line-meta muted' },
          own && own !== o.line && h('span', { class: `badge${diverged.has(own) ? ' warn' : ''}` }, own),
          when))),
      h('div', { class: 'rail-tip', 'aria-hidden': 'true' },
        h('p', { class: 'rail-tip-top' },
          (heads.length ? heads : own ? [own] : []).map((l) => h('span', { class: `badge${l === o.line ? ' line' : diverged.has(l) ? ' warn' : ''}` }, l)),
          h('span', { class: 'muted' }, when)),
        h('p', { class: 'rail-tip-msg' }, msg),
        h('p', { class: 'muted' }, `${s.author} · ${shortId(s.id)}`),
        heads.some((l) => diverged.has(l)) && h('p', { class: 'sig-text rail-tip-note' }, `has versions ${o.line} doesn’t, and the other way round. merge them, or keep both as lines.`),
        stub.length > 0 && h('p', { class: 'muted rail-tip-branch' }, `⑂ branching here: ${branchText}`)));
  });

  const older = rail.versions.length - versions.length;
  return ([
    h('div', { class: 'rail-graph' }, canvas, h('ol', { class: 'rail-rows', 'aria-label': `${plural(all.length, 'version')}, newest first${rail.folded.length ? `; ${plural(rail.folded.length, 'quieter line')} folded` : ''}` }, rows)),
    older > 0 && h('button', { type: 'button', class: 'button small rail-more', onclick: () => o.onOpen() }, `+${older}`),
    rail.folded.length > 0 && h('button', {
      type: 'button', class: 'button small rail-more', title: `folded: ${rail.folded.join(', ')}`,
      'aria-label': `Show every line (${plural(rail.folded.length, 'more line')})`, onclick: () => o.onOpen(),
    }, `+${rail.folded.length} ⑂`),
    h('span', { class: 'rail-label muted', 'aria-hidden': 'true' }, `history · ${all.length}`),
  ] as (Node | false)[]).filter((n): n is Node => !!n);
}
