// The "N changes not saved yet" bar above the file desktop: undo, discard, and save as a version.
import { h, clear } from './dom.js';
import { post, urls, ApiError } from './api.js';
import { closeMenu } from './contextmenu.js';
import { describeOp } from './editmodel.js';
import { KEYS, plural } from './deskutil.js';
import type { PendingChanges } from './editmodel.js';
import type { SavedEdit } from './model.js';
import { errorText } from './util.js';

export interface EditTarget { line: string; base: string; createFrom: string | null; saved(line?: string): void }

/**
 * Redraws the bar into `box` (empty when nothing is pending).
 * pending: the shared pending changes; edit: { line, base, createFrom, saved(line) }.
 */
export function drawPendingBar(box: HTMLElement, { pending, project, edit }: { pending: PendingChanges; project: string; edit: EditTarget | null }) {
  clear(box);
  const ops = pending.ops;
  if (!ops.length) return;
  const message = h('input', {
    type: 'text', class: 'bar-message', maxlength: 200, autocomplete: 'off', value: pending.message,
    placeholder: 'Describe this version (optional)', 'aria-label': 'Version message',
  });
  message.addEventListener('input', () => { pending.message = message.value; });
  const err = h('p', { class: 'error', role: 'alert' });
  const saveBtn = h('button', { type: 'button', class: 'button primary small' }, 'save version');
  const undoBtn = h('button', { type: 'button', class: 'button small', title: `Undo the last change (${KEYS.undo})` }, 'undo');
  const dropBtn = h('button', { type: 'button', class: 'button small' }, 'discard all');
  undoBtn.addEventListener('click', () => pending.set(ops.slice(0, -1)));
  dropBtn.addEventListener('click', () => {
    if (ops.length < 3 || confirm(`discard ${ops.length} pending changes?`)) { pending.clear(); closeMenu(); }
  });
  saveBtn.addEventListener('click', async () => {
    err.textContent = '';
    saveBtn.disabled = true;
    try {
      const r = await post<SavedEdit>(urls.edit(project), {
        line: edit!.line, base: edit!.base, create_from: edit!.createFrom,
        message: pending.message.trim() || undefined, ops: pending.ops,
      });
      pending.clear();
      edit!.saved(r.line);
    } catch (e) {
      err.textContent = e instanceof ApiError && e.status === 409
        ? `${e.message}. Discard your changes to see the newest version, or copy what you need first.`
        : errorText(e, 'could not save.');
      saveBtn.disabled = false;
    }
  });
  message.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); saveBtn.click(); } });
  box.append(h('section', { class: 'pending-bar', 'aria-label': 'Pending changes' },
    h('div', { class: 'bar-row' },
      h('strong', null, `${plural(ops.length, 'change')} not saved yet`),
      h('span', { class: 'spacer' }), undoBtn, dropBtn),
    h('details', { class: 'bar-list' },
      h('summary', null, 'what will be saved'),
      h('ol', null, ops.map((o) => h('li', null, describeOp(o))))),
    h('div', { class: 'bar-row' }, message, saveBtn),
    err));
}
