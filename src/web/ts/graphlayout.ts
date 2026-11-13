// Lane layout for the version graph. Pure functions, no DOM, so they are tested with Node.
//
// Input: versions newest first, children always before their parents (the server guarantees it):
//   [{ id, parents: [id, ...] }, ...]
// Output: { rows, edges, lanes }
//   rows[i]  = { id, col }                      where the dot of version i sits
//   edges[]  = { from: row, to: row | null, fromCol, lane, toCol }
//              from a child's dot, out along `lane`, to the parent's dot (to = null: the parent is
//              not in the list, so the line simply runs off the bottom)
//   lanes    = number of columns used
//
// A lane is a column waiting for one particular version. Each version takes the lane that was
// waiting for it (the leftmost, if several were), and hands that lane to its first parent; further
// parents (merges) get their own lanes, or join one already waiting for them.

export interface GraphVersion { id: string; parents: string[] }
export interface GraphRow { id: string; col: number }
export interface GraphEdge { from: number; to: number | null; fromCol: number; lane: number; toCol: number }

export function layoutGraph(versions: GraphVersion[]) {
  const index = new Map(versions.map((v, i) => [v.id, i]));
  const waiting: (string | null)[] = []; // waiting[col] = id the lane is heading for, or null when free
  const rows: GraphRow[] = [];
  const edges: GraphEdge[] = [];
  let width = 0;

  const freeLane = () => {
    let c = waiting.indexOf(null);
    if (c === -1) { c = waiting.length; waiting.push(null); }
    return c;
  };
  const laneOf = (id: string) => waiting.indexOf(id);

  versions.forEach((v, row) => {
    // Lanes already heading here; the leftmost becomes this version's column.
    const arriving: number[] = [];
    waiting.forEach((id, c) => { if (id === v.id) arriving.push(c); });
    const col = arriving.length ? arriving[0] : freeLane();
    for (const c of arriving) waiting[c] = null; // every arriving lane ends at this dot
    rows.push({ id: v.id, col });
    width = Math.max(width, col + 1);

    v.parents.forEach((pid, k) => {
      let lane = laneOf(pid);
      if (lane === -1) {
        // First parent continues in this column; others open a new one.
        lane = k === 0 && waiting[col] === null ? col : freeLane();
        waiting[lane] = pid;
      }
      width = Math.max(width, lane + 1);
      edges.push({ from: row, to: index.has(pid) ? index.get(pid)! : null, fromCol: col, lane, toCol: null! });
    });
  });

  // An edge ends in the parent's column, which is only known once the parent has been placed.
  for (const e of edges) e.toCol = e.to === null ? e.lane : rows[e.to].col;
  return { rows, edges, lanes: Math.max(width, 1) };
}

/** SVG path for one edge: leave the dot, glide to its lane, run down, glide into the parent. */
export function edgePath(e: GraphEdge, { colW, rowH, pad = colW / 2 }: { colW: number; rowH: number; pad?: number }) {
  const x = (c: number) => pad + c * colW;
  const y = (r: number) => rowH * r + rowH / 2;
  const x0 = x(e.fromCol), y0 = y(e.from);
  const xl = x(e.lane);
  if (e.to === null) return `M${x0} ${y0}${xl === x0 ? '' : ` L${xl} ${y0 + rowH / 2}`} L${xl} ${rowH * (e.from + 1) + rowH / 2}`;
  const x1 = x(e.toCol), y1 = y(e.to);
  const yBend = y0 + rowH / 2; // just below the child
  const yJoin = y1 - rowH / 2; // just above the parent
  const bend = (xa: number, ya: number, xb: number, yb: number) => `C${xa} ${(ya + yb) / 2} ${xb} ${(ya + yb) / 2} ${xb} ${yb}`;
  let d = `M${x0} ${y0}`;
  d += xl === x0 ? ` L${xl} ${yBend}` : ` ${bend(x0, y0, xl, yBend)}`;
  if (e.to > e.from + 1) d += ` L${xl} ${Math.max(yJoin, yBend)}`;
  d += xl === x1 ? ` L${x1} ${y1}` : ` ${bend(xl, Math.max(yJoin, yBend), x1, y1)}`;
  return d;
}

/**
 * Only the versions in `keep`, with each parent replaced by its nearest kept ancestors, so the
 * graph of a folder or file still joins up where the versions in between are left out (like
 * `git log -- <path>`). A parent missing from `versions` is passed through: history goes on
 * beyond what was loaded. Order is kept: newest first, children before parents.
 */
export function simplifyHistory<T extends GraphVersion>(versions: T[], keep: Set<string>): T[] {
  const known = new Set(versions.map((v) => v.id));
  const nearest = new Map<string, string[]>(); // id -> the kept versions it stands for
  const through = (parents: string[]) => {
    const out: string[] = [];
    for (const p of parents) {
      for (const id of known.has(p) ? nearest.get(p) || [] : [p]) if (!out.includes(id)) out.push(id);
    }
    return out;
  };
  // Parents come after their children, so walking from the end meets every parent first.
  for (let i = versions.length - 1; i >= 0; i--) {
    const v = versions[i];
    nearest.set(v.id, keep.has(v.id) ? [v.id] : through(v.parents));
  }
  return versions.filter((v) => keep.has(v.id)).map((v) => ({ ...v, parents: through(v.parents) }));
}
