const byName = (a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });
/** "3" or "3/12" (and "1/2" for discs) -> 3. Anything else -> null. */
export function parseNumber(tag) {
    const m = /^\s*(\d{1,4})\s*(?:\/\s*\d+)?\s*$/.exec(String(tag ?? ''));
    return m ? Number(m[1]) : null;
}
/** Tagged tracks first by (disc, track), then untagged ones by name; name breaks ties. */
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
/** Identity of a track in the player. Two files with the same bytes (a copy, a bounce kept twice) are
 *  still two tracks, so the content hash alone is not enough: the file's path in the version goes with it. */
export const trackKey = (fileHash, path) => `${fileHash}\u0000${path}`;
/** null at either end. */
export function neighbour(queue, key, step) {
    const i = queue.findIndex((q) => q.key === key);
    if (i < 0)
        return null;
    return queue[i + step] || null;
}
