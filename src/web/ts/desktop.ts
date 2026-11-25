// The files of one version, laid out like a desktop: icons or a list, click to select, double-click
// to open, right-click for the menu, drag to move, F2 to rename. Changes don't touch the store
// as you make them. They collect in a "pending changes" bar and become one new version when you
// press "save version" (see editmodel.js and src/repo/edit.rs).
import { h, clear, fmtBytes } from './dom.js';
import { urls } from './api.js';
import { icon } from './viewer.js';
import { getTrack, onChange as onTrackChange } from './player.js';
import { trackKey } from './queue.js';
import { watchAudioRows } from './waveprefetch.js';
import { fileMarks } from './filemeta.js';
import { keptHere } from './localplay.js';
import type { Kept } from './localplay.js';
import { openMenu } from './contextmenu.js';
import { applyAll, parentOf, join, within } from './editmodel.js';
import { kindLabel, plural, lazyThumbnail, flashMessage } from './deskutil.js';
import { whereAll, whereMark } from './deskwhere.js';
import type { Where } from './deskwhere.js';
import { errorText } from './util.js';
import { uiPref, saveUiPref } from './prefs.js';
import { buildListing } from './deskplan.js';
import { drawPendingBar } from './pendingbar.js';
import { fileMenuItems } from './deskmenu.js';
import { clipboard } from './deskstate.js';
import type { Desk } from './deskstate.js';
import { makeCommands } from './deskcommands.js';
import { attachInput } from './deskinput.js';
import type { DeskItem, DeskView, DrawnItem, SortKey } from './deskplan.js';
import type { EditOp, PendingChanges, Tree } from './editmodel.js';
import type { FileMeta } from './filemeta.js';
import type { EditTarget } from './pendingbar.js';

export interface FileDesktopContext {
  project: string;
  line: string;
  ref: string;
  base: Tree;
  baseDirs: Set<string>;
  pending: PendingChanges;
  dir: string;
  viewed: string;
  hrefFor(path: string): string;
  go(path: string): void;
  edit: EditTarget | null;
  readOnlyWhy: string;
  meta: FileMeta | null;
  eraseFrom: ((path: string, isDir: boolean) => void) | null;
  upload: ((dir: string, dataTransfer?: DataTransfer) => void) | null;
  viewChanged?: (staged: Tree) => void;
}
export type FileDesktop = ReturnType<typeof fileDesktop>;
type MoveOp = Extract<EditOp, { to: string }>;


/**
 * ctx: {
 *   project, line, ref,            which version is shown (ref: full snapshot id)
 *   base: Tree, baseDirs: Set,     that version's files, and every folder in it
 *   pending,                       the shared list of pending changes (editmodel.pendingFor)
 *   dir, viewed,                   folder being shown; file open in the viewer, if any
 *   hrefFor(path), go(path),       link to / navigate to a folder or file
 *   edit: null | { line, createFrom, base, saved(line) },   null = read only
 *   readOnlyWhy,                   shown when edit is null
 *   meta, eraseFrom(path, isDir),  labels/notes; owner-only "erase from history"
 *   upload(dir, items?),           open the upload dialog aimed at a folder
 *   viewChanged()                  called after the pending changes change
 * }
 * Returns { el, staged(), currentDir(), editText(path), canEditText(entry) }.
 */
