import { miniPlayer } from './miniplayer.js';
import { h, clear, fmtBytes, windowBox } from './dom.js';
import { get, urls, ApiError } from './api.js';
import { renderViewer } from './viewer.js';
import { openUploadDialog, claimUploadContext } from './upload.js';
import { collectDropped } from './uploadpick.js';
import { openRemoveDialog } from './remove.js';
import { peerBanner, remoteOf, syncNowButton } from './peers.js';
import { pushButton } from './push.js';
import { loadFileMeta, fileMetaPanel } from './filemeta.js';
import { fileDesktop } from './desktop.js';
import { localFolderStatus } from './localfolders.js';
import { buildTree, applyAll, pendingFor, parentOf } from './editmodel.js';
import { renderMarkdown } from './markdown.js';
import { commentsPanel } from './comments.js';
import { header } from './projecthead.js';
import { historyColumn, historyScope } from './projecthistory.js';
import { hashFor } from './projecttypes.js';
const COVER_NAMES = new Set(['cover', 'folder', 'front', 'album', 'albumart', 'artwork']);
const COVER_EXTS = new Set(['jpg', 'jpeg', 'png', 'webp']);
function findFolderCover(tr, f) {
    const dir = f.path.includes('/') ? f.path.slice(0, f.path.lastIndexOf('/') + 1) : '';
    for (const g of tr.files.values()) {
        if (g.kind !== 'image' || g.content != null || !g.origin || !g.path.startsWith(dir))
            continue;
        const base = g.path.slice(dir.length);
        if (base.includes('/'))
            continue;
        const dot = base.lastIndexOf('.');
        if (COVER_NAMES.has(base.slice(0, dot).toLowerCase()) && COVER_EXTS.has(base.slice(dot + 1).toLowerCase()))
            return g.origin;
    }
    return null;
}
function audioSiblings(tr, f, hrefFor) {
    const dir = f.path.includes('/') ? f.path.slice(0, f.path.lastIndexOf('/') + 1) : '';
    const out = [];
    for (const g of tr.files.values()) {
        if (g.kind !== 'audio' || g.content != null || !g.origin || !g.file_hash || !g.path.startsWith(dir) || g.path.slice(dir.length).includes('/'))
            continue;
        out.push({ path: g.path, origin: g.origin, file_hash: g.file_hash, size: g.size, href: hrefFor(g.path) });
    }
    return out;
}
export async function projectView(root, name, params, me, isStale) {
    const setUploadContext = claimUploadContext();
    const guessLine = params.line || 'main';
    const snapParam = params.snap || '';
    const soft = (p) => p.catch(() => null);
    const guessLog = soft(get(urls.log(name, guessLine)));
    const guessTree = soft(get(urls.tree(name, snapParam || guessLine)));
    const guessScopeLog = params.path ? soft(get(urls.log(name, guessLine, false, params.path))) : null;
    const metaP = loadFileMeta(name);
    metaP.catch(() => { });
    const detail = await get(urls.detail(name));
    const lineNames = detail.lines.map((l) => l.name);
    if (params.line && !lineNames.includes(params.line))
        throw new ApiError(404, `not found: line "${params.line}"`);
    const line = lineNames.includes(params.line) ? params.line : (lineNames.includes('main') ? 'main' : lineNames[0]);
    const head = detail.lines.find((l) => l.name === line)?.head;
    const ref = snapParam || line;
    const sameLine = line === guessLine;
    const wantsTree = !!(head || snapParam);
    const [log, loadedTree, meta] = await Promise.all([
        (sameLine && await guessLog) || get(urls.log(name, line)),
        wantsTree ? ((sameLine || snapParam) && await guessTree) || get(urls.tree(name, ref)) : Promise.resolve(null),
        metaP,
    ]);
    const headsAt = new Map();
    for (const l of detail.lines) {
        if (!l.head)
            continue;
        if (!headsAt.has(l.head))
            headsAt.set(l.head, []);
        headsAt.get(l.head).push(l.name);
    }
    const currentSnap = loadedTree?.snapshot;
    const scope = historyScope(loadedTree, params.path || '');
    const scopeLog = scope
        ? (sameLine && guessScopeLog && await guessScopeLog) || await soft(get(urls.log(name, line, false, scope.path)))
        : null;
    if (isStale())
        return;
    const go = (next) => { location.hash = hashFor(name, { line, ...next }); };
    const onDone = (toLine) => {
        const target = hashFor(name, { line: toLine || line });
        if (location.hash === target)
            window.dispatchEvent(new HashChangeEvent('hashchange'));
        else
            location.hash = target;
    };
    const canEdit = detail.access === 'editor' || detail.access === 'owner';
    const onMirror = !!remoteOf(detail, line);
    const ownLine = (detail.access === 'editor' && line !== me && !!head) || onMirror;
    const upload = ownLine ? { line: me, createFrom: line } : { line, createFrom: null };
    const canMerge = !onMirror && (detail.access === 'owner' || (detail.access === 'editor' && line === me)) && lineNames.length > 1;
    setUploadContext(canEdit ? { project: name, ...upload, onDone } : null);
    const canRemove = !snapParam && !onMirror && !!head
        && (detail.access === 'owner' || (detail.access === 'editor' && line === me));
    const removal = canRemove ? { project: name, line, canErase: detail.access === 'owner', onDone } : null;
    let edit = null;
    let readOnlyWhy = '';
    if (!canEdit)
        readOnlyWhy = 'you have view-only access to this project.';
    else if (snapParam)
        readOnlyWhy = 'this is an older version. open the latest version of the line to make changes.';
    else if (ownLine && lineNames.includes(me) && line !== me)
        readOnlyWhy = `to change files, switch to your own line \u201C${me}\u201D.`;
    else if (ownLine)
        edit = { line: me, createFrom: line };
    else
        edit = { line, createFrom: null };
    const tree = loadedTree || (edit && !head ? { snapshot: '', entries: [], dirs: [] } : null);
    const syncButtons = [
        syncNowButton(name, detail, () => onDone()),
        !onMirror && head ? pushButton(name, () => onDone(), line) : Promise.resolve(null),
    ];
    const banner = peerBanner({ project: name, detail, line, lineNames, me, onDone });
    const headFor = (l) => (l === line
        ? Promise.resolve(log?.snapshots?.[0])
        : get(urls.log(name, l)).then((x) => x.snapshots?.[0]).catch(() => null));
    const local = localFolderStatus(name, headFor, line);
    clear(root);
    root.append(windowBox(`library \u25b8 ${name}`, header({ name, detail, line, lineNames, currentSnap, onDone, canEdit, me, upload, canMerge, tree: loadedTree, local, syncButtons }), 'head-win'), ...(banner ? [banner] : []), h('div', { class: 'project-layout' }, h('div', { class: 'main-col' }, ...browserWindows({
        name, tree, line, snapParam, canEdit, edit, readOnlyWhy, upload, removal, meta, onDone, path: params.path || '',
    })), historyColumn(detail, { name, line, log, headsAt, currentSnap, snapParam, go, canEdit, onMirror, scope: scope && scopeLog ? { ...scope, log: scopeLog } : null })));
}
function pendingTextView(container, f) {
    const name = f.path.split('/').pop();
    const isMd = /\.(md|markdown)$/i.test(name);
    container.append(h('div', { class: 'viewer-head' }, h('h2', null, name), h('div', { class: 'muted' }, `${fmtBytes(f.size)} · not saved yet`)), h('div', { class: 'viewer-body' }, f.content === ''
        ? h('p', { class: 'muted' }, 'empty so far. use “edit text” to write something.')
        : (isMd ? renderMarkdown(f.content) : h('pre', { class: 'text-preview' }, f.content))));
}
function pendingConvertedView(container, f) {
    const name = f.path.split('/').pop();
    const src = `/api/conversions/${encodeURIComponent(f.converted)}/file`;
    container.append(h('div', { class: 'viewer-head' }, h('h2', null, name), h('div', { class: 'muted' }, `${fmtBytes(f.size)} · converted, not saved yet`)), h('div', { class: 'viewer-body' }, miniPlayer(src, name)));
}
function browserWindows(c) {
    const { name, tree, line, snapParam, canEdit, edit, readOnlyWhy, upload, removal, meta, onDone, path } = c;
    if (!tree)
        return [windowBox('files', h('div', { class: 'empty' }, h('p', null, 'no versions yet.'), h('p', { class: 'muted' }, canEdit ? 'drop a folder, files or a .zip anywhere on this page, or use "upload new version". from a terminal: stemma snapshot <project> --dir <folder> -m "message"' : 'nothing has been saved to this project yet.')))];
    const base = buildTree(tree.entries, tree.dirs || []);
    const baseDirs = base.allDirs();
    const pending = pendingFor(`${name}\u0000${edit ? edit.line : line}\u0000${tree.snapshot}`);
    let staged = base;
    let dropped = '';
    try {
        staged = applyAll(base, pending.ops);
    }
    catch (e) {
        dropped = `your ${pending.ops.length === 1 ? 'unsaved change' : `${pending.ops.length} unsaved changes`} no longer fit this version and were discarded: ${e.message}`;
        pending.set([]);
    }
    const file = staged.files.get(path);
    let dir = file ? parentOf(path) : path;
    while (dir && !staged.isDir(dir))
        dir = parentOf(dir);
    const snap = snapParam;
    const hrefFor = (p) => hashFor(name, { line, snap, path: p });
    const navTo = (p) => { location.hash = hrefFor(p); };
    const saved = (toLine) => {
        const target = hashFor(name, { line: toLine || line, path: desk.currentDir() });
        if (location.hash === target)
            window.dispatchEvent(new HashChangeEvent('hashchange'));
        else
            location.hash = target;
    };
    const uploadInto = async (into, dataTransfer) => {
        if (pending.ops.length && !confirm('uploading saves a new version straight away. save or discard your pending changes first, or they will be lost. upload anyway?'))
            return;
        const items = dataTransfer ? await collectDropped(dataTransfer) : [];
        openUploadDialog({ project: name, ...upload, onDone, items, into });
    };
    const viewer = h('div', { class: 'viewer' });
    let viewedSig = null;
    const drawViewer = (tr) => {
        const f = tr.files.get(path);
        if (!f)
            return;
        const sig = JSON.stringify([f.path, f.origin, f.size, f.content]);
        if (sig === viewedSig)
            return;
        viewedSig = sig;
        clear(viewer);
        if (f.content != null)
            pendingTextView(viewer, f);
        else if (f.converted)
            pendingConvertedView(viewer, f);
        else {
            renderViewer(viewer, { project: name, ref: tree.snapshot, entry: { ...f, path: f.origin, displayName: f.path }, folderCover: f.kind === 'audio' ? findFolderCover(tr, f) : null, siblings: f.kind === 'audio' ? audioSiblings(tr, f, hrefFor) : null, pinned: !!snapParam, canShare: canEdit });
            if (f.kind === 'audio' && f.file_hash)
                viewer.append(commentsPanel(meta, f.file_hash));
            viewer.append(fileMetaPanel(meta, f.file_hash));
        }
        if (desk.canEditText(f)) {
            const head = viewer.querySelector('.viewer-head');
            head?.append(h('button', { type: 'button', class: 'button', onclick: () => desk.editText(f.path) }, 'edit text'));
        }
    };
    const desk = fileDesktop({
        project: name, line, ref: tree.snapshot, base, baseDirs, pending, dir, viewed: file ? path : '',
        hrefFor, go: navTo, edit: edit ? { ...edit, base: tree.snapshot, saved } : null, readOnlyWhy,
        meta, eraseFrom: removal && removal.canErase ? (p, isDir) => openRemoveDialog({ ...removal, path: p, isDir }) : null,
        upload: canEdit ? uploadInto : null,
        viewChanged: (tr) => {
            if (file && !tr.files.has(path)) {
                navTo(desk.currentDir());
                return;
            }
            if (file)
                drawViewer(tr);
        },
    });
    const out = [];
    if (dropped)
        out.push(h('p', { class: 'error', role: 'alert' }, dropped));
    if (snapParam)
        out.push(h('p', { class: 'badge note' }, `viewing snapshot ${tree.snapshot.slice(0, 8)}`, ' ', h('a', { href: hashFor(name, { line }) }, 'back to latest on this line')));
    if (!tree.snapshot)
        out.push(h('p', { class: 'muted' }, 'nothing has been saved to this line yet. make a folder or a text file here, or upload files.'));
    out.push(desk.el);
    const wins = [];
    if (file) {
        drawViewer(staged);
        wins.push(windowBox(`now viewing · ${file.path.split('/').pop()}`, viewer, 'viewer-win'));
    }
    wins.push(windowBox(`files · ${line}${snapParam ? ` @ ${tree.snapshot.slice(0, 8)}` : ''}`, out, 'files-win'));
    return wins;
}
