// Merge flow: bring another line's work into this one, in three calm steps.
//   1. preview: what comes in on its own, and how many files need a decision
//   2. decide: each file changed on both sides, shown side by side
//   3. done: the result, an undo, and an offer to tidy up the line that was merged
// Nothing changes until the person presses merge, and merge makes one new version.
// This file holds the dialog's state; mergeviews.ts draws each step.
import { h, clear } from './dom.js';
import { get, post, mergeUrls } from './api.js';
import type { MergePreview, MergeResult } from './model.js';
import { errorText } from './util.js';
import { btn, decideView, doneView, previewView } from './mergeviews.js';

export interface MergeOptions {
  project: string;
  into: string;
  lines: string[];
  from?: string;
  /** Whether the person may delete `line` once it has been merged (offered as a tidy-up). */
  deletable?: (line: string) => boolean;
  onDone?: (into: string) => void;
}

type Step = 'preview' | 'decide' | 'done';

export function openMergeDialog({ project, into, lines, from: preselect, deletable, onDone }: MergeOptions) {
  const sources = lines.filter((l) => l !== into);
  let step: Step = 'preview';
  let preview: MergePreview | null = null;
  let result: MergeResult | null = null;
  let current = 0; // the conflict being decided
  let undone: string | null = null; // the line the merged result was kept on, after an undo
  const choices = new Map<string, string>();

  const from = h('select', { 'aria-label': 'Merge from', onchange: () => load() }, sources.map((l) => h('option', { value: l, selected: l === preselect }, l)));
  const body = h('div', { class: 'stack merge-body' });
  const error = h('p', { class: 'error', role: 'alert' });
  const note = h('input', { type: 'text', 'aria-label': 'Message', placeholder: '' });
  const dialog: HTMLDialogElement = h('dialog', { class: 'wide merge-flow' }, h('div', { class: 'stack' }, body, error));
  dialog.addEventListener('close', () => {
    dialog.remove();
    if (result) onDone?.(into); // the page behind shows the merged line, however the dialog was left
  });
  document.body.append(dialog);
  dialog.showModal();

  const close = () => dialog.close();

  function render() {
    clear(body);
    error.textContent = '';
    if (!preview) { body.append(h('h2', null, `merge into “${into}”`), h('p', { class: 'muted' }, 'comparing…')); return; }
    const src = from.value;
    if (step === 'done') {
      body.append(...doneView({ project, src, into, result: result!, undone, canTidy: !!deletable?.(src) && !undone, onClose: close, onUndone: (savedAs) => { undone = savedAs; render(); } }));
    } else if (step === 'decide') {
      body.append(...decideView({
        project, pv: preview, src, into, current, choices, note,
        onPick: (path, value) => { choices.set(path, value); render(); },
        onGoto: (i) => { current = i; render(); },
        onBack: () => { step = 'preview'; render(); },
        onMerge: submit,
      }));
    } else {
      body.append(...previewView({ pv: preview, src, into, from, note, onClose: close, onMerge: submit, onReview: () => { step = 'decide'; current = 0; render(); } }));
    }
  }

  async function load() {
    preview = null; choices.clear(); step = 'preview';
    render();
    if (!from.value) { clear(body); body.append(h('p', null, 'there are no other lines to merge from.'), h('div', { class: 'row end' }, btn('close', close))); return; }
    try { preview = await get<MergePreview>(mergeUrls.preview(project, from.value, into)); render(); }
    catch (err) { clear(body); error.textContent = errorText(err); body.append(h('div', { class: 'row end' }, btn('close', close))); }
  }

  async function submit() {
    error.textContent = '';
    try {
      result = await post<MergeResult>(mergeUrls.merge(project), {
        from: from.value, into,
        message: note.value,
        resolutions: Object.fromEntries(choices),
      });
      step = 'done';
      render();
    } catch (err) {
      error.textContent = errorText(err);
    }
  }

  load();
}
