// Deleting a line and bringing it back. A deleted line is only hidden for 14 days: no version or
// file is removed, and a line that held versions nobody else has asks for its name first.
import { h, clear, fmtDate } from './dom.js';
import { get, post, lineUrls, ApiError } from './api.js';
import type { DeletedLine, ProjectLine } from './model.js';

const message = (err: unknown) => (err instanceof ApiError ? err.message : 'Something went wrong');
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** "merged into main", "3 ahead": what a line is relative to the others, or '' if nothing to say. */
export function lineNote(l: Pick<ProjectLine, 'merged_into' | 'only_here'>): string {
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
      onDone(line.name);
    } catch (err) { error.textContent = message(err); go.disabled = holds > 0 && typed.value !== line.name; }
  } },
    h('h2', null, `Delete line “${line.name}”?`),
    holds
      ? h('div', { class: 'callout' }, h('strong', null, `${plural(holds, 'version')} ${holds === 1 ? 'is' : 'are'} in no other line.`),
        h('p', null, 'You can restore the line for 14 days from “deleted lines”. After that the line is gone for good; the versions stay on the node until its storage is cleaned up.'))
      : h('p', null, line.merged_into
        ? `Every version is in ${line.merged_into}. Nothing is lost.`
        : 'No version is lost. You can restore the line for 14 days.'),
    h('p', { class: 'muted' }, 'Folders that follow this line keep all their files. They will show “line gone”.'),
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
  const list = h('div', { class: 'stack' }, h('p', { class: 'muted' }, 'Loading…'));
  const error = h('p', { class: 'error', role: 'alert' });
  const dialog: HTMLDialogElement = h('dialog', { class: 'wide line-dialog' }, h('div', { class: 'stack' },
    h('h2', null, 'Deleted lines'),
    h('p', { class: 'muted' }, 'Kept for 14 days, then removed. Deleting a line never deletes versions or files.'),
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
        if (confirm(`Remove “${d.name}” now instead of in ${daysLeft(d.seconds_left).replace(' left', '')}? No version or file is deleted; only the line.`)) act(lineUrls.purge(project), d.name);
      } }, 'delete permanently…')));

  async function load() {
    try {
      const { lines } = await get<{ lines: DeletedLine[] }>(lineUrls.deleted(project));
      clear(list);
      list.append(...(lines.length ? lines.map(row) : [h('p', null, 'No deleted lines.')]));
    } catch (err) { clear(list); error.textContent = message(err); }
  }
  load();
}
