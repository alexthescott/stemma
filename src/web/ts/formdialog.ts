import { h, whenClosed } from './dom.js';
import type { Kid } from './dom.js';
import { errorText } from './util.js';

/** Throw this from `submit` to put a message of your own in the dialog; any other error shows the
 *  server's words (an `ApiError`) or a plain fallback. */
export class FormError extends Error {}

export interface FormDialogOptions {
  title: Kid;
  /** Everything between the title and the error line. */
  body: Kid[];
  /** The submit button's label; leave it out for a dialog that only has "cancel". */
  ok?: string;
  /** Classes of the submit button; `button primary` unless it deletes something. */
  okClass?: string;
  /** The other button's label; `cancel` unless closing loses nothing. */
  cancel?: string;
  className?: string;
  /** Focused (and selected, if text) once the dialog is open. */
  focus?: HTMLInputElement;
  /** False keeps the submit button off, for "type the name to confirm". Call `refresh()` when what it reads changes. */
  canSubmit?: () => boolean;
  /** Runs on submit with the button off. Throw to show the message and keep the dialog open;
   *  call `close()` when it is done. */
  submit: (close: () => void) => Promise<unknown> | unknown;
}

export interface FormDialog {
  dialog: HTMLDialogElement;
  error: HTMLElement;
  ok: HTMLButtonElement | null;
  close: () => void;
  /** Re-reads `canSubmit`. */
  refresh: () => void;
}

/** A modal form: title, body, an error line, and cancel / submit buttons. The one place that
 *  clears the error, keeps the button off while the request runs, and shows what went wrong. */
export function formDialog(o: FormDialogOptions): FormDialog {
  const error = h('p', { class: 'error', role: 'alert' });
  const canSubmit = o.canSubmit ?? (() => true);
  const ok = o.ok ? h('button', { type: 'submit', class: o.okClass ?? 'button primary' }, o.ok) : null;
  const refresh = () => { if (ok) ok.disabled = !canSubmit(); };
  const close = () => dialog.close();
  const dialog: HTMLDialogElement = h('dialog', o.className ? { class: o.className } : null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e: Event) => {
    e.preventDefault();
    if (!canSubmit()) return;
    error.textContent = '';
    if (ok) ok.disabled = true;
    try {
      await o.submit(close);
    } catch (err) {
      error.textContent = err instanceof FormError ? err.message : errorText(err);
    }
    if (dialog.open) refresh();
  } },
    h('h2', null, o.title),
    ...o.body,
    error,
    h('div', { class: 'row end' },
      h('button', { type: 'button', class: 'button', onclick: close }, o.cancel ?? 'cancel'),
      ok)));
  refresh();
  whenClosed(dialog);
  document.body.append(dialog);
  dialog.showModal();
  o.focus?.focus();
  if (o.focus?.type === 'text') o.focus.select();
  return { dialog, error, ok, close, refresh };
}