export function fileDesktop(ctx: FileDesktopContext) {
  const { project, line, base, baseDirs, pending } = ctx;
  const canEdit = !!ctx.edit;
  const desk = {
    staged: base,
    view: uiPref<DeskView>('fileView', 'icons', ['icons', 'list']),
    sort: uiPref<SortKey>('fileSort', 'name', ['name', 'size', 'kind']),
    selected: new Set<string>(),
    anchor: null,
    current: null,
    items: [],
    byPath: new Map(),
    painted: null,
    renaming: null,
    lastPointer: 'mouse',
    typed: '',
    typedAt: 0,
  } as unknown as Desk; // the services are added below, before anything uses them
  const selected = desk.selected;

  // ---- parts of the page ----
  const { el: flashEl, flash } = flashMessage();
  const fail = (err: unknown) => flash(errorText(err, (err as Error | null)?.message || 'something went wrong'), true);

  const surface = h('div', { class: 'surface', role: 'listbox', 'aria-multiselectable': 'true', 'aria-label': 'Files', tabindex: '0' });
  const crumbs = h('nav', { class: 'crumbs', 'aria-label': 'Folder' });
  const count = h('span', { class: 'muted count', 'aria-live': 'polite' });
  const barBox = h('div', { class: 'pending-bar-box' });
  const el = h('div', { class: 'desktop' });

  // ---- staging a change ----
  /** Checks a new list of changes against the version; shows why not, or keeps it. */
  const commit = (next: EditOp[], okText?: string) => {
    try { applyAll(base, next); } catch (e) { flash((e as Error).message, true); return false; }
    pending.set(next);
    if (okText) flash(okText);
    return true;
  };
  const stage = (...ops: EditOp[]) => canEdit && ops.length > 0 && commit(pending.withAdded(...ops));
  const refuse = () => { flash(ctx.readOnlyWhy || 'you can’t change this version.', true); };

  // ---- the shown list ----
  const listing = () => buildListing(desk.staged, ctx.dir, baseDirs, desk.sort);

  const STATE_MARK: Record<string, [string, string]> = { new: ['+', 'New, not saved yet'], edited: ['~', 'Edited, not saved yet'], moved: ['→', 'Moved or renamed, not saved yet'] };

  // ---- kept on this computer, or only on the node (see deskwhere.ts) ----
  let kept: Kept | null = null;
  const whereHere = () => whereAll(desk.staged.files.values(), ctx.dir, kept);
  let whereNow = new Map<string, Where>();
  keptHere(project).then((k) => {
    if (!k) return;
    kept = k;
    whereNow = whereHere();
    for (const it of desk.items) it.el.querySelector('.where')?.replaceWith(whereMark(whereNow.get(it.path)));
  });

  // Rows whose staged state changed since the last paint flash once (the first paint never does).
  const lastState = new Map<string, string>();
  let painted = false;

  function itemEl(it: DeskItem) {
    const thumb = h('span', { class: 'thumb', 'aria-hidden': 'true' }, icon(it.isDir ? 'dir' : it.kind));
    if (!it.isDir && it.kind === 'image' && it.origin && !it.content) lazyThumbnail(thumb, urls.preview(project, ctx.ref, it.origin, 'thumb256'));
    // Audio shows its embedded cover art when it has some, the plain icon otherwise.
    if (!it.isDir && it.kind === 'audio' && it.origin && !it.content) lazyThumbnail(thumb, urls.preview(project, ctx.ref, it.origin, 'cover'), { quiet: true });
    const mark = STATE_MARK[it.state];
    const text = h('span', { class: 'fname-text' }, it.name);
    const name = h('span', { class: 'fname' },
      text,
      whereMark(whereNow.get(it.path)),
      mark && h('span', { class: `pmark ${it.state}`, title: mark[1] }, mark[0], h('span', { class: 'sr-only' }, ` (${mark[1].toLowerCase()})`)),
      !it.isDir && it.hash ? fileMarks(ctx.meta, it.hash) : null);
    const more = h('button', { type: 'button', class: 'more', tabindex: '-1', 'aria-label': `Actions for ${it.name}`, title: 'Actions' }, '⋯');
    const sizeText = it.isDir ? (desk.view === 'list' ? `${plural(it.count!, 'file')} · ${fmtBytes(it.size)}` : plural(it.count!, 'file')) : fmtBytes(it.size);
    const node = h('div', {
      class: `item ${it.isDir ? 'dir' : 'file'}${it.state ? ` is-${it.state}` : ''}${ctx.viewed === it.path ? ' viewing' : ''}${painted && it.state && lastState.get(it.path) !== it.state ? ' changed' : ''}`,
      role: 'option', 'aria-selected': 'false', tabindex: '-1', 'data-path': it.path,
      draggable: canEdit ? 'true' : 'false',
    },
    thumb, name,
    h('span', { class: 'kind muted' }, kindLabel(it)),
    h('span', { class: 'size muted' }, sizeText),
    more);
    it.el = node;
    it.textEl = text;
    if (it.isDir) armDropTarget(node, it.path);
    more.addEventListener('click', (e) => {
      e.stopPropagation();
      if (!selected.has(it.path)) select([it.path]);
      const r = more.getBoundingClientRect();
      showMenu(r.left, r.bottom, more);
    });
    return node;
  }

  function render() {
    try { desk.staged = applyAll(base, pending.ops); } catch (e) {
      // The saved version changed under these edits, or storage held something stale: start clean.
      pending.set([]);
      desk.staged = base;
      flash(`your pending changes no longer fit this version and were dropped. (${(e as Error).message})`, true);
    }
    // Walk up to a folder that still exists (the one we were in may have been moved or deleted).
    let dir = ctx.dir;
    while (dir && !desk.staged.isDir(dir)) dir = parentOf(dir);
    if (dir !== ctx.dir) { ctx.dir = dir; if (!desk.renaming) ctx.go(dir); }

    desk.items = listing() as DrawnItem[];
    whereNow = whereHere();
    desk.byPath = new Map(desk.items.map((i) => [i.path, i]));
    desk.painted = null;
    for (const p of [...selected]) if (!desk.items.some((i) => i.path === p)) selected.delete(p);
    surface.className = `surface as-${desk.view}`;
    clear(surface);
    if (desk.view === 'list') {
      surface.append(h('div', { class: 'item-head', 'aria-hidden': 'true' },
        h('span'), colHead('name', 'Name'), colHead('kind', 'Kind'), colHead('size', 'Size'), h('span')));
    }
    const audio = [];
    for (const it of desk.items) {
      surface.append(itemEl(it));
      if (!it.isDir && it.kind === 'audio' && it.origin && it.hash) {
        audio.push({ el: it.el, key: it.hash, url: urls.preview(project, ctx.ref, it.origin, 'waveform') });
      }
    }
    watchAudioRows(audio);
    lastState.clear();
    for (const it of desk.items) if (it.state) lastState.set(it.path, it.state);
    painted = true;
    if (!desk.items.length) {
      surface.append(h('p', { class: 'empty-folder muted' },
        canEdit ? 'This folder is empty. Right-click for new folder or new text file, or drop files here.' : 'This folder is empty.'));
    }
    paintSelection();
    drawCrumbs();
    drawBar();
    count.textContent = plural(desk.items.length, 'item');
    if (desk.renaming?.reopen) { const p = desk.renaming.reopen; desk.renaming = null; startRename(p); }
  }

  function colHead(key: SortKey, label: string) {
    const b = h('button', { type: 'button', class: 'colhead', 'aria-pressed': String(desk.sort === key), tabindex: '-1', onclick: () => setSort(key) }, label, desk.sort === key ? ' ▾' : '');
    return b;
  }

  // "Current" files: the one open in the viewer and the one loaded in the player. Not selection.
  function markCurrent(it: DrawnItem) {
    const t = getTrack();
    const playing = !!(t && !it.isDir && it.hash && it.origin && t.key === trackKey(it.hash, it.origin));
    it.el.classList.toggle('playing', playing);
    it.el.classList.toggle('viewing', !it.isDir && ctx.viewed === it.path);
  }
  let wasShown = false;
  const offTrack = onTrackChange(() => {
    if (surface.isConnected) wasShown = true;
    else if (wasShown) { offTrack(); return; } // the page moved on: stop listening
    desk.items.forEach(markCurrent);
  });

  // Applies selection / cut / keyboard-focus state to the item elements. After the first paint
  // only the items whose state changed are touched, so a click costs O(changed), not O(folder).
  function paintSelection() {
    const cutNow = clipboard.value && clipboard.value.mode === 'cut' && clipboard.value.project === project && clipboard.value.line === line ? new Set(clipboard.value.paths) : new Set<string>();
    const tabStop = desk.current || desk.items[0]?.path;
    const apply = (it: DrawnItem) => {
      markCurrent(it);
      const on = selected.has(it.path);
      it.el.classList.toggle('selected', on);
      it.el.setAttribute('aria-selected', String(on));
      it.el.classList.toggle('cut', cutNow.has(it.path));
      it.el.tabIndex = it.path === tabStop ? 0 : -1;
    };
    if (!desk.painted) {
      desk.items.forEach(apply);
    } else {
      const touch = new Set([...desk.painted.sel, ...selected, ...desk.painted.cut, ...cutNow, desk.painted.tabStop, tabStop]);
      for (const p of touch) { const it = desk.byPath.get(p!); if (it) apply(it); }
    }
    desk.painted = { sel: new Set(selected), cut: cutNow, tabStop };
    const n = selected.size;
    count.textContent = n ? `${plural(n, 'item')} selected of ${desk.items.length}` : plural(desk.items.length, 'item');
  }

  function select(paths: string[], { extend = false, focus = true }: { extend?: boolean; focus?: boolean } = {}) {
    if (!extend) selected.clear();
    for (const p of paths) selected.add(p);
    if (paths.length) { desk.current = paths[paths.length - 1]; if (!extend || desk.anchor === null) desk.anchor = paths[0]; }
    paintSelection();
    if (focus && desk.current) itemOf(desk.current!)?.el.focus({ preventScroll: false });
  }
  const itemOf = (path: string) => desk.byPath.get(path);
  const selectedItems = () => desk.items.filter((i) => selected.has(i.path));

  /** What a command applies to: the selection, minus anything inside another selected folder. */
  const targets = () => {
    const paths = [...selected];
    return paths.filter((p) => !paths.some((q) => q !== p && within(p, q)));
  };

  function drawCrumbs() {
    clear(crumbs);
    const parts = ctx.dir ? ctx.dir.split('/') : [];
    const mk = (label: string, path: string) => {
      const a = h('a', { href: ctx.hrefFor(path), 'data-drop': path }, label);
      armDropTarget(a, path);
      return a;
    };
    crumbs.append(mk('root', ''));
    let acc = '';
    for (const part of parts) { acc = join(acc, part); crumbs.append(' / ', mk(part, acc)); }
  }

  // ---- pending changes bar ----
  const drawBar = () => drawPendingBar(barBox, { pending, project, edit: ctx.edit });

  // ---- toolbar ----
  function setView(v: DeskView) { desk.view = v; saveUiPref('fileView', v); render(); toolbar(); }
  function setSort(s: SortKey) { desk.sort = s; saveUiPref('fileSort', s); render(); toolbar(); }
  const toolbarEl = h('div', { class: 'desk-toolbar' });
  const toolbar = () => drawToolbar(toolbarEl, {
    view: desk.view, sort: desk.sort, setView, setSort,
    edit: canEdit ? { newFolder, newTextFile, upload: ctx.upload && (() => ctx.upload!(ctx.dir)) } : null,
  });

  // What the parts built from here on share with this one.
  Object.assign(desk, {
    ctx, project, line, canEdit, base, pending, surface, el, flash, fail, commit, stage, refuse,
    itemOf, selectedItems, targets, select, paintSelection, render,
  });

  // ---- commands ----
  const commands = makeCommands(desk);
  const {
    open, newFolder, newTextFile, removeSelected, copyToClip, pasteInto, duplicate, moveTo, copyTo,
    movePicker, startRename, canEditText, editText, openInfo, download,
  } = commands;

  // ---- menus ----
  const menuActions = {
    newFolder, newTextFile, pasteInto, setView, setSort, openInfo, targets, copyToClip, movePicker,
    duplicate, removeSelected, open, editText, download, startRename, fail,
    selectAll: () => select(desk.items.map((i) => i.path)),
  };
  function showMenu(x: number, y: number, restore?: Element | null) {
    const state = {
      sel: selectedItems(), items: desk.items, canEdit, hasClip: !!clipboard.value, view: desk.view, sort: desk.sort, staged: desk.staged, canEditText, ctx,
    };
    openMenu({ x, y, items: fileMenuItems(state, menuActions), label: 'File actions', restore: restore || surface });
  }

  // ---- mouse, touch, drag and drop, keyboard ----
  const { armDropTarget } = attachInput(Object.assign(desk, commands, { showMenu }));

  // ---- put it together ----
  const unwatch = pending.onChange(() => {
    if (!el.isConnected) { unwatch(); return; }
    render();
    ctx.viewChanged?.(desk.staged);
  });

  toolbar();
  render();
  el.append(h('div', { class: 'desk-path' }, crumbs, count), toolbarEl, flashEl, barBox, surface);
  if (!canEdit && ctx.readOnlyWhy) el.append(h('p', { class: 'muted ro-note' }, ctx.readOnlyWhy));

  const guard = (e: BeforeUnloadEvent) => {
    if (!el.isConnected) { window.removeEventListener('beforeunload', guard); return; }
    if (pending.ops.length) { e.preventDefault(); e.returnValue = ''; }
  };
  window.addEventListener('beforeunload', guard);

  return { el, staged: () => desk.staged, currentDir: () => ctx.dir, editText, canEditText };
}

