// The parts of the upload dialog that are only a picture of some data: no state of their own.
import { h } from './dom.js';
import { ApiError, post } from './api.js';
import type { UploadItem, UploadState, NamePlan } from './upload.js';
import type { UploadSummary } from './model.js';

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

export const radio = (name: string, value: string, label: string, hint: string, checked: boolean, onchange: (value: string) => void) => h('label', { class: 'radio' },
  h('input', { type: 'radio', name, value, checked, onchange: () => onchange(value) }),
  h('span', null, h('strong', null, label), h('br'), h('span', { class: 'muted' }, hint)));

/** What the person is asked when some names can't exist on every platform: rename them, or leave them out. */
export function nameChoiceView(plan: NamePlan, choice: string, onChange: (value: string) => void) {
  const n = plan.bad.length;
  const renames = plan.renames.slice(0, 12).map((r) => h('li', null, `${r.from}`, h('br'), h('span', { class: 'muted' }, `\u2192 ${r.to}`),
    r.files > 1 && h('span', { class: 'muted' }, ` (${r.files} files)`)));
  return [
    h('legend', null, `${plural(plan.renames.length, 'name')} can\u2019t exist on Windows`),
    h('p', { class: 'muted' }, `${plural(n, 'file')} affected. Projects must stay usable on every platform, so these need to change or be left out.`),
    radio('names', 'rename', 'Rename them', 'Keeps every file. Bad characters become \u201C_\u201D and trailing dots or spaces are dropped (listed below).', choice === 'rename', onChange),
    radio('names', 'skip', `Leave out these ${plural(n, 'file')}`, 'They are not uploaded. Everything else is.', choice === 'skip', onChange),
    h('details', null, h('summary', null, 'Show the names'),
      h('ul', { class: 'mini-list' }, renames, plan.renames.length > 12 && h('li', { class: 'muted' }, `\u2026and ${plan.renames.length - 12} more`))),
  ];
}

/** Applies the name choice to the queue just before uploading, and notes what it did. */
export function applyNameChoice(state: UploadState, choice: string) {
  const plan = state.namePlan;
  if (!plan || !plan.bad.length) return;
  if (choice === 'skip') {
    const drop = new Set(plan.bad.map((i) => i.path));
    state.queue = state.queue.filter((q) => !drop.has(q.path));
    state.nameNote = `${plural(drop.size, 'file')} left out (names Windows can\u2019t have)`;
  } else {
    state.queue = state.queue.map((q) => (plan.fixed.has(q.path) ? { ...q, path: plan.fixed.get(q.path)! } : q));
    state.nameNote = `${plural(plan.renames.length, 'name')} renamed to work on Windows`;
  }
  state.namePlan = null;
}

/**
 * Files that didn't arrive get their own box, apart from names to fix, with a way to send just
 * those again or to drop the whole upload. Nothing that did arrive is sent twice, unless the node
 * lost the upload (a restart), when a retry starts a fresh one.
 */
export function failuresView(state: UploadState, onRetry: () => void, onDiscard: () => void) {
  const n = state.failures.length;
  return h('div', { class: 'error-box' },
    h('strong', null, state.lost ? 'The node lost this upload' : `${plural(n, 'file')} didn\u2019t upload`),
    h('p', { class: 'muted' }, state.lost
      ? 'it probably restarted part way through. nothing was saved. uploading again sends everything from the start.'
      : 'the connection dropped or the node had a problem. everything else arrived; retrying sends only these.'),
    !state.lost && h('ul', { class: 'mini-list' }, state.failures.slice(0, 30).map((f) => h('li', null, `${f.item.path}: ${f.message}`)),
      n > 30 && h('li', null, `\u2026and ${n - 30} more`)),
    h('div', { class: 'row' },
      h('button', { type: 'button', class: 'button', onclick: onDiscard }, 'discard this upload'),
      h('button', { type: 'button', class: 'button primary', onclick: onRetry }, state.lost ? 'upload again' : `retry ${plural(n, 'file')}`)));
}

function list(title: string, names: string[], total: number) {
  if (!total) return null;
  return h('details', null, h('summary', null, `${title} (${total})`),
    h('ul', { class: 'mini-list' }, names.map((n) => h('li', null, n)), total > names.length && h('li', { class: 'muted' }, `…and ${total - names.length} more`)));
}

/** What saving would change, and what stops it. */
export function summaryView(s: UploadSummary) {
  const parts: string[] = [];
  if (s.added) parts.push(`${s.added} new`);
  if (s.modified) parts.push(`${s.modified} changed`);
  if (s.removed) parts.push(`${s.removed} removed`);
  if (s.unchanged) parts.push(`${s.unchanged} unchanged`);
  // Build through h(): Element.append(null) would add the literal text "null".
  const view = [h('div', null,
    h('p', { class: 'summary-line' }, parts.length ? parts.join(' · ') : 'Nothing to upload yet'),
    s.stripped_root && h('p', { class: 'muted' }, `using the contents of “${s.stripped_root}”.`),
    s.skipped ? h('p', { class: 'muted' }, `${plural(s.skipped, 'junk file')} skipped (.DS_Store, Backup folders, …).`) : null,
    list('New files', s.examples.added, s.added),
    list('Changed files', s.examples.modified, s.modified),
    list('Removed files', s.examples.removed, s.removed),
    s.warnings.map((w) => h('p', { class: 'muted' }, w)))];
  const issues = s.problems;
  if (issues.length) {
    view.push(h('div', { class: 'error-box' },
      h('strong', null, 'This can’t be saved yet'),
      h('p', { class: 'muted' }, 'rename these on your computer (they can’t exist on every platform) and upload again.'),
      h('ul', { class: 'mini-list' }, issues.slice(0, 30).map((p) => h('li', null, p)), issues.length > 30 && h('li', null, `…and ${issues.length - 30} more`))));
  } else if (!s.can_commit && s.files) {
    view.push(h('p', { class: 'muted' }, 'this matches the current version exactly, so there is nothing to save.'));
  }
  return view;
}

/** Creates the project, adding " 2", " 3"... when the name is taken. Resolves with the name it got. */
export async function createProjectNamed(base: string) {
  if (!base) throw new ApiError(400, 'give the project a name');
  for (let n = 1; n <= 50; n++) {
    const name = n === 1 ? base : `${base} ${n}`;
    try {
      await post('/api/projects', { name });
      return name;
    } catch (err) {
      if (!(err instanceof ApiError && err.status === 409)) throw err;
    }
  }
  throw new ApiError(409, 'too many projects with that name; pick another');
}

export type { UploadItem };
