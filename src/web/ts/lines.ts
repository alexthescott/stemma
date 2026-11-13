// Deleting a line and bringing it back. A deleted line is only hidden for 14 days: no version or
// file is removed, and a line that held versions nobody else has asks for its name first.
import { h, clear, fmtDate } from './dom.js';
import { get, post, lineUrls, ApiError } from './api.js';
import type { DeletedLine, ProjectLine } from './model.js';

const message = (err: unknown) => (err instanceof ApiError ? err.message : 'something went wrong');
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** "merged into main", "3 ahead": what a line is relative to the others, or '' if nothing to say.
 *  main is what the others are measured against, so it gets no note: "main · 15 ahead" would only
 *  count versions that copies of other nodes' lines have not caught up with. */
export function lineNote(l: Pick<ProjectLine, 'name' | 'merged_into' | 'only_here'>): string {
  if (l.name === 'main') return '';
  if (l.merged_into) return `merged into ${l.merged_into}`;
  return l.only_here ? `${l.only_here} ahead` : '';
}

/** Whether the viewer may delete this line, and if not, why not. */
export function canDeleteLine(access: string, me: string, l: ProjectLine): { ok: boolean; why: string } {
  if (l.name === 'main') return { ok: false, why: 'main cannot be deleted' };
  if (l.remote) return { ok: false, why: 'this is a copy of another node’s line' };
  if (access === 'owner') return { ok: true, why: '' };
  if (access === 'editor' && l.name === me) {
    return l.merged_into ? { ok: true, why: '' } : { ok: false, why: 'merge your line first, or ask an owner' };
  }
  return { ok: false, why: 'ask an owner' };
}

/** "deleted line X · undo": stays on screen for a while, above whatever page is shown, so a delete
 * that was a slip can be taken back. `lines` are restored together. */
export function showUndoToast(project: string, lines: string[]) {
  document.querySelector('.undo-toast')?.remove();
  const text = lines.length === 1 ? `deleted line \u201c${lines[0]}\u201d` : `deleted ${lines.length} lines`;
  const msg = h('span', null, text, ' \u00b7 restorable for 14 days');
  const toast: HTMLDivElement = h('div', { class: 'undo-toast', role: 'status' }, msg,
    h('button', { type: 'button', class: 'button small', onclick: async () => {
      try {
        for (const l of lines) await post(lineUrls.restore(project), { line: l });
        toast.remove();
        window.dispatchEvent(new HashChangeEvent('hashchange')); // redraw the page behind with the line back
      } catch (err) { msg.textContent = message(err); }
    } }, 'undo'),
    h('button', { type: 'button', class: 'button small', 'aria-label': 'dismiss', onclick: () => toast.remove() }, '\u00d7'));
  document.body.append(toast);
  setTimeout(() => toast.remove(), 20_000);
}

export interface TidyOptions { project: string; lines: ProjectLine[]; onDone: (gone: string[]) => void }

/** Every line already merged into another, with the ones to delete ticked. Nothing is lost by it. */
export function openTidyDialog({ project, lines, onDone }: TidyOptions) {
  const error = h('p', { class: 'error', role: 'alert' });
  const boxes = lines.map((l) => ({ l, box: h('input', { type: 'checkbox', checked: true }) }));
  const go = h('button', { type: 'button', class: 'button primary' }, 'delete ticked lines');
  const dialog: HTMLDialogElement = h('dialog', { class: 'wide line-dialog' }, h('div', { class: 'stack' },
    h('h2', null, 'Tidy up merged lines'),
    h('p', { class: 'muted' }, 'every version on these lines is also in another line, so nothing is lost. they stay restorable for 14 days.'),
    ...boxes.map(({ l, box }) => h('label', { class: 'radio compact' }, box, h('span', null, h('strong', null, l.name), ` \u00b7 merged into ${l.merged_into}`))),
    error,
    h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), go)));
  go.addEventListener('click', async () => {
    go.disabled = true;
    const gone: string[] = [];
    try {
      for (const { l, box } of boxes) {
        if (!box.checked) continue;
        await post(lineUrls.remove(project), { line: l.name });
        gone.push(l.name);
      }
      dialog.close();
      if (gone.length) showUndoToast(project, gone);
      onDone(gone);
    } catch (err) {
      error.textContent = message(err);
      go.disabled = false;
      if (gone.length) onDone(gone);
    }
  });
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}

