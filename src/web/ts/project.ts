// Project page: file browser / viewer for one version, line picker, history, forks.
import { h, clear, fmtBytes, fmtDate, shortId, windowBox } from './dom.js';
import { get, post, del, sendFile, urls, deleteProjectUrl, ApiError } from './api.js';
import { renderViewer } from './viewer.js';
import { openUploadDialog, setUploadContext, collectDropped } from './upload.js';
import { openShareDialog, openAccessDialog } from './share.js';
import { openMergeDialog } from './merge.js';
import { openDeleteLineDialog, openDeletedLinesDialog, openTidyDialog, canDeleteLine, lineNote } from './lines.js';
import { graphPanel } from './graph.js';
import { openRemoveDialog } from './remove.js';
import { peerBanner, remoteOf, syncNowButton } from './peers.js';
import { pushButton } from './push.js';
import { loadFileMeta, fileMetaPanel } from './filemeta.js';
import { fileDesktop } from './desktop.js';
import type { FileDesktop } from './desktop.js';
import { localFolderWindows } from './localfolders.js';
import { buildTree, applyAll, pendingFor, parentOf, baseName } from './editmodel.js';
import { renderMarkdown } from './markdown.js';
import { uiPref, saveUiPref } from './prefs.js';
import type { Kid } from './dom.js';
import type { Tree, StagedFile } from './editmodel.js';
import type { FileMeta } from './filemeta.js';
import type { Project, ProjectLine, ProjectLog, Snapshot, SnapshotSignature, VersionTree } from './model.js';
import type { AudioSibling, ViewedEntry } from './viewer.js';
import { byline } from './avatar.js';

export interface PageTarget { line?: string; snap?: string; path?: string }
type Go = (next: PageTarget) => void;
type OnDone = (toLine?: string) => void;
type HeadsAt = Map<string, string[]>;
interface UploadTarget { line: string; createFrom: string | null }
interface MoreMenuItem { label: string; href?: string; onclick?: () => unknown; danger?: boolean; disabled?: boolean }
interface BrowserOptions {
  name: string;
  tree: VersionTree | null;
  line: string;
  snapParam: string;
  go: Go;
  canEdit: boolean;
  edit: UploadTarget | null;
  readOnlyWhy: string;
  upload: UploadTarget;
  removal: { project: string; line: string; canErase: boolean; onDone: OnDone } | null;
  meta: FileMeta | null;
  onDone: OnDone;
  path: string;
}
interface HistoryOptions {
  name: string;
  line: string;
  log: ProjectLog;
  headsAt: HeadsAt;
  currentSnap?: string;
  snapParam: string;
  go: Go;
  canEdit: boolean;
  onMirror: boolean;
  /** The folder being browsed or the file open in the viewer, and the versions of the line that changed it. */
  scope?: { path: string; isDir: boolean; log: ProjectLog } | null;
}

const COVER_NAMES = new Set(['cover', 'folder', 'front', 'album', 'albumart', 'artwork']);
const COVER_EXTS = new Set(['jpg', 'jpeg', 'png', 'webp']);
/** An image named like cover art next to `f`: the stored path (origin) to ask the server for, or null. */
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

/** The audio files in `f`'s folder (saved ones only), as the player's queue wants them. */
function audioSiblings(tr: Tree, f: StagedFile, hrefFor: (path: string) => string) {
  const dir = f.path.includes('/') ? f.path.slice(0, f.path.lastIndexOf('/') + 1) : '';
  const out: AudioSibling[] = [];
  for (const g of tr.files.values()) {
    if (g.kind !== 'audio' || g.content != null || !g.origin || !g.file_hash || !g.path.startsWith(dir) || g.path.slice(dir.length).includes('/')) continue;
    out.push({ path: g.path, origin: g.origin, file_hash: g.file_hash, href: hrefFor(g.path) });
  }
  return out;
}

export function hashFor(project: string, { line, snap, path }: PageTarget = {}) {
  const p = new URLSearchParams();
  if (line) p.set('line', line);
  if (snap) p.set('snap', snap);
  if (path) p.set('path', path);
  const qs = p.toString();
  return `#/p/${encodeURIComponent(project)}${qs ? `?${qs}` : ''}`;
}

