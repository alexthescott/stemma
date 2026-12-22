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
import type { FileDesktop } from './desktop.js';
import { localFolderStatus } from './localfolders.js';
import { buildTree, applyAll, pendingFor, parentOf } from './editmodel.js';
import { renderMarkdown } from './markdown.js';
import type { Kid } from './dom.js';
import type { Tree, StagedFile } from './editmodel.js';
import type { FileMeta } from './filemeta.js';
import type { Project, ProjectLog, VersionTree } from './model.js';
import type { AudioSibling, ViewedEntry } from './viewer.js';
import { commentsPanel } from './comments.js';

import { header } from './projecthead.js';
import { historyColumn, historyScope } from './projecthistory.js';
import { hashFor } from './projecttypes.js';
import type { Go, HeadsAt, OnDone, UploadTarget } from './projecttypes.js';

interface BrowserOptions {
  name: string;
  tree: VersionTree | null;
  line: string;
  snapParam: string;
  canEdit: boolean;
  edit: UploadTarget | null;
  readOnlyWhy: string;
  upload: UploadTarget;
  removal: { project: string; line: string; canErase: boolean; onDone: OnDone } | null;
  meta: FileMeta | null;
  onDone: OnDone;
  path: string;
}
const COVER_NAMES = new Set(['cover', 'folder', 'front', 'album', 'albumart', 'artwork']);
const COVER_EXTS = new Set(['jpg', 'jpeg', 'png', 'webp']);
/** A cover-art image next to `f`: the stored path (origin) to ask the server for, or null. */
function findFolderCover(tr: Tree, f: StagedFile) {
  const dir = f.path.includes('/') ? f.path.slice(0, f.path.lastIndexOf('/') + 1) : '';
  for (const g of tr.files.values()) {
    if (g.kind !== 'image' || g.content != null || !g.origin || !g.path.startsWith(dir)) continue;
    const base = g.path.slice(dir.length);
    if (base.includes('/')) continue;
    const dot = base.lastIndexOf('.');
    if (COVER_NAMES.has(base.slice(0, dot).toLowerCase()) && COVER_EXTS.has(base.slice(dot + 1).toLowerCase())) return g.origin;
  }
  return null;
}

/** Saved audio files in `f`'s folder (not pending ones), as the player's queue wants them. */
function audioSiblings(tr: Tree, f: StagedFile, hrefFor: (path: string) => string) {
  const dir = f.path.includes('/') ? f.path.slice(0, f.path.lastIndexOf('/') + 1) : '';
  const out: AudioSibling[] = [];
  for (const g of tr.files.values()) {
    if (g.kind !== 'audio' || g.content != null || !g.origin || !g.file_hash || !g.path.startsWith(dir) || g.path.slice(dir.length).includes('/')) continue;
    out.push({ path: g.path, origin: g.origin, file_hash: g.file_hash, size: g.size, href: hrefFor(g.path) });
  }
  return out;
}

