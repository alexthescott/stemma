import { h, fmtDate, shortId, windowBox } from './dom.js';
import { graphPanel } from './graph.js';
import { historyRail } from './rail.js';
import { icon } from './icons.js';
import { baseName } from './editmodel.js';
import { uiPref, saveUiPref } from './prefs.js';
import type { Project, ProjectLog, Snapshot, SnapshotSignature, VersionTree } from './model.js';
import { byline } from './avatar.js';

import { forkDialog } from './projectdialogs.js';
import type { Go, HeadsAt } from './projecttypes.js';

export interface HistoryOptions {
  name: string;
  line: string;
  log: ProjectLog;
  headsAt: HeadsAt;
  currentSnap?: string;
  snapParam: string;
  go: Go;
  canEdit: boolean;
  onMirror: boolean;
  /** The folder browsed or file open, with the versions that changed it. */
  scope?: { path: string; isDir: boolean; log: ProjectLog } | null;
  /** A version picked on the rail: shown in the graph of every line, scrolled to. */
  pick?: string;
  /** Goes back to the narrow rail. */
  close?: HTMLElement;
}

export function historyColumn(detail: Project, c: HistoryOptions) {
  const col = h('div', { class: 'history-col' });
  const show = (wide: boolean, pick?: string, remember = true) => {
    if (remember) saveUiPref('historyRail', wide ? 'wide' : 'narrow');
    col.classList.toggle('wide', wide);
    if (!wide) {
      col.replaceChildren(historyRail({ project: c.name, detail, line: c.line, currentSnap: c.currentSnap, onOpen: (snap) => show(true, snap) }));
      return;
    }
    const close = h('button', { type: 'button', class: 'button small rail-close', 'aria-label': 'Back to the narrow graph', title: 'narrow', onclick: () => {
      show(false);
      col.querySelector<HTMLElement>('.rail-open')?.focus();
    } }, icon('narrow'));
    col.replaceChildren(windowBox(`history \u00b7 ${c.line}`, historyWindow({ ...c, pick, close }), 'history'));
    if (remember) col.querySelector<HTMLElement>('.rail-close')?.focus({ preventScroll: true });
  };
  show(uiPref<'narrow' | 'wide'>('historyRail', 'narrow', ['narrow', 'wide']) === 'wide', undefined, false);
  return col;
}

const AUTO_PREFIX = 'auto: ';

// Own and paired nodes' versions need no warning; an unpaired key is shown plainly; unsigned
// versions are flagged only on copied lines (older local versions are unsigned too).
function sigBadge(sig: SnapshotSignature | null | undefined, onMirror: boolean) {
  if (!sig) return null;
  if (sig.state === 'peer') return h('span', { class: 'badge', title: 'signed by a node you have paired with' }, `signed by ${sig.peer}`);
  if (sig.state === 'unknown_key') return h('span', { class: 'badge warn', title: 'signed by a key you have not paired with' }, `unknown signer ${sig.fingerprint}`);
  if (sig.state === 'unsigned' && onMirror) return h('span', { class: 'badge warn', title: 'nobody vouches for this version' }, 'unsigned');
  return null;
}

/** What the history narrows to: the file open, or the folder being browsed, if `path` is either in `tree`. */
export function historyScope(tree: VersionTree | null, path: string) {
  if (!tree || !path) return null;
  if (tree.entries.some((e) => e.path === path)) return { path, isDir: false };
  const isDir = (tree.dirs || []).includes(path) || tree.entries.some((e) => e.path.startsWith(`${path}/`));
  return isDir ? { path, isDir: true } : null;
}

