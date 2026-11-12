// What the file desktop's right-click menu offers, for what is selected. Builds the item list
// only; the desktop shows it (contextmenu.js) and owns every action it calls.
import { KEYS } from './deskutil.js';
import type { MenuAction, MenuEntry } from './contextmenu.js';
import type { DeskItem, DeskView, SortKey } from './deskplan.js';
import type { FileDesktopContext } from './desktop.js';
import type { StagedFile, Tree } from './editmodel.js';
import type { FileMeta } from './filemeta.js';

export interface MenuState {
  sel: DeskItem[];
  items: DeskItem[];
  canEdit: boolean;
  hasClip: boolean;
  view: DeskView;
  sort: SortKey;
  staged: Tree;
  canEditText(entry: StagedFile | undefined): boolean | undefined;
  ctx: FileDesktopContext;
}
export interface DeskCommands {
  newFolder(inDir?: string): void;
  newTextFile(inDir?: string): void;
  pasteInto(dir?: string): void;
  selectAll(): void;
  setView(view: DeskView): void;
  setSort(sort: SortKey): void;
  openInfo(paths: string[]): void;
  targets(): string[];
  copyToClip(mode: 'cut' | 'copy'): void;
  movePicker(): void;
  duplicate(): void;
  removeSelected(): void;
  open(item: DeskItem): void;
  editText(path: string): void;
  download(path: string): void;
  startRename(path: string): void;
  fail(err: unknown): void;
}

const menuItem = (label: string, onclick: () => unknown, extra: Partial<MenuAction> = {}): MenuAction => ({ label, onclick, ...extra });

/**
 * s: { sel, items, canEdit, hasClip, view, sort, staged, canEditText(entry), ctx }
 *    sel/items: the selected and all shown items; ctx: the desktop's context (dir, upload,
 *    meta, eraseFrom).
 * act: the desktop's commands (newFolder, newTextFile, pasteInto, selectAll, setView, setSort,
 *    openInfo, targets, copyToClip, movePicker, duplicate, removeSelected, open, editText,
 *    download, startRename, fail).
 */
export function fileMenuItems(s: MenuState, act: DeskCommands): (MenuEntry | false | null | undefined)[] {
  const { sel, ctx } = s;
  const edit = (it: MenuAction) => ({ ...it, disabled: !s.canEdit });
  if (!sel.length) return emptySpaceMenu(s, act);
  if (sel.length > 1) {
    return [{ heading: `${sel.length} items` },
      edit(menuItem('Cut', () => act.copyToClip('cut'), { hint: KEYS.cut })),
      menuItem('Copy', () => act.copyToClip('copy'), { hint: KEYS.copy }),
      edit(menuItem('Move to…', act.movePicker)),
      edit(menuItem('Duplicate', act.duplicate, { hint: KEYS.dup })),
      { sep: true },
      edit(menuItem('Delete', act.removeSelected, { hint: KEYS.del, danger: true })),
      { sep: true },
      menuItem('Get info', () => act.openInfo(act.targets()), { hint: KEYS.info })];
  }

  const one = sel[0];
  const out: (MenuEntry | false | null | undefined)[] = [menuItem('Open', () => act.open(one), { hint: KEYS.open })];
  if (!one.isDir) {
    if (s.canEditText(s.staged.files.get(one.path))) out.push(menuItem('Edit text…', () => act.editText(one.path)));
    if (one.origin) out.push(menuItem('Download', () => act.download(one.path)));
  }
  // Only a folder the saved version already has: one made or moved in this session has no zip yet.
  if (one.isDir && one.state === '') out.push(menuItem('Download as .zip', () => act.download(one.path)));
  if (one.isDir && s.canEdit) {
    out.push(menuItem('New folder inside', () => act.newFolder(one.path)),
      menuItem('New text file inside', () => act.newTextFile(one.path)),
      ctx.upload && menuItem('Upload into…', () => ctx.upload!(one.path)),
      menuItem('Paste into', () => act.pasteInto(one.path), { hint: KEYS.paste, disabled: !s.hasClip }));
  }
  if (!one.isDir && one.hash && ctx.meta) out.push(...labelItems(ctx.meta, one.hash, act.fail));
  out.push({ sep: true },
    edit(menuItem('Rename', () => act.startRename(one.path), { hint: KEYS.rename })),
    edit(menuItem('Duplicate', act.duplicate, { hint: KEYS.dup })),
    edit(menuItem('Cut', () => act.copyToClip('cut'), { hint: KEYS.cut })),
    menuItem('Copy', () => act.copyToClip('copy'), { hint: KEYS.copy }),
    edit(menuItem('Move to…', act.movePicker)),
    { sep: true },
    edit(menuItem('Delete', act.removeSelected, { hint: KEYS.del, danger: true })));
  if (ctx.eraseFrom) out.push(menuItem('Erase from all versions…', () => ctx.eraseFrom!(one.path, one.isDir), { danger: true }));
  out.push({ sep: true }, menuItem('Get info', () => act.openInfo([one.path]), { hint: KEYS.info }));
  return out;
}

/** Right-click on empty space: make things, paste, select all, view and sort. */
function emptySpaceMenu(s: MenuState, act: DeskCommands) {
  const out: (MenuEntry | false | null | undefined)[] = [];
  if (s.canEdit) {
    out.push(
      menuItem('New folder', () => act.newFolder()),
      menuItem('New text file', () => act.newTextFile()),
      s.ctx.upload && menuItem('Upload here…', () => s.ctx.upload!(s.ctx.dir)),
      { sep: true },
      menuItem('Paste', () => act.pasteInto(), { hint: KEYS.paste, disabled: !s.hasClip }),
      { sep: true });
  }
  out.push(
    menuItem('Select all', act.selectAll, { hint: KEYS.all, disabled: !s.items.length }),
    { sep: true },
    { heading: 'View' },
    menuItem('as icons', () => act.setView('icons'), { checked: s.view === 'icons' }),
    menuItem('as list', () => act.setView('list'), { checked: s.view === 'list' }),
    { heading: 'Sort by' },
    ...(['name', 'size', 'kind'] as SortKey[]).map((k) => menuItem(k, () => act.setSort(k), { checked: s.sort === k })),
    { sep: true },
    menuItem('Get info', () => act.openInfo([s.ctx.dir]), { hint: KEYS.info }));
  return out;
}

/** Favorite and color label, for a file with content. */
function labelItems(meta: FileMeta, hash: string, fail: (err: unknown) => void) {
  const out: MenuEntry[] = [{ sep: true },
    menuItem(meta.isFavorite(hash) ? '★ Remove favorite' : '☆ Favorite', () => meta.setFavorite(hash, !meta.isFavorite(hash)).catch(fail))];
  if (meta.data.can_label) {
    const cur = meta.label(hash);
    out.push({ heading: 'Label' },
      menuItem('none', () => meta.setLabel(hash, null).catch(fail), { checked: !cur }),
      ...meta.data.colors.map((c) => menuItem(c, () => meta.setLabel(hash, c).catch(fail), { checked: cur === c, swatch: c })));
  }
  return out;
}
