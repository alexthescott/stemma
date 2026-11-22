// What the narrow history rail draws. Pure functions, no DOM, so they are tested with Node.
//
// The rail is a glance at the whole project, not every line at once: it draws the line being
// viewed, any copy of it that has diverged (that needs a decision), and the two lines touched most
// recently. Every other line is folded: its versions are left out and a marker is left on the
// version it branched from. The full graph, every line, is the wide history view.

import { simplifyHistory } from './graphlayout.js';
import type { GraphVersion } from './graphlayout.js';

export interface RailVersion extends GraphVersion { timestamp: number }
export interface RailLine {
  name: string;
  head?: string | null;
  remote?: { local?: string | null; state: string } | null;
}

/** How many lines besides the one being viewed (and its diverged copies) stay drawn. */
export const RECENT_LINES = 2;

/** A copy of `current` from another node that has versions `current` lacks, and the reverse. */
export const divergedFrom = (l: RailLine, current: string) => !!l.remote && l.remote.local === current && l.remote.state === 'diverged';

/**
 * Which line each version belongs to: each line claims its head and the first parents below it,
 * until it reaches a version another line already claimed. The line being viewed claims first,
 * then lines by newest head, so a shared ancestor belongs to the line you are looking at.
 * A version no line reaches this way (only through a merge) belongs to none.
 */
export function lineOwners(versions: RailVersion[], lines: RailLine[], current: string) {
  const byId = new Map(versions.map((v) => [v.id, v]));
  const time = (l: RailLine) => (l.head && byId.get(l.head)?.timestamp) || 0;
  const order = lines.filter((l) => l.head && byId.has(l.head))
    .sort((a, b) => (a.name === current ? -1 : b.name === current ? 1 : time(b) - time(a)));
  const owner = new Map<string, string>();
  for (const l of order) {
    let id: string | undefined = l.head!;
    while (id && byId.has(id) && !owner.has(id)) {
      owner.set(id, l.name);
      id = byId.get(id)!.parents[0];
    }
  }
  return owner;
}

/** The lines the rail draws: the current one, its diverged copies, and the most recently touched. */
export function shownLines(versions: RailVersion[], lines: RailLine[], current: string, recent = RECENT_LINES) {
  const byId = new Map(versions.map((v) => [v.id, v]));
  const shown = new Set([current]);
  for (const l of lines) if (divergedFrom(l, current)) shown.add(l.name);
  const others = lines
    .filter((l) => !shown.has(l.name) && l.head && byId.has(l.head))
    .sort((a, b) => byId.get(b.head!)!.timestamp - byId.get(a.head!)!.timestamp);
  for (const l of others.slice(0, recent)) shown.add(l.name);
  return shown;
}

export interface FoldedRail<T> {
  /** The versions drawn, newest first, parents rewired past the ones left out. */
  versions: T[];
  /** version id -> the folded lines that branch off at it. */
  stubs: Map<string, string[]>;
  /** Every line that is folded, newest head first. */
  folded: string[];
}

/** Leaves out the versions of lines not in `shown`, and marks where each folded line branched off. */
export function foldRail<T extends RailVersion>(versions: T[], owner: Map<string, string>, shown: Set<string>, lines: RailLine[]): FoldedRail<T> {
  const byId = new Map(versions.map((v) => [v.id, v]));
  const keep = new Set(versions.filter((v) => shown.has(owner.get(v.id) || '')).map((v) => v.id));
  const stubs = new Map<string, string[]>();
  const folded: string[] = [];
  const time = (l: RailLine) => (l.head && byId.get(l.head)?.timestamp) || 0;
  for (const l of [...lines].sort((a, b) => time(b) - time(a))) {
    if (shown.has(l.name) || !l.head || !byId.has(l.head)) continue;
    folded.push(l.name);
    // Down the line's own versions to the first one it does not own: that is where it branched off.
    let id: string | undefined = l.head;
    while (id && byId.has(id) && owner.get(id) === l.name) id = byId.get(id)!.parents[0];
    // A line that branched off another folded line hangs its marker on the nearest drawn version.
    while (id && byId.has(id) && !keep.has(id)) id = byId.get(id)!.parents[0];
    if (id && keep.has(id)) {
      if (!stubs.has(id)) stubs.set(id, []);
      stubs.get(id)!.push(l.name);
    }
  }
  return { versions: simplifyHistory(versions, keep), stubs, folded };
}
