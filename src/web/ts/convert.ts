// Converting a sound or video file to wav or mp3 on the node. The result waits there (12 hours)
// to be downloaded or added to the project as a pending change; nothing is saved by converting.
import { h, fmtBytes } from './dom.js';
import { get, post } from './api.js';
import { formDialog } from './formdialog.js';
import { errorText, poll, enc } from './util.js';
import type { ConversionStatus } from './model.js';

export type ConvertFormat = 'wav' | 'mp3';
export const CONVERT_FORMATS: ConvertFormat[] = ['wav', 'mp3'];

const extOf = (path: string) => (path.includes('.') ? path.slice(path.lastIndexOf('.') + 1).toLowerCase() : '');

/** Mirrors `server::convert::convertible`. */
export function convertible(kind: string | undefined, path: string) {
  return kind === 'audio' || kind === 'video' || ['caf', 'wma'].includes(extOf(path));
}

/** Converting to the format a file already is would change nothing. */
export const alreadyIs = (path: string, format: ConvertFormat) =>
  format === 'wav' ? ['wav', 'wave'].includes(extOf(path)) : extOf(path) === format;

const QUALITY: Record<ConvertFormat, string> = {
  wav: 'same sample rate, bit depth and channels as the original. sound from a lossy file (like a phone video) is written at 24-bit.',
  mp3: '320 kbps, the most mp3 allows. above 48 kHz is brought down to 48 or 44.1 kHz, and more than two channels to stereo.',
};

export interface ConvertOptions {
  project: string;
  ref: string;
  /** The file's path in the version `ref`. */
  path: string;
  format: ConvertFormat;
  /** Stages the finished file; null for someone who can only download. Returns false if refused. */
  add: ((id: string, size: number, name: string) => boolean) | null;
}

export function openConvertDialog(o: ConvertOptions) {
  const name = o.path.split('/').pop()!;
  const bar = h('progress', { max: 1, 'aria-label': 'converting' });
  const line = h('p', { class: 'muted', 'aria-live': 'polite' }, 'starting…');
  const download = h('a', { class: 'button', hidden: true }, 'download');
  let done: ConversionStatus | null = null;
  const stop = new AbortController();

  const form = formDialog({
    title: `convert to ${o.format}`,
    className: 'convert-dialog',
    body: [
      h('p', null, `“${name}” → ${o.format}`),
      h('p', { class: 'muted' }, QUALITY[o.format]),
      bar, line, h('div', { class: 'row' }, download),
    ],
    ok: o.add ? 'add to project' : undefined,
    cancel: 'close',
    canSubmit: () => !!done,
    submit: (close) => {
      if (done && o.add?.(done.id, done.size ?? 0, done.name)) close();
    },
  });
  form.dialog.addEventListener('close', () => stop.abort());

  const show = (s: ConversionStatus) => {
    if (s.state === 'queued') line.textContent = 'waiting for another conversion to finish…';
    if (s.state === 'running') {
      bar.value = s.progress;
      line.textContent = s.progress > 0 ? `converting… ${Math.floor(s.progress * 100)}%` : 'converting…';
    }
  };

  (async () => {
    const started = await post<{ id: string; name: string }>(`/api/projects/${enc(o.project)}/convert`, { path: o.path, ref: o.ref, format: o.format });
    const end = await poll(
      () => get<ConversionStatus>(`/api/conversions/${enc(started.id)}`),
      (s) => { show(s); return s.state === 'done' || s.state === 'failed'; },
      { every: 500, immediate: true, signal: stop.signal },
    );
    if (!end) return;
    if (end.state === 'failed') {
      bar.hidden = true;
      line.textContent = '';
      form.error.textContent = end.error || 'the conversion failed';
      return;
    }
    done = end;
    bar.value = 1;
    line.textContent = `${end.name} is ready · ${fmtBytes(end.size ?? 0)}${o.add ? '' : ' · you can download it; only editors can add it to the project'}`;
    download.href = `/api/conversions/${enc(end.id)}/file`;
    download.setAttribute('download', end.name);
    download.hidden = false;
    form.refresh();
  })().catch((err) => {
    if (stop.signal.aborted) return;
    bar.hidden = true;
    line.textContent = '';
    form.error.textContent = errorText(err, 'the conversion could not start');
  });
  return form;
}