export interface DeleteLineOptions { project: string; line: ProjectLine; followers?: string[]; onDone: (gone: string) => void }

export function openDeleteLineDialog({ project, line, onDone }: DeleteLineOptions) {
  const holds = line.only_here || 0;
  const error = h('p', { class: 'error', role: 'alert' });
  const typed = h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Line name', placeholder: line.name });
  const go = h('button', { type: 'submit', class: 'button primary', disabled: holds > 0 }, 'delete line');
  typed.addEventListener('input', () => { go.disabled = typed.value !== line.name; });
  const dialog: HTMLDialogElement = h('dialog', { class: 'line-dialog' }, h('form', { class: 'stack', method: 'dialog', onsubmit: async (e: Event) => {
    e.preventDefault();
    go.disabled = true;
    error.textContent = '';
    try {
      await post(lineUrls.remove(project), { line: line.name, confirm: holds ? typed.value : undefined });
      dialog.close();
      showUndoToast(project, [line.name]);
      onDone(line.name);
    } catch (err) { error.textContent = message(err); go.disabled = holds > 0 && typed.value !== line.name; }
  } },
    h('h2', null, `Delete line “${line.name}”?`),
    holds
      ? h('div', { class: 'callout' }, h('strong', null, `${plural(holds, 'version')} ${holds === 1 ? 'is' : 'are'} in no other line.`),
        h('p', null, 'you can restore the line for 14 days from “deleted lines”. after that the line is gone for good; the versions stay on the node until its storage is cleaned up.'))
      : h('p', null, line.merged_into
        ? `Every version is in ${line.merged_into}. Nothing is lost.`
        : 'No version is lost. You can restore the line for 14 days.'),
    h('p', { class: 'muted' }, 'folders that follow this line keep all their files. they will show “line gone”.'),
    holds ? h('label', null, 'Type the line name to confirm', typed) : null,
    error,
    h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), go)));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}

const daysLeft = (s: number) => {
  const d = Math.ceil(s / 86_400);
  return d <= 1 ? 'less than a day left' : `${d} days left`;
};

export function openDeletedLinesDialog({ project, onDone }: { project: string; onDone: (restored?: string) => void }) {
  const list = h('div', { class: 'stack' }, h('p', { class: 'muted' }, 'loading…'));
  const error = h('p', { class: 'error', role: 'alert' });
  const dialog: HTMLDialogElement = h('dialog', { class: 'wide line-dialog' }, h('div', { class: 'stack' },
    h('h2', null, 'Deleted lines'),
    h('p', { class: 'muted' }, 'kept for 14 days, then removed. deleting a line never deletes versions or files.'),
    list, error,
    h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'close'))));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();

  async function act(url: string, line: string, as?: string) {
    error.textContent = '';
    try {
      await post(url, { line, as });
      await load();
      onDone();
    } catch (err) {
      if (url === lineUrls.restore(project) && err instanceof ApiError && err.status === 409) {
        const other = prompt(`A line called “${line}” exists again. Restore it as:`, `${line}-restored`);
        if (other) await act(url, line, other);
      } else error.textContent = message(err);
    }
  }

  const row = (d: DeletedLine) => h('div', { class: 'deleted-line' },
    h('div', null,
      h('strong', null, d.name), ' ',
      d.merged_into ? h('span', { class: 'badge' }, `merged into ${d.merged_into}`) : null,
      d.only_here ? h('span', { class: 'badge warn' }, `${plural(d.only_here, 'version')} only here`) : null,
      h('div', { class: 'muted' }, `deleted ${fmtDate(d.deleted_at)} by ${d.deleted_by} · ${daysLeft(d.seconds_left)}`)),
    h('div', { class: 'row wrap' },
      h('button', { type: 'button', class: 'button primary small', onclick: () => act(lineUrls.restore(project), d.name) }, 'restore'),
      h('button', { type: 'button', class: 'button small', onclick: () => {
        if (confirm(`remove “${d.name}” now instead of in ${daysLeft(d.seconds_left).replace(' left', '')}? no version or file is deleted; only the line.`)) act(lineUrls.purge(project), d.name);
      } }, 'delete permanently…')));

  async function load() {
    try {
      const { lines } = await get<{ lines: DeletedLine[] }>(lineUrls.deleted(project));
      clear(list);
      list.append(...(lines.length ? lines.map(row) : [h('p', null, 'no deleted lines.')]));
    } catch (err) { clear(list); error.textContent = message(err); }
  }
  load();
}
