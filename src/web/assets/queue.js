import { byName } from './dom.js';
export function parseNumber(tag) {
    const m = /^\s*(\d{1,4})\s*(?:\/\s*\d+)?\s*$/.exec(String(tag ?? ''));
    return m ? Number(m[1]) : null;
}
export function orderQueue(items, tags = new Map()) {
    const keyed = items.map((it) => {
        const t = tags.get(it.path) || {};
        const track = parseNumber(t.track);
        return { it, track, disc: parseNumber(t.disc) ?? 1 };
    });
    keyed.sort((a, b) => {
        if ((a.track === null) !== (b.track === null))
            return a.track === null ? 1 : -1;
        if (a.track !== null && (a.disc - b.disc || a.track - b.track))
            return a.disc - b.disc || a.track - b.track;
        return byName(a.it.path, b.it.path);
    });
    return keyed.map((k) => k.it);
}
export const trackKey = (fileHash, path) => `${fileHash}\u0000${path}`;
export function neighbour(queue, key, step) {
    const i = queue.findIndex((q) => q.key === key);
    if (i < 0)
        return null;
    return queue[i + step] || null;
}
