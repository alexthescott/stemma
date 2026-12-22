// Rules mirror src/repo/edit.rs, which does the saving: a move or copy never overwrites, a folder
// can't go inside itself, nothing goes under a file, and emptying a folder leaves the folder.
export const parentOf = (p) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '');
export const baseName = (p) => p.slice(p.lastIndexOf('/') + 1);
export const join = (dir, name) => (dir ? `${dir}/${name}` : name);
export const within = (path, dir) => path.startsWith(`${dir}/`);
export function splitName(name) {
    const i = name.lastIndexOf('.');
    return i > 0 ? { stem: name.slice(0, i), ext: name.slice(i) } : { stem: name, ext: '' };
}
const RESERVED = new Set(['CON', 'PRN', 'AUX', 'NUL', ...Array.from({ length: 9 }, (_, i) => `COM${i + 1}`), ...Array.from({ length: 9 }, (_, i) => `LPT${i + 1}`)]);
/** null if usable; the same rules the server enforces. */
export function nameProblem(name) {
    if (!name || !name.trim())
        return 'give it a name.';
    if (name === '.' || name === '..')
        return 'that name is not allowed.';
    if (name.includes('/'))
        return 'A name can’t contain “/”.';
    // eslint-disable-next-line no-control-regex
    if (/[\u0000-\u001f\u007f]/.test(name))
        return 'A name can’t contain control characters.';
    const bad = name.match(/[<>:"|?*\\]/);
    if (bad)
        return `windows can’t have “${bad[0]}” in a name.`;
    if (/[. ]$/.test(name))
        return 'windows doesn’t allow a name ending in a dot or space.';
    if (RESERVED.has(name.split('.')[0].toUpperCase()))
        return `“${name.split('.')[0]}” is a reserved name on Windows.`;
    if (name.length > 255)
        return 'that name is too long.';
    return null;
}
export class Tree {
    constructor(files = new Map(), dirs = new Set()) {
        this.files = files;
        this.dirs = dirs; // folders that exist on their own (empty, or just made)
    }
    clone() {
        const files = new Map();
        for (const [k, v] of this.files)
            files.set(k, { ...v });
        return new Tree(files, new Set(this.dirs));
    }
    hasUnder(dir) {
        const prefix = `${dir}/`;
        for (const k of this.files.keys())
            if (k.startsWith(prefix))
                return true;
        for (const k of this.dirs)
            if (k.startsWith(prefix))
                return true;
        return false;
    }
    isDir(path) { return path === '' || this.dirs.has(path) || this.hasUnder(path); }
    exists(path) { return this.files.has(path) || this.isDir(path); }
    /** Every folder path, implied ones included (not the root). */
    allDirs() {
        const out = new Set();
        const add = (p) => { for (let d = parentOf(p); d; d = parentOf(d))
            out.add(d); };
        for (const k of this.files.keys())
            add(k);
        for (const d of this.dirs) {
            out.add(d);
            add(d);
        }
        return out;
    }
    checkParentsFree(path) {
        for (let d = parentOf(path); d; d = parentOf(d)) {
            if (this.files.has(d))
                throw new Error(`“${baseName(d)}” is a file, so nothing can be put inside it.`);
        }
    }
    freeTarget(to) {
        if (this.exists(to))
            throw new Error(`“${baseName(to)}” already exists here.`);
        this.checkParentsFree(to);
    }
    keepParent(path) {
        const p = parentOf(path);
        if (p)
            this.dirs.add(p);
    }
    /** Takes a file or folder (with everything in it) out; returns what was there. */
    take(path) {
        const files = [];
        const dirs = [];
        const f = this.files.get(path);
        // A file has nothing under it.
        if (f) {
            this.files.delete(path);
            return { files: [f], dirs };
        }
        for (const [k, v] of this.files)
            if (within(k, path)) {
                files.push(v);
                this.files.delete(k);
            }
        if (this.dirs.delete(path))
            dirs.push(path);
        for (const d of this.dirs)
            if (within(d, path)) {
                dirs.push(d);
                this.dirs.delete(d);
            }
        return { files, dirs };
    }
    snapshotOf(path) {
        const file = this.files.get(path);
        if (file)
            return { files: [file], dirs: [] };
        const files = [];
        const dirs = [];
        for (const [k, v] of this.files)
            if (within(k, path))
                files.push(v);
        for (const d of this.dirs)
            if (d === path || within(d, path))
                dirs.push(d);
        return { files, dirs };
    }
    apply(op) {
        switch (op.op) {
            case 'mkdir':
                this.freeTarget(op.path);
                this.dirs.add(op.path);
                break;
            case 'write': {
                if (this.isDir(op.path))
                    throw new Error(`“${baseName(op.path)}” is a folder.`);
                this.checkParentsFree(op.path);
                const old = this.files.get(op.path);
                const bytes = new TextEncoder().encode(op.content).length;
                this.files.set(op.path, {
                    path: op.path, size: bytes, file_hash: null, kind: 'text', executable: !!old?.executable,
                    origin: old ? old.origin : null, edited: true, content: op.content,
                });
                break;
            }
            case 'converted': {
                if (this.isDir(op.path))
                    throw new Error(`“${baseName(op.path)}” is a folder.`);
                this.checkParentsFree(op.path);
                const old = this.files.get(op.path);
                this.files.set(op.path, {
                    path: op.path, size: op.size, file_hash: null, kind: 'audio', origin: old ? old.origin : null, edited: true, converted: op.id,
                });
                break;
            }
            case 'delete':
                if (!this.exists(op.path))
                    throw new Error(`“${baseName(op.path)}” is not here.`);
                this.take(op.path);
                this.keepParent(op.path);
                break;
            case 'move':
            case 'copy': {
                const { from, to } = op;
                if (!this.exists(from))
                    throw new Error(`“${baseName(from)}” is not here.`);
                if (from === to)
                    throw new Error('it is already there.');
                if (within(to, from))
                    throw new Error('A folder can’t go inside itself.');
                this.freeTarget(to);
                const moving = op.op === 'move';
                const { files, dirs } = moving ? this.take(from) : this.snapshotOf(from);
                if (moving)
                    this.keepParent(from);
                const rebase = (p) => to + p.slice(from.length);
                for (const f of files) {
                    const next = { ...f, path: rebase(f.path) };
                    if (!moving)
                        next.origin = f.origin; // a copy still points at the same stored content
                    this.files.set(next.path, next);
                }
                for (const d of dirs)
                    this.dirs.add(rebase(d));
                break;
            }
            default:
                throw new Error(`unknown change ${op.op}`);
        }
    }
}
/** The tree of a version, as the server lists it. Entries remember their own path as `origin`. */
export function buildTree(entries, dirs = []) {
    const files = new Map();
    for (const e of entries)
        files.set(e.path, { ...e, origin: e.path, edited: false });
    return new Tree(files, new Set(dirs));
}
/** `base` is left untouched. Throws with a plain message if an op fails. */
export function applyAll(base, ops) {
    const t = base.clone();
    ops.forEach((op, i) => {
        try {
            t.apply(op);
        }
        catch (e) {
            throw new Error(ops.length > 1 ? `change ${i + 1} of ${ops.length}: ${e.message}` : e.message);
        }
    });
    return t;
}
/** Folders then files. `baseDirs`: the version's own folders, to tell new ones apart. */
export function listDir(tree, dir, baseDirs) {
    const prefix = dir ? `${dir}/` : '';
    const dirs = new Map();
    const files = [];
    const touch = (name) => {
        if (!dirs.has(name))
            dirs.set(name, { name, path: join(dir, name), count: 0, size: 0 });
        return dirs.get(name);
    };
    for (const [k, e] of tree.files) {
        if (!k.startsWith(prefix))
            continue;
        const rest = k.slice(prefix.length);
        const slash = rest.indexOf('/');
        if (slash === -1)
            files.push({ ...e, name: rest });
        else {
            const d = touch(rest.slice(0, slash));
            d.count++;
            d.size += e.size;
            if (e.origin)
                d.hasOrigin = true;
        }
    }
    for (const d of tree.dirs) {
        if (d.startsWith(prefix))
            touch(d.slice(prefix.length).split('/')[0]);
    }
    // A folder that wasn't in the version is new if nothing in it came from there, moved otherwise.
    for (const d of dirs.values())
        d.state = !baseDirs || baseDirs.has(d.path) ? '' : (d.hasOrigin ? 'moved' : 'new');
    return { dirs: [...dirs.values()], files };
}
/** "name", "name copy", "name copy 2"... the first one not taken in `dir` (case-insensitive). */
export function uniqueName(tree, dir, name, suffix = '') {
    const taken = new Set();
    const prefix = dir ? `${dir}/` : '';
    for (const k of tree.files.keys())
        if (k.startsWith(prefix))
            taken.add(k.slice(prefix.length).split('/')[0].toLowerCase());
    for (const d of tree.dirs)
        if (d.startsWith(prefix))
            taken.add(d.slice(prefix.length).split('/')[0].toLowerCase());
    const { stem, ext } = splitName(name);
    const candidate = (n) => (n === 1 ? `${stem}${suffix}${ext}` : `${stem}${suffix} ${n}${ext}`);
    for (let n = 1;; n++)
        if (!taken.has(candidate(n).toLowerCase()))
            return candidate(n);
}
export function describeOp(op) {
    const n = baseName;
    switch (op.op) {
        case 'mkdir': return `new folder “${n(op.path)}”`;
        case 'delete': return `delete “${n(op.path)}”`;
        case 'write': return `write “${n(op.path)}”`;
        case 'converted': return `add converted “${n(op.path)}”`;
        case 'copy': return `copy “${n(op.from)}” to “${op.to}”`;
        case 'move': return parentOf(op.from) === parentOf(op.to)
            ? `rename “${n(op.from)}” to “${n(op.to)}”`
            : `move “${n(op.from)}” to “${parentOf(op.to) || 'top level'}”`;
        default: return op.op;
    }
}
const touches = (op, path) => [op.path, op.from, op.to].some((p) => p && (p === path || within(p, path) || within(path, p)));
/** Shared across page renders (opening a folder rebuilds the page) and kept in sessionStorage so a
  *  reload keeps it; with storage blocked it lives in memory. */
const stores = new Map();
export function pendingFor(key) {
    let s = stores.get(key);
    if (s)
        return s;
    const storeKey = `stemma.pending:${key}`;
    let ops = [];
    let message = '';
    try {
        const raw = JSON.parse(sessionStorage.getItem(storeKey) || 'null');
        if (raw && Array.isArray(raw.ops)) {
            ops = raw.ops;
            message = raw.message || '';
        }
    }
    catch { /* none, or unreadable */ }
    const listeners = new Set();
    const persist = () => {
        try {
            if (!ops.length && !message)
                sessionStorage.removeItem(storeKey);
            else
                sessionStorage.setItem(storeKey, JSON.stringify({ ops, message }));
        }
        catch { /* too big for storage, or blocked: keep it in memory */ }
    };
    const changed = () => { persist(); for (const fn of [...listeners])
        fn(); };
    s = {
        get ops() { return ops; },
        get message() { return message; },
        set message(m) { message = m; persist(); },
        /** The list with these added / this rename applied; nothing is changed yet. */
        withAdded(...more) {
            let next = ops;
            for (const op of more) {
                // Writing a file again replaces the earlier write instead of stacking another on top.
                const i = op.op === 'write' ? next.findIndex((o) => o.op === 'write' && o.path === op.path) : -1;
                if (i !== -1 && !next.slice(i + 1).some((o) => touches(o, op.path)))
                    next = next.map((o, j) => (j === i ? op : o));
                else
                    next = [...next, op];
            }
            return next;
        },
        /** Renaming something made in this same batch just changes the change, instead of piling on. */
        withRenamed(from, to) {
            const i = ops.findIndex((o) => (o.op === 'mkdir' || o.op === 'write' || o.op === 'converted') && o.path === from);
            if (i !== -1 && !ops.slice(i + 1).some((o) => touches(o, from))) {
                return ops.map((o, j) => (j === i ? { ...o, path: to } : o));
            }
            return [...ops, { op: 'move', from, to }];
        },
        set(next) { ops = next; changed(); },
        add(...more) { s.set(s.withAdded(...more)); },
        rename(from, to) { s.set(s.withRenamed(from, to)); },
        pop() { ops = ops.slice(0, -1); changed(); },
        clear() { ops = []; message = ''; changed(); },
        onChange(fn) { listeners.add(fn); return () => listeners.delete(fn); },
    };
    stores.set(key, s);
    return s;
}
