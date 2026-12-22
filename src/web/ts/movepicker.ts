import { h, byName } from './dom.js';
import { formDialog } from './formdialog.js';
import { FormError } from './util.js';
import { baseName, within } from './editmodel.js';
import type { Tree } from './editmodel.js';

/** Asks where `paths` should go (never into themselves) and calls `onPick(folder)`. */
export function pickFolder(staged: Tree, paths: string[], onPick: (folder: string) => void) {
  const folders = ['', ...[...staged.allDirs()].sort(byName)]
    .filter((d) => !paths.some((p) => d === p || within(d, p)));
  let choice: string | null = null;
  const list = h('div', { class: 'folder-pick', role: 'radiogroup', 'aria-label': 'Folder' }, folders.map((d) => {
    const depth = d ? d.split('/').length : 0;
    const input = h('input', { type: 'radio', name: 'dest', value: d, onchange: () => { choice = d; } });
    const row = h('label', { class: 'radio pick' }, input, d ? baseName(d) : 'top level (root)');
    row.style.paddingLeft = `${depth * 1.2}rem`; // set from script: the page's CSP forbids style attributes
    return row;
  }));
  formDialog({
    title: paths.length === 1 ? `move \u201C${baseName(paths[0])}\u201D to\u2026` : `move ${paths.length} items to\u2026`,
    ok: 'move here', body: [list],
    submit: (close) => {
      if (choice === null) throw new FormError('pick a folder.');
      close();
      onPick(choice);
    },
  });
}
