// What one file desktop remembers while it is on the page. The parts of the desktop (rendering,
// commands, input) each read and change this one object instead of sharing a closure.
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
  /** The shown items, in display order, and the same by path (rebuilt together). */
  items: DrawnItem[];
  byPath: Map<string, DrawnItem>;
  /** What `paintSelection` last applied; null forces a full repaint (new elements). */
  painted: { sel: Set<string>; cut: Set<string>; tabStop: string | null | undefined } | null;
  renaming: { path: string; reopen?: string } | null;
  lastPointer: string;
  /** Letters typed to jump to a name, and when the last one came. */
  typed: string;
  typedAt: number;
}

/** What was cut or copied. Shared by every desktop on the page, so it survives moving into another folder. */
export const clipboard: { value: Clipboard | null } = { value: null };

/** What the parts of one desktop share besides its state: where it is, and the few things they all call. */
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
  /** Checks a new list of changes against the version; shows why not, or keeps it. */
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