interface ToolbarState {
  view: DeskView;
  sort: SortKey;
  setView(view: DeskView): void;
  setSort(sort: SortKey): void;
  /** The buttons that change the version; `null` when it can't be changed. */
  edit: { newFolder(): void; newTextFile(): void; upload: (() => void) | null } | null;
}

/** Layout and sort controls, then the new-folder, new-file and upload buttons where allowed. */
function drawToolbar(box: HTMLElement, { view, sort, setView, setSort, edit }: ToolbarState) {
  const layout = (key: DeskView) => h('button', {
    type: 'button', class: 'button small', 'aria-pressed': String(view === key), onclick: () => setView(key),
  }, key);
  clear(box);
  box.append(
    h('div', { class: 'view-toggle', role: 'group', 'aria-label': 'Layout' }, layout('icons'), layout('list')),
    h('label', { class: 'picker' }, 'sort ',
      h('select', { 'aria-label': 'Sort by', onchange: (e) => setSort(e.target.value) },
        (['name', 'size', 'kind'] as SortKey[]).map((k) => h('option', { value: k, selected: k === sort }, k)))),
    h('span', { class: 'spacer' }));
  if (edit) {
    box.append(
      h('button', { type: 'button', class: 'button small', onclick: () => edit.newFolder() }, 'new folder'),
      h('button', { type: 'button', class: 'button small', onclick: () => edit.newTextFile() }, 'new text file'));
    if (edit.upload) box.append(h('button', { type: 'button', class: 'button small', onclick: edit.upload }, 'upload here'));
  }
}
