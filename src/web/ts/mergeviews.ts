// What each step of the merge dialog looks like. Each view is a function of its data; the dialog
// (merge.ts) owns the state and says what the buttons do.
import { h, fmtBytes, shortId } from './dom.js';
import { post, lineUrls, urls } from './api.js';
import type { MergeConflict, MergePreview, MergeResult, MergeSide } from './model.js';
import { errorText } from './util.js';

const KIND: Record<string, string> = { added: 'new', modified: 'changed', deleted: 'deleted' };
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;
const ext = (p: string) => (p.split('.').pop() || '').toLowerCase();
const IMAGE = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp']);
const AUDIO = new Set(['wav', 'mp3', 'flac', 'aif', 'aiff', 'ogg', 'm4a', 'aac', 'opus']);
const TEXT = new Set(['txt', 'md', 'markdown', 'json', 'csv', 'xml', 'yml', 'yaml', 'toml', 'log', 'cfg', 'ini']);
const TEXT_LIMIT = 64 * 1024;

export const btn = (label: string, onclick: () => unknown, cls = 'button', disabled = false) =>
  h('button', { type: 'button', class: cls, disabled, onclick }, label);

// ---- step 1: preview -------------------------------------------------------------------

export interface PreviewProps {
  pv: MergePreview;
  src: string;
  into: string;
  /** The source picker and the message box, which the dialog keeps across steps. */
  from: HTMLSelectElement;
  note: HTMLInputElement;
  onClose: () => void;
  onMerge: () => void;
  onReview: () => void;
}

export function previewView({ pv, src, into, from, note, onClose, onMerge, onReview }: PreviewProps) {
  const head = h('div', { class: 'stack' },
    h('h2', null, `Merge ${src} into ${into}`),
    h('p', { class: 'muted' }, `you are bringing ${src}’s work into ${into}. nothing changes until you merge, and the result is one new version on ${into}. ${src} stays exactly as it is.`),
    h('div', { class: 'row wrap' }, h('label', { class: 'picker' }, 'bring in work from ', from), h('span', null, 'into'), h('strong', { class: 'badge' }, into)));
  if (pv.state === 'up_to_date') {
    return [head, h('p', null, `“${into}” already has everything from “${src}”. Nothing to merge.`),
      h('div', { class: 'row end' }, btn('close', onClose))];
  }
  if (pv.state === 'fast_forward') {
    return [head,
      h('p', null, `“${into}” hasn’t changed since “${src}” branched off, so it can simply move forward to match it.`),
      h('p', { class: 'muted' }, 'no new version is created; the history stays a straight line.'),
      h('div', { class: 'row end' }, btn('cancel', onClose), btn('move forward', onMerge, 'button primary'))];
  }
  const need = pv.conflicts.length;
  const summary = [
    head,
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
  ];
  if (need) {
    return [...summary, h('div', { class: 'row end' }, btn('cancel', onClose), btn(`review the ${plural(need, 'file')} →`, onReview, 'button primary'))];
  }
  note.placeholder = `Merge ${src} into ${into}`;
  return [...summary, h('label', null, 'Message (optional)', note),
    h('div', { class: 'row end' }, btn('cancel', onClose), btn('merge', onMerge, 'button primary'))];
}

// ---- step 2: decide --------------------------------------------------------------------

