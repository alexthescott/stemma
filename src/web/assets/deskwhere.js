// Kept on this computer, or only on the node: the mark beside each file and folder of a project
// that a folder on this computer follows (shown only on this computer's own server). A saved file
// is marked by its content; a folder by what is under it. Pending new or edited files have no
// mark, nor do files the folder holds whose content isn't known yet.
import { h } from './dom.js';
const WHERE = {
    here: ['●', 'on this computer'],
    some: ['◐', 'partly on this computer'],
    node: ['○', 'only on the node'],
};
/** The content a saved, unedited file has on the node; `null` for pending new or edited files. */
const savedHash = (f) => (f.content == null && !f.edited && f.origin ? f.file_hash ?? null : null);
/** Where each item directly inside `dir` is, in one pass over every file under it. */
export function whereAll(files, dir, kept) {
    const out = new Map();
    if (!kept)
        return out;
    const prefix = dir ? `${dir}/` : '';
    const dirs = new Map();
    for (const f of files) {
        if (!f.path.startsWith(prefix))
            continue;
        const hash = savedHash(f);
        if (!hash)
            continue;
        const here = kept.hashes.has(hash);
        if (!here && kept.unsure.has(f.origin))
            continue;
        const rest = f.path.slice(prefix.length);
        const cut = rest.indexOf('/');
        if (cut < 0) {
            out.set(f.path, here ? 'here' : 'node');
            continue;
        }
        const d = prefix + rest.slice(0, cut);
        const t = dirs.get(d) ?? { here: 0, node: 0 };
        if (here)
            t.here++;
        else
            t.node++;
        dirs.set(d, t);
    }
    for (const [d, t] of dirs)
        out.set(d, t.node === 0 ? 'here' : t.here === 0 ? 'node' : 'some');
    return out;
}
/** The mark itself: a symbol for the eye and words for a screen reader; empty when unknown. */
export function whereMark(where) {
    const el = h('span', { class: `where${where ? ` is-${where}` : ''}` });
    if (where)
        el.append(h('span', { 'aria-hidden': 'true', title: WHERE[where][1] }, WHERE[where][0]), h('span', { class: 'sr-only' }, ` (${WHERE[where][1]})`));
    return el;
}
