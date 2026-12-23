import { h, clear, windowBox, fmtBytes, fmtDuration, plural, fmtTime, act } from './dom.js';
import { get, post } from './api.js';
import { FormError, poll } from './util.js';
import { sameDir } from './folderkit.js';
export function interruptedText(i) {
    if (!i.files_total)
        return 'nothing had moved yet.';
    const where = i.direction === 'up' ? 'on the node already' : 'here and checked';
    return `${i.files_done} of ${plural(i.files_total, 'file')} ${where} (${fmtBytes(i.bytes_done)} of ${fmtBytes(i.bytes_total)}).`;
}
export const interruptedTag = () => h('span', { class: 'sync-state ls-diverged' }, 'interrupted');
export function resumeButton(dir, err, redo, cls = 'button small primary') {
    const b = h('button', { class: cls, type: 'button', onclick: () => act(b, err, async () => {
            const { job } = await post('/api/local/resume', { dir });
            await watchJob(job, h('div'));
            redo();
        }) }, 'resume');
    return b;
}
export function interruptedWindow(dir, i, err, redo) {
    return windowBox('transfer interrupted', [
        h('p', null, interruptedText(i), ' what already moved is kept, and resume continues from there.'),
        h('p', { class: 'muted' }, i.error),
        h('div', { class: 'ls-row' }, resumeButton(dir, err, redo, 'button primary'))
    ]);
}
function speedMeter() {
    const samples = [];
    return (bytesDone) => {
        const now = Date.now();
        samples.push({ t: now, b: bytesDone });
        while (samples.length > 2 && now - samples[0].t > 5000)
            samples.shift();
        const first = samples[0];
        const secs = (now - first.t) / 1000;
        return secs >= 0.5 ? (bytesDone - first.b) / secs : 0;
    };
}
function transferView(p, bps) {
    if (!p.files_total)
        return h('span', { class: 'muted' }, 'preparing…');
    const bar = p.bytes_total
        ? h('progress', { max: p.bytes_total, value: p.bytes_done, 'aria-label': 'bytes brought in' })
        : h('progress', { max: p.files_total, value: p.files_done, 'aria-label': 'files brought in' });
    const left = p.bytes_total - p.bytes_done;
    const eta = bps >= 1024 && left > 0 ? `${fmtDuration(left / bps)} left` : '';
    return h('div', { class: 'ls-progress' }, bar, h('div', { class: 'ls-stats' }, h('span', null, `${fmtBytes(p.bytes_done)} of ${fmtBytes(p.bytes_total)}`), h('span', { class: 'ls-speed' }, bps >= 1024 ? `${fmtBytes(bps)}/s` : ''), h('span', null, eta), h('span', null, `${p.files_done} of ${plural(p.files_total, 'file')}`)), p.current && p.files_done < p.files_total ? h('div', { class: 'muted ls-name' }, p.current) : null);
}
export async function watchJob(id, note, onTick = () => { }) {
    const speed = speedMeter();
    const finished = await poll(async () => {
        const j = await get(`/api/local/job?id=${id}`);
        if (j.status === 'failed')
            throw Object.assign(new FormError(j.error), { resumeDir: j.resume_dir });
        clear(note);
        if (j.status !== 'done') {
            note.append(transferView(j.progress, speed(j.progress.bytes_done - j.progress.bytes_resumed)));
            onTick(j.progress);
        }
        return j;
    }, (j) => j.status === 'done', { every: 400, immediate: true });
    return finished;
}
function whereFrom(process) {
    if (!process)
        return 'in the background, or in another window';
    if (/\b(sync|link|reconcile)\b/.test(process))
        return 'from the command line';
    if (/\btray\b/.test(process))
        return 'from the status icon';
    if (/\bwatch\b/.test(process))
        return 'by the background watch';
    if (/\bserve\b/.test(process))
        return 'from another window';
    return `by ${process}`;
}
export function elsewhereText(b) {
    const t = b.transfer;
    const what = !t ? 'syncing' : t.direction === 'up' ? (b.first ? 'first upload' : 'uploading') : (b.first ? 'first bring-in' : 'bringing in');
    const since = b.by ? `, since ${fmtTime(b.by.started)}` : '';
    return `${what} ${whereFrom(b.by?.process)}${since}`;
}
export function folderProgress(dir) {
    const box = h('div', { class: 'ls-applying-progress' }, h('span', { class: 'muted' }, 'preparing…'));
    let stopped = false;
    let shown = false;
    let looks = 0;
    const gone = () => {
        if (box.isConnected)
            shown = true;
        return stopped || (shown ? !box.isConnected : ++looks > 50);
    };
    void poll(async () => {
        if (stopped || !box.isConnected)
            return;
        try {
            const a = await get('/api/local/activity');
            const t = a.busy.find((b) => sameDir(b.folder, dir))?.transfer;
            if (t && !stopped)
                box.replaceChildren(transferView({ ...t, bytes_resumed: 0, finished: [] }, t.speed_bps));
        }
        catch { }
    }, gone, { every: (i) => (i === 0 ? 0 : !shown ? 100 : 700) });
    return { box, stop: () => { stopped = true; } };
}
export function activityBand(onActivity = () => { }, onProgress = () => { }) {
    const said = h('p', { class: 'sr-only', role: 'status' });
    const meterList = h('div');
    const box = h('div', { class: 'ls-activity' }, said, meterList);
    const meters = new Map();
    const draw = (a) => {
        const rows = [];
        const named = new Set();
        const live = new Set(a.jobs.map((j) => j.job));
        for (const id of meters.keys())
            if (!live.has(id))
                meters.delete(id);
        for (const j of a.jobs) {
            named.add(j.project);
            if (!meters.has(j.job))
                meters.set(j.job, speedMeter());
            const bps = j.progress.files_total ? meters.get(j.job)(j.progress.bytes_done - j.progress.bytes_resumed) : 0;
            onProgress(j.project, j.progress);
            rows.push(h('div', { class: 'ls-activity-row' }, h('strong', null, j.project), h('span', { class: 'muted ls-path' }, j.folder), transferView(j.progress, bps)));
        }
        for (const b of a.busy) {
            if (named.has(b.project))
                continue;
            const t = b.transfer;
            if (t)
                onProgress(b.project, { ...t, bytes_resumed: 0, finished: [] });
            rows.push(h('div', { class: 'ls-activity-row' }, h('strong', null, b.project), h('span', { class: 'muted ls-path' }, b.folder), h('span', { class: 'muted' }, elsewhereText(b)), t ? transferView({ ...t, bytes_resumed: 0, finished: [] }, t.speed_bps) : null));
        }
        meterList.replaceChildren(...(rows.length ? [windowBox('syncing now', rows)] : []));
        const moving = [...new Set([...a.jobs, ...a.busy].map((j) => j.project))];
        const next = moving.length ? `syncing now: ${moving.join(', ')}` : said.textContent ? 'syncing finished' : '';
        if (said.textContent !== next)
            said.textContent = next;
        onActivity(a);
        return rows.length;
    };
    let busy = false;
    let shown = false;
    let looks = 0;
    const gone = () => {
        if (box.isConnected)
            shown = true;
        return shown ? !box.isConnected : ++looks > 50;
    };
    void poll(async () => {
        if (!box.isConnected)
            return;
        try {
            busy = draw(await get('/api/local/activity')) > 0;
        }
        catch { }
    }, gone, { every: (i) => (i === 0 ? 0 : !shown ? 100 : busy ? 1000 : 4000) });
    return box;
}
