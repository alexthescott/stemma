// Timestamped comments on a track: marks on the waveform and a list under the player, sorted by
// time. A comment belongs to the file content it was written on, so an older version in history
// shows its own and the current one only its own (they are file notes with a place).
import { h, fmtDuration, hold } from './dom.js';
import { audio } from './player.js';
import { byline } from './avatar.js';
import { errorText } from './util.js';
import type { FileMeta } from './filemeta.js';
import type { FileNote } from './model.js';

export interface Mark { id: string; atMs: number; label: string }
type WavePlayer = HTMLElement & { setMarks?: (marks: Mark[], onPick: (id: string) => void) => void; onCommentAt?: (seconds: number) => void };

const fmtAt = (ms: number) => fmtDuration(ms / 1000);

export function commentsPanel(meta: FileMeta | null, hash: string) {
  const panel = h('section', { class: 'comments', 'aria-label': 'Comments on the track' });
  if (!meta) return panel;
  const { max_note_chars: maxChars, is_owner: isOwner } = meta.data;
  const error = h('p', { class: 'error', role: 'alert' });
  const list = h('ol', { class: 'comment-list' });
  let at: number | null = null;       // where the comment being written goes, in ms
  let replyTo: string | null = null;  // the comment being answered

  const attempt = async (btn: HTMLButtonElement | null, fn: () => Promise<unknown>) => {
    error.textContent = '';
    const release = btn && hold(btn);
    try { await fn(); } catch (e) { error.textContent = errorText(e); } finally { if (btn?.isConnected) release!(); }
  };
  const seek = (ms: number) => { audio.currentTime = ms / 1000; };
  const find = () => document.querySelector<WavePlayer>('.player[data-key]');

  const text = h('textarea', { rows: 2, placeholder: 'comment at this moment…', 'aria-label': 'New comment' });
  const where = h('span', { class: 'muted' });
  const post = h('button', { type: 'submit', class: 'button small primary' }, 'comment');
  const form = h('form', { class: 'note-form comment-form' }, text, h('div', { class: 'row end' }, where, post));
  const aim = (ms: number) => { at = Math.round(ms); where.textContent = `at ${fmtAt(at)}`; };
  // The moment is taken when you start writing, not when you press the button.
  text.addEventListener('focus', () => { if (at == null) aim(audio.currentTime * 1000); });
  const mark = h('button', { type: 'button', class: 'button small', onclick: () => { aim(audio.currentTime * 1000); text.focus(); } }, 'comment here');
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const value = text.value.trim();
    if (!value) return;
    const when = at ?? Math.round(audio.currentTime * 1000);
    attempt(post, async () => { await meta.addComment(hash, value, when); text.value = ''; at = null; where.textContent = ''; });
  });
  text.addEventListener('input', () => {
    const chars = Array.from(text.value);
    if (chars.length > maxChars) text.value = chars.slice(0, maxChars).join('');
  });

  const replyForm = (parent: FileNote) => {
    const box = h('textarea', { rows: 2, 'aria-label': `Reply to ${parent.author}` });
    const send = h('button', { type: 'submit', class: 'button small primary' }, 'reply');
    const f = h('form', { class: 'note-form reply-form' }, box, h('div', { class: 'row end' }, send));
    f.addEventListener('submit', (e) => {
      e.preventDefault();
      const value = box.value.trim();
      if (value) attempt(send, async () => { await meta.addComment(hash, value, null, parent.id); replyTo = null; });
    });
    queueMicrotask(() => box.focus());
    return f;
  };

  const remove = (n: FileNote) => {
    const b = h('button', { type: 'button', class: 'linklike', 'aria-label': `Delete comment by ${n.author}` }, 'delete');
    b.addEventListener('click', () => attempt(b, () => meta.deleteNote(hash, n.id)));
    return b;
  };

  const draw = () => {
    const all = meta.comments(hash);
    const tops = all.filter((n) => n.at_ms != null).sort((a, b) => (a.at_ms! - b.at_ms!) || a.at - b.at);
    list.replaceChildren(...tops.map((n) => {
      const replies = all.filter((r) => r.parent === n.id).sort((a, b) => a.at - b.at);
      const when = h('button', { type: 'button', class: 'comment-time linklike', 'aria-label': `Go to ${fmtAt(n.at_ms!)}`, onclick: () => seek(n.at_ms!) }, fmtAt(n.at_ms!));
      const answer = h('button', { type: 'button', class: 'linklike', onclick: () => { replyTo = replyTo === n.id ? null : n.id; draw(); } }, 'reply');
      return h('li', { class: 'comment', 'data-id': n.id },
        h('div', { class: 'snap-by' }, when, ' ', byline(n.author, 18)),
        h('p', { class: 'note-text' }, n.text),
        h('div', { class: 'muted' }, answer, (n.mine || isOwner) ? [' · ', remove(n)] : null),
        replies.length ? h('ol', { class: 'replies' }, replies.map((r) => h('li', { class: 'reply' },
          h('div', { class: 'snap-by' }, byline(r.author, 18)), h('p', { class: 'note-text' }, r.text),
          (r.mine || isOwner) ? h('div', { class: 'muted' }, remove(r)) : null))) : null,
        replyTo === n.id ? replyForm(n) : null);
    }));
    if (!tops.length) list.append(h('li', { class: 'muted empty-note' }, 'no comments on this track yet.'));
    // Marks on the waveform: tapping one scrolls to its comment.
    find()?.setMarks?.(tops.map((n) => ({ id: n.id, atMs: n.at_ms!, label: `${n.author} at ${fmtAt(n.at_ms!)}: ${n.text.slice(0, 60)}` })), (id) => {
      const li = list.querySelector<HTMLElement>(`[data-id="${id}"]`);
      const top = tops.find((n) => n.id === id);
      if (top) seek(top.at_ms!);
      li?.scrollIntoView({ block: 'nearest' });
      li?.classList.add('flash');
      setTimeout(() => li?.classList.remove('flash'), 1200);
    });
  };
  draw();
  meta.watch(panel, (changed) => { if (changed === hash) draw(); });
  // The player arrives after this panel (its waveform is fetched): draw the marks when it is ready,
  // and let a long press on the waveform start a comment there.
  const ready = (e: Event) => {
    if (!panel.isConnected) { document.removeEventListener('stemma-wave-ready', ready); return; }
    draw();
    const p = (e.target as WavePlayer | null) ?? find();
    if (p) p.onCommentAt = (seconds) => { aim(seconds * 1000); text.focus(); };
  };
  document.addEventListener('stemma-wave-ready', ready);
  queueMicrotask(() => { const p = find(); if (p) p.onCommentAt = (seconds) => { aim(seconds * 1000); text.focus(); }; });

  panel.append(h('h3', null, 'comments'), h('div', { class: 'row' }, mark), list, form, error);
  return panel;
}
