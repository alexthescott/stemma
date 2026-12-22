export function layoutGraph(versions) {
    const index = new Map(versions.map((v, i) => [v.id, i]));
    const waiting = [];
    const rows = [];
    const edges = [];
    let width = 0;
    const freeLane = () => {
        let c = waiting.indexOf(null);
        if (c === -1) {
            c = waiting.length;
            waiting.push(null);
        }
        return c;
    };
    const laneOf = (id) => waiting.indexOf(id);
    versions.forEach((v, row) => {
        const arriving = [];
        waiting.forEach((id, c) => { if (id === v.id)
            arriving.push(c); });
        const col = arriving.length ? arriving[0] : freeLane();
        for (const c of arriving)
            waiting[c] = null;
        rows.push({ id: v.id, col });
        width = Math.max(width, col + 1);
        v.parents.forEach((pid, k) => {
            let lane = laneOf(pid);
            if (lane === -1) {
                lane = k === 0 && waiting[col] === null ? col : freeLane();
                waiting[lane] = pid;
            }
            width = Math.max(width, lane + 1);
            edges.push({ from: row, to: index.has(pid) ? index.get(pid) : null, fromCol: col, lane, toCol: null });
        });
    });
    for (const e of edges)
        e.toCol = e.to === null ? e.lane : rows[e.to].col;
    return { rows, edges, lanes: Math.max(width, 1) };
}
export function edgePath(e, { colW, rowH, pad = colW / 2 }) {
    const x = (c) => pad + c * colW;
    const y = (r) => rowH * r + rowH / 2;
    const x0 = x(e.fromCol), y0 = y(e.from);
    const xl = x(e.lane);
    if (e.to === null)
        return `M${x0} ${y0}${xl === x0 ? '' : ` L${xl} ${y0 + rowH / 2}`} L${xl} ${rowH * (e.from + 1) + rowH / 2}`;
    const x1 = x(e.toCol), y1 = y(e.to);
    const yBend = y0 + rowH / 2;
    const yJoin = y1 - rowH / 2;
    const bend = (xa, ya, xb, yb) => `C${xa} ${(ya + yb) / 2} ${xb} ${(ya + yb) / 2} ${xb} ${yb}`;
    let d = `M${x0} ${y0}`;
    d += xl === x0 ? ` L${xl} ${yBend}` : ` ${bend(x0, y0, xl, yBend)}`;
    if (e.to > e.from + 1)
        d += ` L${xl} ${Math.max(yJoin, yBend)}`;
    d += xl === x1 ? ` L${x1} ${y1}` : ` ${bend(xl, Math.max(yJoin, yBend), x1, y1)}`;
    return d;
}
export function simplifyHistory(versions, keep) {
    const known = new Set(versions.map((v) => v.id));
    const nearest = new Map();
    const through = (parents) => {
        const out = [];
        for (const p of parents) {
            for (const id of known.has(p) ? nearest.get(p) || [] : [p])
                if (!out.includes(id))
                    out.push(id);
        }
        return out;
    };
    for (let i = versions.length - 1; i >= 0; i--) {
        const v = versions[i];
        nearest.set(v.id, keep.has(v.id) ? [v.id] : through(v.parents));
    }
    return versions.filter((v) => keep.has(v.id)).map((v) => ({ ...v, parents: through(v.parents) }));
}
