import { KEYS } from './deskutil.js';
import type { MenuAction, MenuEntry } from './contextmenu.js';
import type { DeskItem, DeskView, SortKey } from './deskplan.js';
import type { FileDesktopContext } from './desktop.js';
import type { StagedFile, Tree } from './editmodel.js';
import type { FileMeta } from './filemeta.js';
import { CONVERT_FORMATS, alreadyIs, convertible } from './convert.js';
import type { ConvertFormat } from './convert.js';

export interface MenuState {
  sel: DeskItem[];
  items: DeskItem[];
  canEdit: boolean;
  hasClip: boolean;
  view: DeskView;
  sort: SortKey;
  /** The sorts offered: name, plus whatever the view shows. */
  sortKeys: SortKey[];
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
  convert(item: DeskItem, format: ConvertFormat): void;
  fail(err: unknown): void;
}

const menuItem = (label: string, onclick: () => unknown, extra: Partial<MenuAction> = {}): MenuAction => ({ label, onclick, ...extra });

export function fileMenuItems(s: MenuState, act: DeskCommands): (MenuEntry | false | null | undefined)[] {
  const { sel, ctx } = s;
  const edit = (it: MenuAction) => ({ ...it, disabled: !s.canEdit });
  if (!sel.length) return emptySpaceMenu(s, act);
  if (sel.length > 1) {
    return [{ heading: `${sel.length} items` },
      edit(menuItem('Cut', () => act.copyToClip('cut'), { hint: KEYS.cut })),
      menuItem('copy', () => act.copyToClip('copy'), { hint: KEYS.copy }),
      edit(menuItem('move to…', act.movePicker)),
      edit(menuItem('duplicate', act.duplicate, { hint: KEYS.dup })),
      { sep: true },
      edit(menuItem('Delete', act.removeSelected, { hint: KEYS.del, danger: true })),
      { sep: true },
      menuItem('get info', () => act.openInfo(act.targets()), { hint: KEYS.info })];
  }

  const one = sel[0];
  const out: (MenuEntry | false | null | undefined)[] = [menuItem('open', () => act.open(one), { hint: KEYS.open })];
  if (!one.isDir) {
    if (s.canEditText(s.staged.files.get(one.path))) out.push(menuItem('edit text…', () => act.editText(one.path)));
    if (one.origin) out.push(menuItem('download', () => act.download(one.path)));
    // From the saved file, so not one with a pending text edit.
    if (one.origin && one.state !== 'edited' && convertible(one.kind, one.origin)) {
      out.push(...CONVERT_FORMATS.filter((f) => !alreadyIs(one.origin!, f)).map((f) => menuItem(`convert to ${f}…`, () => act.convert(one, f))));
    }
  }
  // Only a folder the saved version already has: one made or moved in this session has no zip yet.
  if (one.isDir && one.state === '') out.push(menuItem('download as .zip', () => act.download(one.path)));
  if (one.isDir && s.canEdit) {
    out.push(menuItem('new folder inside', () => act.newFolder(one.path)),
      menuItem('new text file inside', () => act.newTextFile(one.path)),
      ctx.upload && menuItem('upload into…', () => ctx.upload!(one.path)),
      menuItem('paste into', () => act.pasteInto(one.path), { hint: KEYS.paste, disabled: !s.hasClip }));
  }
  if (!one.isDir && one.hash && ctx.meta) out.push(...labelItems(ctx.meta, one.hash, act.fail));
  out.push({ sep: true },
    edit(menuItem('rename', () => act.startRename(one.path), { hint: KEYS.rename })),
    edit(menuItem('duplicate', act.duplicate, { hint: KEYS.dup })),
    edit(menuItem('Cut', () => act.copyToClip('cut'), { hint: KEYS.cut })),
    menuItem('copy', () => act.copyToClip('copy'), { hint: KEYS.copy }),
    edit(menuItem('move to…', act.movePicker)),
    { sep: true },
    edit(menuItem('Delete', act.removeSelected, { hint: KEYS.del, danger: true })));
  if (ctx.eraseFrom) out.push(menuItem('erase from all versions…', () => ctx.eraseFrom!(one.path, one.isDir), { danger: true }));
  out.push({ sep: true }, menuItem('get info', () => act.openInfo([one.path]), { hint: KEYS.info }));
  return out;
}

function emptySpaceMenu(s: MenuState, act: DeskCommands) {
  const out: (MenuEntry | false | null | undefined)[] = [];
  if (s.canEdit) {
    out.push(
      menuItem('new folder', () => act.newFolder()),
      menuItem('new text file', () => act.newTextFile()),
      s.ctx.upload && menuItem('upload here…', () => s.ctx.upload!(s.ctx.dir)),
      { sep: true },
      menuItem('paste', () => act.pasteInto(), { hint: KEYS.paste, disabled: !s.hasClip }),
      { sep: true });
  }
  out.push(
    menuItem('select all', act.selectAll, { hint: KEYS.all, disabled: !s.items.length }),
    { sep: true },
    { heading: 'view' },
    menuItem('as icons', () => act.setView('icons'), { checked: s.view === 'icons' }),
    menuItem('as list', () => act.setView('list'), { checked: s.view === 'list' }),
    { heading: 'sort by' },
    ...s.sortKeys.map((k) => menuItem(k, () => act.setSort(k), { checked: s.sort === k })),
    { sep: true },
    menuItem('get info', () => act.openInfo([s.ctx.dir]), { hint: KEYS.info }));
  return out;
}

function labelItems(meta: FileMeta, hash: string, fail: (err: unknown) => void) {
  const out: MenuEntry[] = [{ sep: true },
    menuItem(meta.isFavorite(hash) ? '★ Remove favorite' : '☆ Favorite', () => meta.setFavorite(hash, !meta.isFavorite(hash)).catch(fail))];
  if (meta.data.can_label) {
    const cur = meta.label(hash);
    out.push({ heading: 'label' },
      menuItem('none', () => meta.setLabel(hash, null).catch(fail), { checked: !cur }),
      ...meta.data.colors.map((c) => menuItem(c, () => meta.setLabel(hash, c).catch(fail), { checked: cur === c, swatch: c })));
  }
  return out;
}