export async function projectView(root: HTMLElement, name: string, params: Record<string, string>, me: string, isStale: () => boolean) {
  const setUploadContext = claimUploadContext(); // before any await: the navigation this page belongs to
  // log/tree are fetched in parallel, keyed by the URL's line; if `detail` resolves a different
  // line (stale or invalid `line` param), the guess is discarded and refetched.
  const guessLine = params.line || 'main';
  const snapParam = params.snap || '';
  const soft = <T>(p: Promise<T>) => p.catch(() => null);
  const guessLog = soft(get<ProjectLog>(urls.log(name, guessLine)));
  const guessTree = soft(get<VersionTree>(urls.tree(name, snapParam || guessLine)));
  // Used only if the path is in this version.
  const guessScopeLog = params.path ? soft(get<ProjectLog>(urls.log(name, guessLine, false, params.path))) : null;
  const metaP = loadFileMeta(name);
  metaP.catch(() => {}); // still surfaced by Promise.all below; this only silences it if `detail` throws first
  const detail = await get<Project>(urls.detail(name));
  const lineNames = detail.lines.map((l) => l.name);
  // A link to a line that is gone is an error like a bad version id, not a silent jump to main.
  if (params.line && !lineNames.includes(params.line)) throw new ApiError(404, `not found: line "${params.line}"`);
  const line = lineNames.includes(params.line) ? params.line : (lineNames.includes('main') ? 'main' : lineNames[0]);
  const head = detail.lines.find((l) => l.name === line)?.head;
  const ref = snapParam || line;
  const sameLine = line === guessLine;
  const wantsTree = !!(head || snapParam);
  const [log, loadedTree, meta] = await Promise.all([
    (sameLine && await guessLog) || get<ProjectLog>(urls.log(name, line)),
    wantsTree ? ((sameLine || snapParam) && await guessTree) || get<VersionTree>(urls.tree(name, ref)) : Promise.resolve(null),
    metaP,
  ]);

  const headsAt: HeadsAt = new Map();
  for (const l of detail.lines) {
    if (!l.head) continue;
    if (!headsAt.has(l.head)) headsAt.set(l.head, []);
    headsAt.get(l.head)!.push(l.name);
  }
  const currentSnap = loadedTree?.snapshot;
  const scope = historyScope(loadedTree, params.path || '');
  const scopeLog = scope
    ? (sameLine && guessScopeLog && await guessScopeLog) || await soft(get<ProjectLog>(urls.log(name, line, false, scope.path)))
    : null;
  // What follows starts work for the page on screen (prefetching, the player, polling).
  if (isStale()) return;
  const go: Go = (next) => { location.hash = hashFor(name, { line, ...next }); };

  const onDone: OnDone = (toLine) => {
    // Go to the latest version of that line and re-render even if the URL is unchanged.
    const target = hashFor(name, { line: toLine || line });
    if (location.hash === target) window.dispatchEvent(new HashChangeEvent('hashchange'));
    else location.hash = target;
  };
  const canEdit = detail.access === 'editor' || detail.access === 'owner';
  // Editors write to a line of their own, owners to the one they're on; a line copied from another
  // node takes no writes.
  const onMirror = !!remoteOf(detail, line);
  const ownLine = (detail.access === 'editor' && line !== me && !!head) || onMirror;
  const upload: UploadTarget = ownLine ? { line: me, createFrom: line } : { line, createFrom: null };
  const canMerge = !onMirror && (detail.access === 'owner' || (detail.access === 'editor' && line === me)) && lineNames.length > 1;
  setUploadContext(canEdit ? { project: name, ...upload, onDone } : null);

  // Removing saves a version, so it needs a writable line at its head; erasing from history is owner-only.
  const canRemove = !snapParam && !onMirror && !!head
    && (detail.access === 'owner' || (detail.access === 'editor' && line === me));
  const removal = canRemove ? { project: name, line, canErase: detail.access === 'owner', onDone } : null;

  // Desktop-style edits become one new version on a writable line; elsewhere files are read-only.
  let edit: UploadTarget | null = null;
  let readOnlyWhy = '';
  if (!canEdit) readOnlyWhy = 'you have view-only access to this project.';
  else if (snapParam) readOnlyWhy = 'this is an older version. open the latest version of the line to make changes.';
  else if (ownLine && lineNames.includes(me) && line !== me) readOnlyWhy = `to change files, switch to your own line \u201C${me}\u201D.`;
  else if (ownLine) edit = { line: me, createFrom: line };
  else edit = { line, createFrom: null };
  const tree: VersionTree | null = loadedTree || (edit && !head ? { snapshot: '', entries: [], dirs: [] } : null);

  const syncButtons = [
    syncNowButton(name, detail, () => onDone()),
    !onMirror && head ? pushButton(name, () => onDone(), line) : Promise.resolve(null),
  ];
  const banner = peerBanner({ project: name, detail, line, lineNames, me, onDone });
  // Filled in when ready: looking at a folder can be slow, and the page must not wait for it.
  const headFor = (l: string) => (l === line
    ? Promise.resolve(log?.snapshots?.[0])
    : get<ProjectLog>(urls.log(name, l)).then((x) => x.snapshots?.[0]).catch(() => null));
  const local = localFolderStatus(name, headFor, line);
  clear(root);
  root.append(
    windowBox(`library \u25b8 ${name}`, header({ name, detail, line, lineNames, currentSnap, onDone, canEdit, me, upload, canMerge, tree: loadedTree, local, syncButtons }), 'head-win'),
    ...(banner ? [banner] : []), // append(null) would print the text "null"
    h('div', { class: 'project-layout' },
      h('div', { class: 'main-col' }, ...browserWindows({
        name, tree, line, snapParam, canEdit, edit, readOnlyWhy, upload, removal, meta, onDone, path: params.path || '',
      })),
      historyColumn(detail, { name, line, log, headsAt, currentSnap, snapParam, go, canEdit, onMirror, scope: scope && scopeLog ? { ...scope, log: scopeLog } : null })),
  );
}

// A file that exists only in the pending changes (new, or edited and not saved yet).
function pendingTextView(container: HTMLElement, f: StagedFile) {
  const name = f.path.split('/').pop()!;
  const isMd = /\.(md|markdown)$/i.test(name);
  container.append(
    h('div', { class: 'viewer-head' }, h('h2', null, name), h('div', { class: 'muted' }, `${fmtBytes(f.size)} · not saved yet`)),
    h('div', { class: 'viewer-body' }, f.content === ''
      ? h('p', { class: 'muted' }, 'empty so far. use “edit text” to write something.')
      : (isMd ? renderMarkdown(f.content!) : h('pre', { class: 'text-preview' }, f.content))));
}

function pendingConvertedView(container: HTMLElement, f: StagedFile) {
  const name = f.path.split('/').pop()!;
  const src = `/api/conversions/${encodeURIComponent(f.converted!)}/file`;
  container.append(
    h('div', { class: 'viewer-head' }, h('h2', null, name), h('div', { class: 'muted' }, `${fmtBytes(f.size)} · converted, not saved yet`)),
    h('div', { class: 'viewer-body' }, miniPlayer(src, name)));
}

