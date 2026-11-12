// The "Move to…" dialog: pick a folder of the version for the selected items.
import { h } from './dom.js';
import { baseName, within } from './editmodel.js';
import { byName } from './deskutil.js';
import type { Tree } from './editmodel.js';

/** Asks where `paths` should go (never into themselves) and calls `onPick(folder)`. */
export function pickFolder(staged: Tree, paths: string[], onPick: (folder: string) => void) {
  const folders = ['', ...[...staged.allDirs()].sort(byName)]
    .filter((d) => !paths.some((p) => d === p || within(d, p)));
  let choice: string | null = null;
  const error = h('p', { class: 'error', role: 'alert' });
  const list = h('div', { class: 'folder-pick', role: 'radiogroup', 'aria-label': 'Folder' }, folders.map((d) => {
    const depth = d ? d.split('/').length : 0;
    const input = h('input', { type: 'radio', name: 'dest', value: d, onchange: () => { choice = d; } });
    const row = h('label', { class: 'radio pick' }, input, d ? baseName(d) : 'top level (root)');
    row.style.paddingLeft = `${depth * 1.2}rem`; // set from script: the page's CSP forbids style attributes
    return row;
  }));
  const ok = h('button', { type: 'submit', class: 'button primary' }, 'move here');
  const dialog: HTMLDialogElement = h('dialog', null, h('form', { method: 'dialog', class: 'stack', onsubmit: (e) => {
    e.preventDefault();
    if (choice === null) { error.textContent = 'pick a folder.'; return; }
    dialog.close();
    onPick(choice);
  } },
  h('h2', null, paths.length === 1 ? `Move “${baseName(paths[0])}” to…` : `Move ${paths.length} items to…`),
  list, error,
  h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), ok)));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}
