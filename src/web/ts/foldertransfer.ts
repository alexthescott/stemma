// A transfer in progress: its progress bar, the job watcher, the "syncing now" band, and a transfer that was cut off.
import { h, clear, windowBox, fmtBytes, fmtDuration } from './dom.js';
import { get, post } from './api.js';
import { poll } from './util.js';
import type { ActivityBusy, Interrupted, LocalActivity, LocalJob, TransferProgress } from './model.js';
import { act, plural, sameDir } from './folderkit.js';
import type { Redraw } from './folderkit.js';

export function interruptedText(i: Interrupted) {
  if (!i.files_total) return 'nothing had moved yet.';
  const where = i.direction === 'up' ? 'on the node already' : 'here and checked';
  return `${i.files_done} of ${plural(i.files_total, 'file')} ${where} (${fmtBytes(i.bytes_done)} of ${fmtBytes(i.bytes_total)}).`;
}

export const interruptedTag = () => h('span', { class: 'sync-state ls-diverged' }, 'interrupted');

export function resumeButton(dir: string, err: HTMLElement, redo: Redraw, cls = 'button small primary') {
  const b: HTMLButtonElement = h('button', { class: cls, type: 'button', onclick: () => act(b, err, async () => {
    const { job } = await post<{ job: string }>('/api/local/resume', { dir });
    // The "syncing now" band draws the progress; this only waits for the job to finish.
    await watchJob(job, h('div'));
    redo();
  }) }, 'resume');
  return b;
}

export function interruptedWindow(dir: string, i: Interrupted, err: HTMLElement, redo: Redraw) {
  return windowBox('transfer interrupted', [
    h('p', null, interruptedText(i), ' what already moved is kept, and resume carries on from there.'),
    h('p', { class: 'muted' }, i.error),
    h('div', { class: 'ls-row' }, resumeButton(dir, err, redo, 'button primary'))]);
}

// Transfer speed from the byte counter: bytes per second over the last few seconds, so the number
// settles instead of jumping with each poll. Each call takes the counter as it is now.
function speedMeter() {
  const samples: { t: number; b: number }[] = [];
  return (bytesDone: number) => {
    const now = Date.now();
    samples.push({ t: now, b: bytesDone });
    while (samples.length > 2 && now - samples[0].t > 5000) samples.shift();
    const first = samples[0];
    const secs = (now - first.t) / 1000;
    return secs >= 0.5 ? (bytesDone - first.b) / secs : 0;
  };
}

// A transfer, the way a download manager shows it: a bar, bytes and files moved, the speed, the
// time left, and the file in hand. Before the totals are known (connecting, comparing) it says so
// instead of showing an empty bar.
function transferView(p: TransferProgress, bps: number) {
  if (!p.files_total) return h('span', { class: 'muted' }, 'preparing…');
  const bar = p.bytes_total
    ? h('progress', { max: p.bytes_total, value: p.bytes_done, 'aria-label': 'bytes brought in' })
    : h('progress', { max: p.files_total, value: p.files_done, 'aria-label': 'files brought in' });
  const left = p.bytes_total - p.bytes_done;
  const eta = bps >= 1024 && left > 0 ? `${fmtDuration(left / bps)} left` : '';
  return h('div', { class: 'ls-progress' }, bar,
    h('div', { class: 'ls-stats' },
      h('span', null, `${fmtBytes(p.bytes_done)} of ${fmtBytes(p.bytes_total)}`),
      h('span', { class: 'ls-speed' }, bps >= 1024 ? `${fmtBytes(bps)}/s` : ''),
      h('span', null, eta),
      h('span', null, `${p.files_done} of ${plural(p.files_total, 'file')}`)),
    p.current && p.files_done < p.files_total ? h('div', { class: 'muted ls-name' }, p.current) : null);
}

// Polls a background job, drawing its progress into `note`, until it finishes. `onTick` is given
// each progress reading, so the page can update what the transfer has reached. Rejects with the
// job's own error if it failed.
export async function watchJob(id: string, note: HTMLElement, onTick: (progress: TransferProgress) => void = () => {}) {
  const speed = speedMeter();
  const finished = await poll(async () => {
    const j = await get<LocalJob>(`/api/local/job?id=${id}`);
    if (j.status === 'failed') throw Object.assign(new Error(j.error), { resumeDir: j.resume_dir });
    clear(note);
    if (j.status !== 'done') {
      note.append(transferView(j.progress, speed(j.progress.bytes_done - j.progress.bytes_resumed)));
      onTick(j.progress);
    }
    return j;
  }, (j) => j.status === 'done', { every: 400, immediate: true });
  return finished!;
}