export async function projectView(root: HTMLElement, name: string, params: Record<string, string>, me: string) {
  // Start everything at once. log/tree are keyed by line name, which the URL usually
  // already gives us, so they need not wait for `detail`. If `detail` resolves a
  // different line (stale/invalid `line` param), the guess is discarded and refetched.
  const guessLine = params.line || 'main';
  const snapParam = params.snap || '';
  const soft = <T>(p: Promise<T>) => p.catch(() => null);
  const guessLog = soft(get<ProjectLog>(urls.log(name, guessLine)));
  const guessTree = soft(get<VersionTree>(urls.tree(name, snapParam || guessLine)));
  // The folder being browsed, or the file open in the viewer, gets a history of only the versions
  // that changed it. Asked for alongside the rest; used only if the path is in this version.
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
  const go: Go = (next) => { location.hash = hashFor(name, { line, ...next }); };

  const onDone: OnDone = (toLine) => {
    // Go to the latest version of that line and re-render even if the URL is unchanged.
    const target = hashFor(name, { line: toLine || line });
    if (location.hash === target) window.dispatchEvent(new HashChangeEvent('hashchange'));
    else location.hash = target;
  };
  const canEdit = detail.access === 'editor' || detail.access === 'owner';
  // Editors work on a line of their own (created from the one they are viewing); owners write to the line they're on.
  // A line copied from another node can't be written to: new work goes on a line of your own.
  const onMirror = !!remoteOf(detail, line);
  const ownLine = (detail.access === 'editor' && line !== me && !!head) || onMirror;
  const upload: UploadTarget = ownLine ? { line: me, createFrom: line } : { line, createFrom: null };
  const canMerge = !onMirror && (detail.access === 'owner' || (detail.access === 'editor' && line === me)) && lineNames.length > 1;
  setUploadContext(canEdit ? { project: name, ...upload, onDone } : null);

  // Removing a path saves a version on this line, so it needs a line you may write to, at its latest
  // version. Erasing it from history as well is owner-only.
  const canRemove = !snapParam && !onMirror && !!head
    && (detail.access === 'owner' || (detail.access === 'editor' && line === me));
  const removal = canRemove ? { project: name, line, canErase: detail.access === 'owner', onDone } : null;

  // Where desktop-style changes (new folder, rename, move, text edits...) get saved. They become one
  // new version on a line you may write to; anywhere else the files are read-only, and we say why.
  let edit: UploadTarget | null = null;
  let readOnlyWhy = '';
  if (!canEdit) readOnlyWhy = 'You have view-only access to this project.';
  else if (snapParam) readOnlyWhy = 'This is an older version. Open the latest version of the line to make changes.';
  else if (ownLine && lineNames.includes(me) && line !== me) readOnlyWhy = `To change files, switch to your own line \u201C${me}\u201D.`;
  else if (ownLine) edit = { line: me, createFrom: line };
  else edit = { line, createFrom: null };
  const tree: VersionTree | null = loadedTree || (edit && !head ? { snapshot: '', entries: [], dirs: [] } : null);

  const syncSlot = h('span', { class: 'sync-slot' });
  syncNowButton(name, detail, () => onDone()).then((b) => { if (b) syncSlot.append(b); }).catch(() => {});
  // Admins can send a line of their own to a linked node (it arrives there as a copy to merge).
  if (!onMirror && head) pushButton(name, () => onDone(), line).then((b) => { if (b) syncSlot.append(b); }).catch(() => {});
  const banner = peerBanner({ project: name, detail, line, lineNames, me, onDone });
  // Folders on this computer that follow this project, shown beside the node's version. Filled in
  // when ready: looking at a folder can take a moment, and the page must not wait for it.
  const localSlot = h('div', { class: 'copies-slot' });
  const headFor = (l: string) => (l === line
    ? Promise.resolve(log?.snapshots?.[0])
    : get<ProjectLog>(urls.log(name, l)).then((x) => x.snapshots?.[0]).catch(() => null));
  localFolderWindows(name, headFor, line).then((ws) => localSlot.append(...ws)).catch(() => {});
  clear(root);
  root.append(
    windowBox(`library \u25b8 ${name}`, header(name, detail, line, lineNames, ref, currentSnap, go, onDone, canEdit, me, upload, canMerge, syncSlot, localSlot), 'head-win'),
    ...(banner ? [banner] : []), // append(null) would print the text "null"
    h('div', { class: 'project-layout' },
      h('div', { class: 'main-col' }, ...browserWindows({
        name, tree, line, snapParam, go, canEdit, edit, readOnlyWhy, upload, removal, meta, onDone, path: params.path || '',
      })),
      windowBox(`history \u00b7 ${line}`, historyWindow({ name, line, log, headsAt, currentSnap, snapParam, go, canEdit, onMirror, scope: scope && scopeLog ? { ...scope, log: scopeLog } : null }), 'history')),
  );
}

