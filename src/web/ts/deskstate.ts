import type { EditOp, PendingChanges, Tree } from './editmodel.js';
import type { Clipboard, DeskView, DrawnItem, SortKey } from './deskplan.js';
import type { FileDesktopContext } from './desktop.js';

export interface DeskState {
  /** The version's files with the pending changes applied. */
  staged: Tree;
  view: DeskView;
  sort: SortKey;
  selected: Set<string>;
  /** Where shift-click and shift-arrow ranges start. */
  anchor: string | null;
  /** The item the keyboard is on. */
  current: string | null;
  /** Rebuilt together with the by-path map. */
  items: DrawnItem[];
  byPath: Map<string, DrawnItem>;
  /** What `paintSelection` last applied; null forces a full repaint (new elements). */
  painted: { sel: Set<string>; cut: Set<string>; tabStop: string | null | undefined } | null;
  renaming: { path: string; reopen?: string } | null;
  lastPointer: string;
  typed: string;
  typedAt: number;
}

/** What was cut or copied. Shared by every desktop on the page, so it survives moving into another folder. */
export const clipboard: { value: Clipboard | null } = { value: null };

export interface DeskServices {
  ctx: FileDesktopContext;
  project: string;
  line: string;
  canEdit: boolean;
  base: Tree;
  pending: PendingChanges;
  surface: HTMLElement;
  el: HTMLElement;
  flash(text: string, bad?: boolean): void;
  fail(err: unknown): void;
  commit(next: EditOp[], okText?: string): boolean;
  stage(...ops: EditOp[]): boolean;
  refuse(): void;
  itemOf(path: string): DrawnItem | undefined;
  selectedItems(): DrawnItem[];
  /** What a command applies to: the selection, minus anything inside another selected folder. */
  targets(): string[];
  select(paths: string[], opts?: { extend?: boolean; focus?: boolean }): void;
  paintSelection(): void;
  render(): void;
}

export type Desk = DeskState & DeskServices;
