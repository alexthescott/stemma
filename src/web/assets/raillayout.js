import { simplifyHistory } from './graphlayout.js';
export const RECENT_LINES = 2;
export const divergedFrom = (l, current) => !!l.remote && l.remote.local === current && l.remote.state === 'diverged';
export function lineOwners(versions, lines, current) {
    const byId = new Map(versions.map((v) => [v.id, v]));
    const time = (l) => (l.head && byId.get(l.head)?.timestamp) || 0;
    const order = lines.filter((l) => l.head && byId.has(l.head))
        .sort((a, b) => (a.name === current ? -1 : b.name === current ? 1 : time(b) - time(a)));
    const owner = new Map();
    for (const l of order) {
        let id = l.head;
        while (id && byId.has(id) && !owner.has(id)) {
            owner.set(id, l.name);
            id = byId.get(id).parents[0];
        }
    }
    return owner;
}
export function shownLines(versions, lines, current, recent = RECENT_LINES) {
    const byId = new Map(versions.map((v) => [v.id, v]));
    const shown = new Set([current]);
    for (const l of lines)
        if (divergedFrom(l, current))
            shown.add(l.name);
    const others = lines
        .filter((l) => !shown.has(l.name) && l.head && byId.has(l.head))
        .sort((a, b) => byId.get(b.head).timestamp - byId.get(a.head).timestamp);
    for (const l of others.slice(0, recent))
        shown.add(l.name);
    return shown;
}
export function foldRail(versions, owner, shown, lines) {
    const byId = new Map(versions.map((v) => [v.id, v]));
    const keep = new Set(versions.filter((v) => shown.has(owner.get(v.id) || '')).map((v) => v.id));
    const stubs = new Map();
    const folded = [];
    const time = (l) => (l.head && byId.get(l.head)?.timestamp) || 0;
    for (const l of [...lines].sort((a, b) => time(b) - time(a))) {
        if (shown.has(l.name) || !l.head || !byId.has(l.head))
            continue;
        folded.push(l.name);
        let id = l.head;
        while (id && byId.has(id) && owner.get(id) === l.name)
            id = byId.get(id).parents[0];
        while (id && byId.has(id) && !keep.has(id))
            id = byId.get(id).parents[0];
        if (id && keep.has(id)) {
            if (!stubs.has(id))
                stubs.set(id, []);
            stubs.get(id).push(l.name);
        }
    }
    return { versions: simplifyHistory(versions, keep), stubs, folded };
}