function header(name: string, detail: Project, line: string, lineNames: string[], ref: string, currentSnap: string | undefined, go: Go, onDone: OnDone, canEdit: boolean, me: string, upload: UploadTarget, canMerge: boolean, syncBtn: HTMLElement, copiesSlot: HTMLElement) {
  // Lines that are fully merged into another and may be deleted by this person: grouped in the
  // picker so a project that collects them can be tidied at a glance.
  const tidy = detail.lines.filter((l) => l.name !== line && l.merged_into && canDeleteLine(detail.access, me, l).ok);
  const option = (l: ProjectLine) => h('option', { value: l.name, selected: l.name === line }, lineNote(l) ? `${l.name} \u00b7 ${lineNote(l)}` : l.name);
  const rest = detail.lines.filter((l) => !tidy.includes(l));
  const picker = h('select', {
    'aria-label': 'Line',
    onchange: (e) => { location.hash = hashFor(name, { line: e.target.value }); },
  }, rest.map(option), tidy.length ? h('optgroup', { label: 'merged, safe to delete' }, tidy.map(option)) : null);
  const standing = detail.lines.find((l) => l.name === line);
  const removal = standing ? canDeleteLine(detail.access, me, standing) : { ok: false, why: '' };
  const goneTo = (gone: string) => { if (gone === line) location.hash = hashFor(name, {}); else onDone(); };
  const deleteHere = () => standing && openDeleteLineDialog({ project: name, line: standing, onDone: goneTo });
  const forkedFrom = detail.forked_from;

  // Row 1: which project, and who it belongs to. Rare actions live behind "more".
  const identity = h('div', { class: 'ph-row ph-identity' },
    h('div', { class: 'ph-title' },
      h('a', { href: '#/', class: 'crumb' }, 'projects'), ' / ',
      h('h1', { class: 'inline' }, name),
      detail.access === 'viewer' && h('span', { class: 'badge' }, 'view only'),
      h('button', {
        class: 'badge access-chip', type: 'button', title: 'See who can access this project',
        onclick: () => openAccessDialog(name, me, { canManage: detail.access === 'owner' }),
      }, `🔒 ${ownersText(detail)}`),
      forkedFrom && h('span', { class: 'badge fork' },
        'forked from ',
        forkedFrom.project ? h('a', { href: hashFor(forkedFrom.project, { snap: forkedFrom.snapshot }) }, forkedFrom.project) : 'unknown',
        ` @ ${shortId(forkedFrom.snapshot)}`)),
    moreMenu([
      currentSnap && { label: 'download version as .zip', href: urls.zip(name, currentSnap) },
      canEdit && standing && line !== 'main' && !standing.remote && (removal.ok
        ? { label: 'delete this line\u2026', onclick: deleteHere }
        : { label: `delete this line (${removal.why})`, disabled: true }),
      tidy.length > 1 && { label: `tidy up merged lines (${tidy.length})\u2026`, onclick: () => openTidyDialog({ project: name, lines: tidy, onDone: () => onDone() }) },
      (detail.deleted_lines || 0) > 0 && canEdit && { label: `deleted lines (${detail.deleted_lines})\u2026`, onclick: () => openDeletedLinesDialog({ project: name, onDone: () => onDone() }) },
      canEdit && { label: detail.cover ? 'change cover photo\u2026' : 'set cover photo\u2026', onclick: () => pickCover(name, onDone) },
      canEdit && detail.cover && { label: 'remove cover photo', onclick: async () => { try { await del(urls.cover(name)); onDone(); } catch (err) { alert(err instanceof ApiError ? err.message : 'something went wrong'); } } },
      detail.access === 'owner' && { label: 'share', onclick: () => openShareDialog(name, me) },
      detail.access === 'owner' && { label: 'archive\u2026', onclick: () => archiveDialog(name) },
      detail.access === 'owner' && { label: 'delete permanently\u2026', danger: true, onclick: () => deleteDialog(name, detail) },
    ] as MoreMenuItem[]));

  // Row 2: this line, and what can be done to it.
  const lineRow = h('div', { class: 'ph-row ph-line' },
    h('div', { class: 'ph-which' },
      h('label', { class: 'picker' }, 'line ', picker),
      standing?.merged_into && h('span', { class: 'badge line-note', title: 'Everything on this line is also in the other line' }, `merged into ${standing.merged_into}`),
      // A merged line is done with: the way to be rid of it is one click away, not in a menu.
      canEdit && standing?.merged_into && removal.ok && h('button', { class: 'button small', type: 'button', onclick: deleteHere }, 'delete line\u2026')),
    h('div', { class: 'ph-actions' },
      canEdit && h('button', { class: 'button', onclick: () => openUploadDialog({ project: name, ...upload, onDone }) }, 'upload new version'),
      canMerge && h('button', { class: 'button', type: 'button', onclick: () => openMergeDialog({
        project: name, into: line, lines: lineNames, onDone,
        // Once merged, a line may be deleted by an owner, or by the editor it is named after.
        deletable: (l) => { const x = detail.lines.find((y) => y.name === l); return !!x && canDeleteLine(detail.access, me, { ...x, merged_into: line }).ok; },
      }) }, 'merge\u2026'),
      syncBtn,
      currentSnap && h('button', { class: 'button primary', onclick: () => forkDialog(name, currentSnap, line, canEdit) }, 'fork from this version')));

  // Row 3: where the copies stand (the node's, and any folder on this computer), filled in when known.
  return h('div', { class: 'proj-head' }, identity, lineRow, copiesSlot);
}

