// What one file desktop remembers while it is on the page. The parts of the desktop (rendering,
// commands, input) each read and change this one object instead of sharing a closure.
import type { Tree } from './editmodel.js';
import type { Clipboard, DeskView, DrawnItem, SortKey } from './deskplan.js';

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
