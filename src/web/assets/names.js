// Windows-safe names (mirrors src/ingest/path.rs `windows_problem`). Pure functions, no DOM,
// so they can be tested with `node --test`. The server enforces the same rules; this lets the
// upload dialog offer "rename" or "skip" up front instead of just refusing.
const RESERVED = new Set(['CON', 'PRN', 'AUX', 'NUL',
    ...Array.from({ length: 9 }, (_, i) => `COM${i + 1}`),
    ...Array.from({ length: 9 }, (_, i) => `LPT${i + 1}`)]);
const BAD_CHAR = /[<>:"|?*\\\u0000-\u001f]/;
/** Why one path component can't exist on Windows, or null. */
export function windowsProblem(component) {
    const m = BAD_CHAR.exec(component);
    if (m)
        return `contains the character ${JSON.stringify(m[0])}`;
    if (/[. ]$/.test(component))
        return 'ends with a dot or space';
    const stem = component.split('.')[0];
    if (RESERVED.has(stem.toUpperCase()))
        return `${JSON.stringify(stem)} is a reserved device name`;
    return null;
}
/** A valid replacement for a bad component: bad characters become "_", trailing dots/spaces go. */
export function fixComponent(component) {
    let c = component.replace(/[<>:"|?*\\\u0000-\u001f]/g, '_').replace(/[. ]+$/, '');
    if (!c)
        c = '_';
    if (RESERVED.has(c.split('.')[0].toUpperCase()))
        c = `_${c}`;
    return c;
}
/**
 * Files the server skips as junk before it ever looks at names (default ignore list,
 * src/ingest/ignore.rs). They must be left alone here: renaming "Icon\r" to "Icon_"
 * would stop the server recognising it and junk would get uploaded.
 */
export function isJunk(path) {
    const parts = path.split('/');
    const last = parts.length - 1;
    return parts.some((c, i) => c === '__MACOSX' || c === '.stemma' || c === '.DS_Store' || c === 'Thumbs.db'
        || c === 'desktop.ini' || c === 'Icon\r' || c.startsWith('._') || c.endsWith('.tmp')
        || (i !== last && c === 'Backup'));
}
/**
 * Finds items with Windows-invalid names. Returns
 *  - bad:     the affected items
 *  - renames: [{from, to, files}] one per bad folder/file name (full path prefix), for display
 *  - fixed:   Map(original path -> safe path), collision-free (case-insensitively)
 */
export function planNames(items) {
    const bad = [];
    const fixed = new Map();
    const renames = new Map();
    for (const item of items) {
        const parts = item.path.normalize('NFC').split('/');
        if (isJunk(item.path) || !parts.some((p) => windowsProblem(p)))
            continue;
        bad.push(item);
        const out = [];
        parts.forEach((p, i) => {
            const next = windowsProblem(p) ? fixComponent(p) : p;
            out.push(next);
            if (next !== p) {
                const from = parts.slice(0, i + 1).join('/');
                const r = renames.get(from) || { from, to: out.join('/'), files: 0 };
                r.files++;
                renames.set(from, r);
            }
        });
        fixed.set(item.path, out.join('/'));
    }
    // Never let a rename land on a name that is (or becomes) taken.
    const taken = new Set(items.filter((i) => !fixed.has(i.path)).map((i) => i.path.normalize('NFC').toLowerCase()));
    for (const [orig, safe] of fixed) {
        let candidate = safe;
        for (let n = 2; taken.has(candidate.toLowerCase()); n++) {
            const dot = safe.lastIndexOf('.');
            const slash = safe.lastIndexOf('/');
            candidate = dot > slash + 1 ? `${safe.slice(0, dot)} (${n})${safe.slice(dot)}` : `${safe} (${n})`;
        }
        taken.add(candidate.toLowerCase());
        fixed.set(orig, candidate);
    }
    return { bad, renames: [...renames.values()], fixed };
}