// "private · owned by you" / "private · owned by alice, bob"
function ownersText(detail: Project) {
  const owners = detail.owners || [];
  const text = owners.length ? `owned by ${owners.join(', ')}` : 'no owner';
  return `private · ${text}`;
}

// Any photo works; the server turns it into the same 1-bit dithered plate the built-in covers use.
function pickCover(name: string, onDone: OnDone) {
  const input: HTMLInputElement = h('input', { type: 'file', accept: 'image/*', hidden: true, onchange: async () => {
    const file = input.files![0];
    input.remove();
    if (!file) return;
    try { await sendFile('PUT', urls.cover(name), file); onDone(); } catch (err) { alert(err instanceof ApiError ? err.message : 'something went wrong'); }
  } });
  document.body.append(input);
  input.click();
}

// Rarely used actions live behind one "More" button so the header stays calm. Items that do not
// apply to this viewer are passed as false and dropped; the menu disappears if none are left.
function moreMenu(items: MoreMenuItem[]) {
  items = items.filter(Boolean);
  if (!items.length) return null;
  const menu = h('details', { class: 'menu' }, h('summary', { class: 'button' }, 'more', h('span', { 'aria-hidden': 'true' }, ' \u25be')));
  const close = () => menu.removeAttribute('open');
  const list = h('div', { class: 'menu-list' });
  items.forEach((it, i) => {
    const cls = `menu-item${it.danger ? ' danger' : ''}${it.danger && i ? ' sep' : ''}`;
    list.append(it.href
      ? h('a', { class: cls, href: it.href, download: '', onclick: close }, it.label)
      : h('button', { class: cls, type: 'button', disabled: !!it.disabled, onclick: () => { close(); it.onclick?.(); } }, it.label));
  });
  menu.append(list);
  menu.addEventListener('keydown', (e) => { if (e.key === 'Escape') { close(); menu.querySelector('summary')!.focus(); } });
  const outside = (e: MouseEvent) => {
    if (!menu.isConnected) document.removeEventListener('click', outside); // page was re-rendered
    else if (!menu.contains(e.target as Node)) close();
  };
  document.addEventListener('click', outside);
  return menu;
}

// The text of a file that exists only in the pending changes (new, or edited and not saved yet).
function pendingTextView(container: HTMLElement, f: StagedFile) {
  const name = f.path.split('/').pop()!;
  const isMd = /\.(md|markdown)$/i.test(name);
  container.append(
    h('div', { class: 'viewer-head' }, h('h2', null, name), h('div', { class: 'muted' }, `${fmtBytes(f.size)} · not saved yet`)),
    h('div', { class: 'viewer-body' }, f.content === ''
      ? h('p', { class: 'muted' }, 'empty so far. use “edit text” to write something.')
      : (isMd ? renderMarkdown(f.content!) : h('pre', { class: 'text-preview' }, f.content))));
}