/** Where a transfer this page did not start comes from, said plainly. */
function whereFrom(process: string | undefined) {
  if (!process) return 'in the background, or in another window';
  if (/\b(sync|link|reconcile)\b/.test(process)) return 'from the command line';
  if (/\btray\b/.test(process)) return 'from the status icon';
  if (/\bwatch\b/.test(process)) return 'by the background watch';
  if (/\bserve\b/.test(process)) return 'from another window';
  return `by ${process}`;
}

/** "first upload from the command line, since 22:00", for a folder another process is syncing. */
export function elsewhereText(b: ActivityBusy) {
  const t = b.transfer;
  const what = !t ? 'syncing' : t.direction === 'up' ? (b.first ? 'first upload' : 'uploading') : (b.first ? 'first bring-in' : 'bringing in');
  const since = b.by ? `, since ${new Date(b.by.started * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}` : '';
  return `${what} ${whereFrom(b.by?.process)}${since}`;
}

// One folder's transfer while this page waits on a request that runs it (applying a plan, putting
// a stash back): the request answers only at the end, so the progress comes from the activity
// feed, which the sync writes as it goes. Polls until `stop()` or the box leaves the page.
export function folderProgress(dir: string) {
  const box = h('div', { class: 'ls-applying-progress' }, h('span', { class: 'muted' }, 'preparing…'));
  let stopped = false;
  let shown = false;
  let looks = 0;
  const gone = () => {
    if (box.isConnected) shown = true;
    return stopped || (shown ? !box.isConnected : ++looks > 50);
  };
  void poll(async () => {
    if (stopped || !box.isConnected) return;
    try {
      const a = await get<LocalActivity>('/api/local/activity');
      const t = a.busy.find((b) => sameDir(b.folder, dir))?.transfer;
      if (t && !stopped) box.replaceChildren(transferView({ ...t, bytes_resumed: 0, finished: [] }, t.speed_bps));
    } catch { /* the server is busy; the next look will do */ }
  }, gone, { every: (i) => (i === 0 ? 0 : !shown ? 100 : 700) });
  return { box, stop: () => { stopped = true; } };
}

// "Syncing now": every transfer this server is running, with its progress, and every folder a sync
// is moving files for in another process (the background watch, the CLI). It polls, so a second
// window on the same server sees what the first one started. `onProgress(project, progress)` is
// told each reading, so a page can update the rows it shows for that project.
export function activityBand(onActivity: (activity: LocalActivity) => void = () => {}, onProgress: (project: string, progress: TransferProgress) => void = () => {}) {
  const box = h('div', { class: 'ls-activity', role: 'status' });
  const meters = new Map<string, (bytesDone: number) => number>(); // job id -> speed meter, kept while the job runs
  const draw = (a: LocalActivity) => {
    const rows: HTMLElement[] = [];
    const named = new Set<string>();
    const live = new Set(a.jobs.map((j) => j.job));
    for (const id of meters.keys()) if (!live.has(id)) meters.delete(id);
    for (const j of a.jobs) {
      named.add(j.project);
      if (!meters.has(j.job)) meters.set(j.job, speedMeter());
      const bps = j.progress.files_total ? meters.get(j.job)!(j.progress.bytes_done - j.progress.bytes_resumed) : 0;
      onProgress(j.project, j.progress);
      rows.push(h('div', { class: 'ls-activity-row' },
        h('strong', null, j.project), h('span', { class: 'muted ls-path' }, j.folder),
        transferView(j.progress, bps)));
    }
    for (const b of a.busy) {
      if (named.has(b.project)) continue;
      const t = b.transfer;
      if (t) onProgress(b.project, { ...t, bytes_resumed: 0, finished: [] });
      rows.push(h('div', { class: 'ls-activity-row' },
        h('strong', null, b.project), h('span', { class: 'muted ls-path' }, b.folder),
        h('span', { class: 'muted' }, elsewhereText(b)),
        t ? transferView({ ...t, bytes_resumed: 0, finished: [] }, t.speed_bps) : null));
    }
    box.replaceChildren(...(rows.length ? [windowBox('syncing now', rows)] : []));
    onActivity(a);
    return rows.length;
  };
  let busy = false;
  // The band is made before the page puts it in place, so "not on the page" only means "gone" once
  // it has been there; stopping at the first look left the band empty for good.
  let shown = false;
  let looks = 0;
  const gone = () => {
    if (box.isConnected) shown = true;
    // Never placed after a few seconds of asking: the page that made it was dropped.
    return shown ? !box.isConnected : ++looks > 50;
  };
  void poll(async () => {
    if (!box.isConnected) return; // not placed yet, or the page has moved on
    try {
      busy = draw(await get<LocalActivity>('/api/local/activity')) > 0;
    } catch { /* the server is busy or away; try again shortly */ }
  }, gone, { every: (i) => (i === 0 ? 0 : !shown ? 100 : busy ? 1000 : 4000) });
  return box;
}