function sidePreview(project: string, ref: string, path: string, s: MergeSide | null | undefined): HTMLElement {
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

export interface DecideProps {
  project: string;
  pv: MergePreview;
  src: string;
  into: string;
  /** The conflict being decided, and what has been chosen so far (path -> ours/theirs/both). */
  current: number;
  choices: Map<string, string>;
  note: HTMLInputElement;
  onPick: (path: string, value: string) => void;
  onGoto: (index: number) => void;
  onBack: () => void;
  onMerge: () => void;
}

export function decideView({ project, pv, src, into, current, choices, note, onPick, onGoto, onBack, onMerge }: DecideProps) {
  const c = pv.conflicts[current];
  const decided = pv.conflicts.filter((x) => choices.has(x.path)).length;
  const radio = (value: string, label: string) => h('label', { class: 'radio compact' },
    h('input', { type: 'radio', name: 'pick', value, checked: choices.get(c.path) === value, onchange: () => onPick(c.path, value) }),
    h('strong', null, label));
  const card = (value: string, label: string, ref: string, s: MergeConflict['ours']) =>
    h('div', { class: `merge-card${choices.get(c.path) === value ? ' picked' : ''}` }, radio(value, label), sidePreview(project, ref, c.path, s));
  const nav = h('div', { class: 'merge-nav' },
    h('strong', null, 'files that differ'),
    pv.conflicts.map((x, i) => h('button', {
      type: 'button', class: `merge-nav-item${i === current ? ' current' : ''}`,
      onclick: () => onGoto(i),
    }, `${choices.has(x.path) ? '✓' : i === current ? '▸' : '·'} ${x.path}`)),
    pv.auto.length ? h('span', { class: 'muted' }, `+ ${plural(pv.auto.length, 'change')} come in on their own`) : null);
  note.placeholder = `Merge ${src} into ${into}`;
  const ready = decided === pv.conflicts.length;
  return [
    h('div', { class: 'row between wrap' }, h('h2', null, `Merge ${src} into ${into} · decide`),
      h('span', { class: 'badge' }, `${decided} of ${pv.conflicts.length} decided`)),
    h('div', { class: 'merge-decide' },
      nav,
      h('div', { class: 'stack' },
        h('strong', null, c.path),
        h('p', { class: 'muted' }, `both sides changed this file after they split. pick what the merged version should hold.`),
        h('div', { class: 'merge-pair' },
          card('ours', `keep ${into}’s`, into, c.ours),
          card('theirs', `take ${src}’s`, src, c.theirs)),
        c.ours && c.theirs ? h('div', { class: `merge-card both${choices.get(c.path) === 'both' ? ' picked' : ''}` }, radio('both', 'keep both'),
          h('p', { class: 'muted' }, `${into}’s stays where it is and ${src}’s is added beside it under another name. Nothing is lost.`)) : null)),
    h('div', { class: 'merge-foot' },
      h('label', null, 'Message', note),
      h('div', { class: 'row end' },
        btn('back', onBack),
        current < pv.conflicts.length - 1 && !ready ? btn('next file →', () => onGoto(current + 1)) : null,
        btn('merge →', onMerge, 'button primary', !ready))),
  ];
}

// ---- step 3: done ----------------------------------------------------------------------

export interface DoneProps {
  project: string;
  src: string;
  into: string;
  result: MergeResult;
  /** The line the merged result was kept on after an undo, once there has been one. */
  undone: string | null;
  /** Whether the person may delete `src` now that it is merged. */
  canTidy: boolean;
  onClose: () => void;
  onUndone: (savedAs: string) => void;
}

export function doneView({ project, src, into, result: r, undone, canTidy, onClose, onUndone }: DoneProps) {
  if (undone) {
    return [
      h('div', { class: 'merge-headline' }, h('span', { class: 'muted' }, 'undone'), h('strong', null, `${into} is back at ${shortId(r.previous!)}`),
        h('span', null, `The merged result was kept on a line called “${undone}”, so you can look at it or merge it again.`)),
      h('div', { class: 'row end' }, btn('close', onClose, 'button primary')),
    ];
  }
  const tidy = h('input', { type: 'checkbox', id: 'merge-tidy' });
  const err = h('p', { class: 'error', role: 'alert' });
  const finish = async () => {
    if (tidy.checked) {
      try { await post(lineUrls.remove(project), { line: src }); }
      catch (e) { err.textContent = errorText(e); return; }
    }
    onClose();
  };
  const undo = async () => {
    try {
      const out = await post<{ saved_as: string }>(lineUrls.undoMerge(project), { line: into, to: r.previous });
      onUndone(out.saved_as);
    } catch (e) { err.textContent = errorText(e); }
  };
  return [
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
    err,
    h('div', { class: 'row end' }, btn('done', finish, 'button primary')),
  ];
}