function browserWindows(c: BrowserOptions) {
  const { name, tree, line, snapParam, go, canEdit, edit, readOnlyWhy, upload, removal, meta, onDone, path } = c;
  if (!tree) return [windowBox('files', h('div', { class: 'empty' }, h('p', null, 'no versions yet.'), h('p', { class: 'muted' }, canEdit ? 'drop a folder, files or a .zip anywhere on this page, or use "upload new version". from a terminal: stemma snapshot <project> --dir <folder> -m "message"' : 'nothing has been saved to this project yet.')))];

  const base = buildTree(tree.entries, tree.dirs || []);
  const baseDirs = base.allDirs();
  // Pending changes belong to one version of one line; a newer version means starting fresh.
  const pending = pendingFor(`${name}\u0000${edit ? edit.line : line}\u0000${tree.snapshot}`);
  let staged = base;
  try { staged = applyAll(base, pending.ops); } catch { pending.set([]); }

  const file = staged.files.get(path);
  let dir = file ? parentOf(path) : path;
  while (dir && !staged.isDir(dir)) dir = parentOf(dir);
  const snap = snapParam;
  const hrefFor = (p: string) => hashFor(name, { line, snap, path: p });
  const navTo = (p: string) => { location.hash = hrefFor(p); };

  // Saving goes to the line the changes were made for; stay in the same folder afterwards.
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
    else {
      renderViewer(viewer, { project: name, ref: tree.snapshot, entry: { ...f, path: f.origin, displayName: f.path } as ViewedEntry, folderCover: f.kind === 'audio' ? findFolderCover(tr, f) : null, siblings: f.kind === 'audio' ? audioSiblings(tr, f, hrefFor) : null });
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
  if (snapParam) out.push(h('p', { class: 'badge note' }, `Viewing snapshot ${tree.snapshot.slice(0, 8)}`, ' ', h('a', { href: hashFor(name, { line }) }, 'back to latest on this line')));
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

const AUTO_PREFIX = 'auto: ';

// Who vouches for a version. Your own and paired nodes' versions need no warning; a key you have
// never paired with is shown plainly, and unsigned versions are called out on copied lines
// (older local versions are unsigned too, which is normal).
function sigBadge(sig: SnapshotSignature | null | undefined, onMirror: boolean) {
  if (!sig) return null;
  if (sig.state === 'peer') return h('span', { class: 'badge', title: 'Signed by a node you have paired with' }, `signed by ${sig.peer}`);
  if (sig.state === 'unknown_key') return h('span', { class: 'badge warn', title: 'Signed by a key you have not paired with' }, `unknown signer ${sig.fingerprint}`);
  if (sig.state === 'unsigned' && onMirror) return h('span', { class: 'badge warn', title: 'Nobody vouches for this version' }, 'unsigned');
  return null;
}

/** What the history narrows to: the file open, or the folder being browsed, if `path` is either in `tree`. */
function historyScope(tree: VersionTree | null, path: string) {
  if (!tree || !path) return null;
  if (tree.entries.some((e) => e.path === path)) return { path, isDir: false };
  const isDir = (tree.dirs || []).includes(path) || tree.entries.some((e) => e.path.startsWith(`${path}/`));
  return isDir ? { path, isDir: true } : null;
}

// History has two views: the list of one line's versions (with actions), and the graph of every
// line together. The choice is remembered in this browser only. Inside a folder or with a file
// open, both show only the versions that changed it, unless asked for every version.
function historyWindow(c: HistoryOptions) {
  let mode = uiPref<'list' | 'graph'>('historyView', 'list', ['list', 'graph']);
  const body = h('div');
  const buttons: Record<string, HTMLButtonElement> = {};
  const scope = c.scope;
  let scoped = !!scope;
  const scopeRow = () => {
    if (!scope) return [];
    const pick = (only: boolean, label: string) => h('button', {
      type: 'button', class: 'button small', 'aria-pressed': String(scoped === only),
      onclick: () => { scoped = only; show(mode); },
    }, label);
    const what = scope.isDir ? `changes in ${baseName(scope.path)}/` : `changes to ${baseName(scope.path)}`;
    return [h('div', { class: 'view-toggle history-scope', role: 'group', 'aria-label': 'Which versions' },
      pick(true, what), pick(false, 'every version'))];
  };
  const listPanel = () => {
    // "forked here" asks whether a version's parent is on this line, not in the filtered list.
    const onLine = new Set(c.log.snapshots.map((s) => s.id));
    if (!scope || !scoped) return historyPanel(c.name, c.log.snapshots, onLine, c.headsAt, c.currentSnap, c.snapParam, c.go, c.canEdit, c.onMirror);
    if (!scope.log.snapshots.length) {
      return [h('p', { class: 'muted' }, `no version on this line changed this ${scope.isDir ? 'folder' : 'file'}; it came from the version the line was forked from.`)];
    }
    return historyPanel(c.name, scope.log.snapshots, onLine, c.headsAt, c.currentSnap, c.snapParam, c.go, c.canEdit, c.onMirror);
  };
  const show = (m: 'list' | 'graph') => {
    mode = m;
    saveUiPref('historyView', m);
    for (const [k, b] of Object.entries(buttons)) b.setAttribute('aria-pressed', String(k === m));
    body.replaceChildren(...scopeRow(), ...(m === 'graph'
      ? [graphPanel({ project: c.name, line: c.line, path: scope && scoped ? scope.path : undefined, headsAt: c.headsAt, currentSnap: c.currentSnap, snapParam: c.snapParam, go: c.go })]
      : listPanel()));
  };
  const tab = (key: 'list' | 'graph', label: string) => (buttons[key] = h('button', { type: 'button', class: 'button small', onclick: () => show(key) }, label));
  const toggle = h('div', { class: 'view-toggle', role: 'group', 'aria-label': 'History view' }, tab('list', 'list'), tab('graph', 'graph'));
  show(mode);
  return [toggle, body];
}

function historyPanel(name: string, snapshots: Snapshot[], onLine: Set<string>, headsAt: HeadsAt, currentSnap: string | undefined, snapParam: string, go: Go, canEdit: boolean, onMirror: boolean) {
  const list = h('ol', { class: 'history-list' });
  if (!snapshots.length) return [h('p', { class: 'muted' }, 'nothing here yet.')];
  const item = (s: Snapshot) => {
    const lines = headsAt.get(s.id) || [];
    const isCurrent = s.id === currentSnap;
    return h('li', { class: `snap${isCurrent ? ' current' : ''}` },
      h('span', { class: 'dot', 'aria-hidden': 'true' }),
      h('div', { class: 'snap-body' },
        h('div', { class: 'snap-msg' }, s.message || '(no message)'),
        h('div', { class: 'muted snap-by' }, byline(s.author, 18), ` \u00b7 ${fmtDate(s.timestamp)} \u00b7 `, h('code', null, shortId(s.id))),
        h('div', { class: 'badges' },
          lines.map((l) => h('span', { class: 'badge line' }, l)),
          sigBadge(s.signature, onMirror),
          s.parents.length > 1 && h('span', { class: 'badge' }, 'merge'),
          s.parents.length === 1 && !onLine.has(s.parents[0]) && h('span', { class: 'badge' }, 'forked here')),
        h('div', { class: 'snap-actions' },
          h('button', { class: 'button small', onclick: () => go({ snap: s.id }) }, isCurrent && snapParam ? 'viewing' : 'browse'),
          h('button', { class: 'button small', onclick: () => forkDialog(name, s.id, null, canEdit) }, 'fork from this version'))));
  };
  // Versions made by `stemma watch` pile up; fold consecutive runs of them. A version that is
  // a line's head stays visible on its own, so nothing a person would look for is hidden.
  const foldable = (s: Snapshot) => (s.message || '').startsWith(AUTO_PREFIX) && !(headsAt.get(s.id) || []).length;
  for (let i = 0; i < snapshots.length;) {
    let j = i;
    while (j < snapshots.length && foldable(snapshots[j])) j++;
    if (j - i >= 2) {
      const run = snapshots.slice(i, j);
      const open = run.some((s) => s.id === currentSnap);
      const inner = h('ol', { class: 'history-list folded' }, run.map(item));
      list.append(h('li', { class: 'snap-fold' },
        h('details', open ? { open: '' } : null,
          h('summary', null, `${run.length} automatic versions`),
          inner)));
      i = j;
    } else {
      list.append(item(snapshots[i]));
      i++;
    }
  }
  return [list];
}

/** Deleting needs the project's name typed back; the server insists on it too. */
// Archive: the gentle delete. Hides the project and makes it read-only; nothing is removed.
function archiveDialog(name: string) {
  const error = h('p', { class: 'error', role: 'alert' });
  const confirmBtn = h('button', { type: 'submit', class: 'button primary' }, 'archive project');
  const dialog: HTMLDialogElement = h('dialog', null,
    h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
      e.preventDefault();
      confirmBtn.disabled = true;
      try {
        await post(urls.archive(name));
        dialog.close();
        location.hash = '#/';
      } catch (err) {
        error.textContent = err instanceof ApiError ? err.message : 'something went wrong';
        confirmBtn.disabled = false;
      }
    } },
      h('h2', null, `Archive \u201C${name}\u201D?`),
      h('p', null, 'it disappears from the project list and becomes read-only (no uploads or syncing) for everyone. all of its history and files are kept on this node.'),
      h('p', { class: 'muted' }, 'folders on your computers that are linked to it are not touched. you can restore it from \u201CArchived\u201D on the project list at any time.'),
      error,
      h('div', { class: 'row end' },
        h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'),
        confirmBtn)));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}