function historyWindow(c: HistoryOptions) {
  // A version picked on the rail may be on any line: show it in the graph of every version.
  let mode = c.pick ? 'graph' : uiPref<'list' | 'graph'>('historyView', 'list', ['list', 'graph']);
  const body = h('div');
  const buttons: Record<string, HTMLButtonElement> = {};
  const scope = c.scope;
  let scoped = !!scope && !c.pick;
  const scopeRow = () => {
    if (!scope) return [];
    const pick = (only: boolean, label: string) => h('button', {
      type: 'button', class: 'button small', 'aria-pressed': String(scoped === only),
      onclick: () => { scoped = only; show(mode); },
    }, label);
    const what = scope.isDir ? `changes in ${baseName(scope.path)}/` : `changes to ${baseName(scope.path)}`;
    return [h('div', { class: 'view-toggle history-scope', role: 'group', 'aria-label': 'Which versions' },
      pick(true, what), pick(false, 'every version'))];
  };
  const listPanel = () => {
    // "forked here" asks whether a version's parent is on this line, not in the filtered list.
    const onLine = new Set(c.log.snapshots.map((s) => s.id));
    if (!scope || !scoped) return historyPanel(c.name, c.log.snapshots, onLine, c.headsAt, c.currentSnap, c.snapParam, c.go, c.canEdit, c.onMirror);
    if (!scope.log.snapshots.length) {
      return [h('p', { class: 'muted' }, `no version on this line changed this ${scope.isDir ? 'folder' : 'file'}; it came from the version the line was forked from.`)];
    }
    return historyPanel(c.name, scope.log.snapshots, onLine, c.headsAt, c.currentSnap, c.snapParam, c.go, c.canEdit, c.onMirror);
  };
  const show = (m: 'list' | 'graph') => {
    mode = m;
    saveUiPref('historyView', m);
    for (const [k, b] of Object.entries(buttons)) b.setAttribute('aria-pressed', String(k === m));
    body.replaceChildren(...scopeRow(), ...(m === 'graph'
      ? [graphPanel({ project: c.name, line: c.line, path: scope && scoped ? scope.path : undefined, headsAt: c.headsAt, currentSnap: c.currentSnap, snapParam: c.snapParam, go: c.go, pick: c.pick })]
      : listPanel()));
  };
  const tab = (key: 'list' | 'graph', label: string) => (buttons[key] = h('button', { type: 'button', class: 'button small', onclick: () => show(key) }, label));
  const toggle = h('div', { class: 'view-toggle', role: 'group', 'aria-label': 'History view' }, tab('list', 'list'), tab('graph', 'graph'));
  show(mode);
  return [h('div', { class: 'history-top' }, toggle, c.close), body];
}

function historyPanel(name: string, snapshots: Snapshot[], onLine: Set<string>, headsAt: HeadsAt, currentSnap: string | undefined, snapParam: string, go: Go, canEdit: boolean, onMirror: boolean) {
  const list = h('ol', { class: 'history-list' });
  if (!snapshots.length) return [h('p', { class: 'muted' }, 'nothing here yet.')];
  const item = (s: Snapshot) => {
    const lines = headsAt.get(s.id) || [];
    const isCurrent = s.id === currentSnap;
    return h('li', { class: `snap${isCurrent ? ' current' : ''}`, 'data-snap': s.id },
      h('span', { class: 'dot', 'aria-hidden': 'true' }),
      h('div', { class: 'snap-body' },
        h('div', { class: 'snap-msg' }, s.message || '(no message)'),
        h('div', { class: 'muted snap-by' }, byline(s.author, 18), ` \u00b7 ${fmtDate(s.timestamp)} \u00b7 `, h('code', null, shortId(s.id))),
        h('div', { class: 'badges' },
          lines.map((l) => h('span', { class: 'badge line' }, l)),
          sigBadge(s.signature, onMirror),
          s.parents.length > 1 && h('span', { class: 'badge' }, 'merge'),
          s.parents.length === 1 && !onLine.has(s.parents[0]) && h('span', { class: 'badge' }, 'forked here')),
        h('div', { class: 'snap-actions' },
          h('button', { class: 'button small', onclick: () => go({ snap: s.id }) }, isCurrent && snapParam ? 'viewing' : 'browse'),
          canEdit && h('button', { class: 'button small', onclick: () => forkDialog(name, s.id) }, 'fork from this version'))));
  };
  // Fold runs of `stemma watch` versions; a line's head always stays visible.
  const foldable = (s: Snapshot) => (s.message || '').startsWith(AUTO_PREFIX) && !(headsAt.get(s.id) || []).length;
  for (let i = 0; i < snapshots.length;) {
    let j = i;
    while (j < snapshots.length && foldable(snapshots[j])) j++;
    if (j - i >= 2) {
      const run = snapshots.slice(i, j);
      const open = run.some((s) => s.id === currentSnap);
      const inner = h('ol', { class: 'history-list folded' }, run.map(item));
      list.append(h('li', { class: 'snap-fold' },
        h('details', open ? { open: '' } : null,
          h('summary', null, `${run.length} automatic versions`),
          inner)));
      i = j;
    } else {
      list.append(item(snapshots[i]));
      i++;
    }
  }
  return [list];
}