function browserWindows(c: BrowserOptions) {
  const { name, tree, line, snapParam, canEdit, edit, readOnlyWhy, upload, removal, meta, onDone, path } = c;
  if (!tree) return [windowBox('files', h('div', { class: 'empty' }, h('p', null, 'no versions yet.'), h('p', { class: 'muted' }, canEdit ? 'drop a folder, files or a .zip anywhere on this page, or use "upload new version". from a terminal: stemma snapshot <project> --dir <folder> -m "message"' : 'nothing has been saved to this project yet.')))];

  const base = buildTree(tree.entries, tree.dirs || []);
  const baseDirs = base.allDirs();
  // Pending changes belong to one version of one line; a newer version means starting fresh.
  const pending = pendingFor(`${name}\u0000${edit ? edit.line : line}\u0000${tree.snapshot}`);
  let staged = base;
  let dropped = '';
  try { staged = applyAll(base, pending.ops); } catch (e) {
    dropped = `your ${pending.ops.length === 1 ? 'unsaved change' : `${pending.ops.length} unsaved changes`} no longer fit this version and were discarded: ${(e as Error).message}`;
    pending.set([]);
  }

  const file = staged.files.get(path);
  let dir = file ? parentOf(path) : path;
  while (dir && !staged.isDir(dir)) dir = parentOf(dir);
  const snap = snapParam;
  const hrefFor = (p: string) => hashFor(name, { line, snap, path: p });
  const navTo = (p: string) => { location.hash = hrefFor(p); };

  const saved = (toLine?: string) => {
    const target = hashFor(name, { line: toLine || line, path: desk.currentDir() });
    if (location.hash === target) window.dispatchEvent(new HashChangeEvent('hashchange'));
    else location.hash = target;
  };

  const uploadInto = async (into: string, dataTransfer?: DataTransfer) => {
    if (pending.ops.length && !confirm('uploading saves a new version straight away. save or discard your pending changes first, or they will be lost. upload anyway?')) return;
    const items = dataTransfer ? await collectDropped(dataTransfer) : [];
    openUploadDialog({ project: name, ...upload, onDone, items, into });
  };

  const viewer = h('div', { class: 'viewer' });
  let viewedSig: string | null = null;
  const drawViewer = (tr: Tree) => {
    const f = tr.files.get(path);
    if (!f) return;
    const sig = JSON.stringify([f.path, f.origin, f.size, f.content]);
    if (sig === viewedSig) return;
    viewedSig = sig;
    clear(viewer);
    if (f.content != null) pendingTextView(viewer, f);
    else if (f.converted) pendingConvertedView(viewer, f);
    else {
      renderViewer(viewer, { project: name, ref: tree.snapshot, entry: { ...f, path: f.origin, displayName: f.path } as ViewedEntry, folderCover: f.kind === 'audio' ? findFolderCover(tr, f) : null, siblings: f.kind === 'audio' ? audioSiblings(tr, f, hrefFor) : null, pinned: !!snapParam, canShare: canEdit });
      if (f.kind === 'audio' && f.file_hash) viewer.append(commentsPanel(meta, f.file_hash));
      viewer.append(fileMetaPanel(meta, f.file_hash!));
    }
    if (desk.canEditText(f)) {
      const head = viewer.querySelector('.viewer-head');
      head?.append(h('button', { type: 'button', class: 'button', onclick: () => desk.editText(f.path) }, 'edit text'));
    }
  };

  const desk: FileDesktop = fileDesktop({
    project: name, line, ref: tree.snapshot, base, baseDirs, pending, dir, viewed: file ? path : '',
    hrefFor, go: navTo, edit: edit ? { ...edit, base: tree.snapshot, saved } : null, readOnlyWhy,
    meta, eraseFrom: removal && removal.canErase ? (p: string, isDir: boolean) => openRemoveDialog({ ...removal, path: p, isDir }) : null,
    upload: canEdit ? uploadInto : null,
    viewChanged: (tr) => {
      if (file && !tr.files.has(path)) { navTo(desk.currentDir()); return; }
      if (file) drawViewer(tr);
    },
  });

  const out: Kid[] = [];
  if (dropped) out.push(h('p', { class: 'error', role: 'alert' }, dropped));
  if (snapParam) out.push(h('p', { class: 'badge note' }, `viewing snapshot ${tree.snapshot.slice(0, 8)}`, ' ', h('a', { href: hashFor(name, { line }) }, 'back to latest on this line')));
  if (!tree.snapshot) out.push(h('p', { class: 'muted' }, 'nothing has been saved to this line yet. make a folder or a text file here, or upload files.'));
  out.push(desk.el);

  const wins: HTMLElement[] = [];
  if (file) {
    drawViewer(staged);
    wins.push(windowBox(`now viewing · ${file.path.split('/').pop()}`, viewer, 'viewer-win'));
  }
  wins.push(windowBox(`files · ${line}${snapParam ? ` @ ${tree.snapshot.slice(0, 8)}` : ''}`, out, 'files-win'));
  return wins;
}