// Permanent delete: removes the project from this node's history entirely and frees its files.
// `onDone` runs after success (the project page goes back to the list).
export function deleteDialog(name: string, detail: Project | null, onDone: () => void = () => { location.hash = '#/'; }) {
  const input = h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Project name', placeholder: name });
  const error = h('p', { class: 'error', role: 'alert' });
  const confirmBtn = h('button', { type: 'submit', class: 'button danger solid', disabled: true }, 'delete permanently');
  input.addEventListener('input', () => { confirmBtn.disabled = input.value !== name; });
  const dialog: HTMLDialogElement = h('dialog', null,
    h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
      e.preventDefault();
      if (input.value !== name) return;
      confirmBtn.disabled = true;
      try {
        await del(deleteProjectUrl(name));
        dialog.close();
        onDone();
      } catch (err) {
        error.textContent = err instanceof ApiError ? err.message : 'something went wrong';
        confirmBtn.disabled = input.value !== name;
      }
    } },
      h('h2', null, `Delete \u201C${name}\u201D permanently?`),
      h('p', null, 'this removes the project and its whole version history from this node, for everyone, and frees the files only it used. it can\u2019t be undone.'),
      h('p', { class: 'muted' }, 'want to keep the history? use \u201CArchive\u201D instead. projects forked from this one keep working and keep their own copy of the history. folders on your computers that were synced to it are not touched.'),
      detail?.forked_from && h('p', { class: 'muted' }, 'the project it was forked from is not affected.'),
      h('label', null, `Type \u201C${name}\u201D to confirm`, input),
      error,
      h('div', { class: 'row end' },
        h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'),
        confirmBtn)));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  input.focus();
}

