// Merge flow: bring another line's work into this one, in three calm steps.
//   1. preview: what comes in on its own, and how many files need a decision
//   2. decide: each file changed on both sides, shown side by side
//   3. done: the result, an undo, and an offer to tidy up the line that was merged
// Nothing changes until the person presses merge, and merge makes one new version.
import { h, clear, fmtBytes, shortId } from './dom.js';
import { get, post, mergeUrls, lineUrls, urls, ApiError } from './api.js';
import type { MergeConflict, MergePreview, MergeResult, MergeSide } from './model.js';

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

const message = (err: unknown) => (err instanceof ApiError ? err.message : 'something went wrong');
const KIND: Record<string, string> = { added: 'new', modified: 'changed', deleted: 'deleted' };
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;
const ext = (p: string) => (p.split('.').pop() || '').toLowerCase();
const IMAGE = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp']);
const AUDIO = new Set(['wav', 'mp3', 'flac', 'aif', 'aiff', 'ogg', 'm4a', 'aac', 'opus']);
const TEXT = new Set(['txt', 'md', 'markdown', 'json', 'csv', 'xml', 'yml', 'yaml', 'toml', 'log', 'cfg', 'ini']);
const TEXT_LIMIT = 64 * 1024;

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
  const btn = (label: string, onclick: () => unknown, cls = 'button', disabled = false) =>
    h('button', { type: 'button', class: cls, disabled, onclick }, label);
  const decided = () => preview!.conflicts.filter((c) => choices.has(c.path)).length;

  // ---- step 1: preview -------------------------------------------------------------------

  function renderPreview() {
    const pv = preview!;
    const src = from.value;
    const head = h('div', { class: 'stack' },
      h('h2', null, `Merge ${src} into ${into}`),
      h('p', { class: 'muted' }, `you are bringing ${src}’s work into ${into}. nothing changes until you merge, and the result is one new version on ${into}. ${src} stays exactly as it is.`),
      h('div', { class: 'row wrap' }, h('label', { class: 'picker' }, 'bring in work from ', from), h('span', null, 'into'), h('strong', { class: 'badge' }, into)));
    body.append(head);
    if (pv.state === 'up_to_date') {
      body.append(h('p', null, `“${into}” already has everything from “${src}”. Nothing to merge.`),
        h('div', { class: 'row end' }, btn('close', close)));
      return;
    }
    if (pv.state === 'fast_forward') {
      body.append(
        h('p', null, `“${into}” hasn’t changed since “${src}” branched off, so it can simply move forward to match it.`),
        h('p', { class: 'muted' }, 'no new version is created; the history stays a straight line.'),
        h('div', { class: 'row end' }, btn('cancel', close), btn('move forward', () => submit(), 'button primary')));
      return;
    }
    const need = pv.conflicts.length;
    body.append(
      h('div', { class: `merge-headline${need ? ' needs' : ''}` },
        h('span', { class: 'muted' }, 'what merging will do'),
        h('strong', null, need ? `${plural(need, 'file')} need${need === 1 ? 's' : ''} you` : 'nothing needs you'),
        h('span', null, `${plural(pv.auto.length, 'change')} from ${src} come${pv.auto.length === 1 ? 's' : ''} in on their own${need ? `; ${need === 1 ? 'one file was' : `${need} files were`} changed on both sides.` : '.'}`)),
      h('div', { class: 'merge-cols' },
        h('div', { class: 'merge-col' },
          h('h3', null, `comes in from ${src} · ${pv.auto.length}`),
          pv.auto.length
            ? h('ul', { class: 'mini-list' }, pv.auto.slice(0, 8).map((a) => h('li', null, `${a.path} `, h('span', { class: 'muted' }, KIND[a.kind])),
              ), pv.auto.length > 8 && h('li', { class: 'muted' }, `…and ${pv.auto.length - 8} more`))
            : h('p', { class: 'muted' }, 'nothing')),
        h('div', { class: `merge-col${need ? ' hot' : ''}` },
          h('h3', null, `needs you · ${need}`),
          need
            ? h('ul', { class: 'mini-list' }, pv.conflicts.map((c) => h('li', null, c.path)))
            : h('p', { class: 'muted' }, 'nothing'))),
      !pv.base ? h('p', { class: 'muted' }, 'these lines have no shared history, so every file present in both is compared directly.') : '',
    );
    if (need) {
      body.append(h('div', { class: 'row end' }, btn('cancel', close), btn(`review the ${plural(need, 'file')} →`, () => { step = 'decide'; current = 0; render(); }, 'button primary')));
    } else {
      note.placeholder = `Merge ${src} into ${into}`;
      body.append(h('label', null, 'Message (optional)', note),
        h('div', { class: 'row end' }, btn('cancel', close), btn('merge', () => submit(), 'button primary')));
    }
  }

  // ---- step 2: decide --------------------------------------------------------------------

  function sidePreview(ref: string, path: string, s: MergeSide | null | undefined): HTMLElement {
    if (!s) return h('p', { class: 'muted' }, `deleted on ${ref}`);
    const url = urls.file(project, ref, path);
    const meta = h('p', { class: 'muted' }, `${fmtBytes(s.size)}`);
    const e = ext(path);
    if (IMAGE.has(e)) return h('div', null, h('img', { class: 'merge-img', src: url, alt: `${path} on ${ref}` }), meta);
    if (AUDIO.has(e)) return h('div', null, h('audio', { controls: true, preload: 'none', src: url }), meta);
    if (TEXT.has(e) && s.size <= TEXT_LIMIT) {
      const pre = h('pre', { class: 'merge-text' }, 'loading…');
      fetch(url, { credentials: 'same-origin' }).then((r) => r.text()).then((t) => { pre.textContent = t; }).catch(() => { pre.textContent = '(cannot show this file)'; });
      return h('div', null, pre, meta);
    }
    return meta;
  }

  function renderDecide() {
    const pv = preview!;
    const src = from.value;
    const c = pv.conflicts[current];
    const radio = (value: string, label: string) => h('label', { class: 'radio compact' },
      h('input', { type: 'radio', name: 'pick', value, checked: choices.get(c.path) === value, onchange: () => { choices.set(c.path, value); render(); } }),
      h('strong', null, label));
    const card = (value: string, label: string, ref: string, s: MergeSide | null | undefined) =>
      h('div', { class: `merge-card${choices.get(c.path) === value ? ' picked' : ''}` }, radio(value, label), sidePreview(ref, c.path, s));
    const side = (s: MergeConflict['ours']) => s;
    const nav = h('div', { class: 'merge-nav' },
      h('strong', null, 'files that differ'),
      pv.conflicts.map((x, i) => h('button', {
        type: 'button', class: `merge-nav-item${i === current ? ' current' : ''}`,
        onclick: () => { current = i; render(); },
      }, `${choices.has(x.path) ? '✓' : i === current ? '▸' : '·'} ${x.path}`)),
      pv.auto.length ? h('span', { class: 'muted' }, `+ ${plural(pv.auto.length, 'change')} come in on their own`) : null);
    note.placeholder = `Merge ${src} into ${into}`;
    const ready = decided() === pv.conflicts.length;
    body.append(
      h('div', { class: 'row between wrap' }, h('h2', null, `Merge ${src} into ${into} · decide`),
        h('span', { class: 'badge' }, `${decided()} of ${pv.conflicts.length} decided`)),
      h('div', { class: 'merge-decide' },
        nav,
        h('div', { class: 'stack' },
          h('strong', null, c.path),
          h('p', { class: 'muted' }, `both sides changed this file after they split. pick what the merged version should hold.`),
          h('div', { class: 'merge-pair' },
            card('ours', `keep ${into}’s`, into, side(c.ours)),
            card('theirs', `take ${src}’s`, src, side(c.theirs))),
          c.ours && c.theirs ? h('div', { class: `merge-card both${choices.get(c.path) === 'both' ? ' picked' : ''}` }, radio('both', 'keep both'),
            h('p', { class: 'muted' }, `${into}’s stays where it is and ${src}’s is added beside it under another name. Nothing is lost.`)) : null)),
      h('div', { class: 'merge-foot' },
        h('label', null, 'Message', note),
        h('div', { class: 'row end' },
          btn('back', () => { step = 'preview'; render(); }),
          current < pv.conflicts.length - 1 && !ready ? btn('next file →', () => { current += 1; render(); }) : null,
          btn('merge →', () => submit(), 'button primary', !ready))));
  }

  // ---- step 3: done ----------------------------------------------------------------------

  function renderDone() {
    const r = result!;
    const src = from.value;
    const tidy = h('input', { type: 'checkbox', id: 'merge-tidy' });
    const canTidy = !!deletable?.(src) && !undone;
    const err2 = h('p', { class: 'error', role: 'alert' });
    const finish = async () => {
      if (tidy.checked) {
        try { await post(lineUrls.remove(project), { line: src }); }
        catch (e) { err2.textContent = message(e); return; }
      }
      close();
    };
    const undo = async () => {
      try {
        const out = await post<{ saved_as: string }>(lineUrls.undoMerge(project), { line: into, to: r.previous });
        undone = out.saved_as;
        render();
      } catch (e) { err2.textContent = message(e); }
    };
    if (undone) {
      body.append(
        h('div', { class: 'merge-headline' }, h('span', { class: 'muted' }, 'undone'), h('strong', null, `${into} is back at ${shortId(r.previous!)}`),
          h('span', null, `The merged result was kept on a line called “${undone}”, so you can look at it or merge it again.`)),
        h('div', { class: 'row end' }, btn('close', close, 'button primary')));
      return;
    }
    body.append(
      h('div', { class: 'merge-headline done' },
        h('span', { class: 'muted' }, r.fast_forward ? 'moved forward' : 'merged'),
        h('strong', null, `${src} is now in ${into}`),
        h('span', null, r.fast_forward
          ? `${into} now points at ${shortId(r.snapshot)}.`
          : `New version ${shortId(r.snapshot)}. It has two parents: where ${into} was, and where ${src} was.`)),
      canTidy ? h('div', { class: 'merge-card' },
        h('label', { class: 'radio compact' }, tidy, h('strong', null, `delete line “${src}” (restorable for 14 days)`)),
        h('p', { class: 'muted' }, `its work is all in ${into} now, so nothing is lost. left unticked, the line stays and keeps its “merged into ${into}” note. folders that follow ${src} can then follow ${into} in one step.`)) : '',
      r.previous ? h('div', { class: 'merge-card undo' }, h('strong', null, 'changed your mind?'),
        h('p', { class: 'muted' }, `put ${into} back at ${shortId(r.previous)}. the merged result isn’t deleted; it moves to a line of its own.`),
        btn(`move ${into} back to ${shortId(r.previous)}`, undo)) : '',
      err2,
      h('div', { class: 'row end' }, btn('done', finish, 'button primary')));
  }

  // ---- plumbing --------------------------------------------------------------------------

  function render() {
    clear(body);
    error.textContent = '';
    if (!preview) { body.append(h('h2', null, `merge into “${into}”`), h('p', { class: 'muted' }, 'comparing…')); return; }
    if (step === 'done') renderDone();
    else if (step === 'decide') renderDecide();
    else renderPreview();
  }

  async function load() {
    preview = null; choices.clear(); step = 'preview';
    render();
    if (!from.value) { clear(body); body.append(h('p', null, 'there are no other lines to merge from.'), h('div', { class: 'row end' }, btn('close', close))); return; }
    try { preview = await get<MergePreview>(mergeUrls.preview(project, from.value, into)); render(); }
    catch (err) { clear(body); error.textContent = message(err); body.append(h('div', { class: 'row end' }, btn('close', close))); }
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
      error.textContent = message(err);
    }
  }

  load();
}