function forkDialog(project: string, snapshotId: string, currentLine: string | null, canEdit: boolean) {
  const nameInput = h('input', { type: 'text', required: true, name: 'name', autocomplete: 'off', placeholder: `${project}-fork` });
  const error = h('p', { class: 'error', role: 'alert' });
  const mode = (value: string, label: string, hint: string, checked: boolean) => h('label', { class: 'radio' },
    h('input', { type: 'radio', name: 'mode', value, checked }), h('span', null, h('strong', null, label), h('br'), h('span', { class: 'muted' }, hint)));
  const dialog: HTMLDialogElement = h('dialog', null,
    h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
      e.preventDefault();
      const mode = new FormData(e.target).get('mode');
      const name = nameInput.value.trim();
      error.textContent = '';
      try {
        if (mode === 'project') {
          await post(urls.forkProject(project), { from: snapshotId, name });
          dialog.close();
          location.hash = hashFor(name);
        } else {
          await post(urls.forkLine(project), { from: snapshotId, line: name });
          dialog.close();
          location.hash = hashFor(project, { line: name });
          if (location.hash === hashFor(project, { line: name })) location.reload();
        }
      } catch (err) {
        error.textContent = err instanceof ApiError ? err.message : 'something went wrong';
      }
    } },
      h('h2', null, `Fork from ${shortId(snapshotId)}`),
      h('p', { class: 'muted' }, 'nothing is copied: the fork shares all data with the original.'),
      mode('project', 'New project', 'Carry on in a new direction with its own history.', true),
      canEdit && mode('line', 'New line in this project', 'A named branch next to the others (advanced).', false),
      h('label', null, 'Name', nameInput),
      error,
      h('div', { class: 'row end' },
        h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'),
        h('button', { type: 'submit', class: 'button primary' }, 'fork'))));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  nameInput.focus();
}
