// Shared bits for settings ▸ storage and sync ▸ nodes: the explicit node actions (check, fetch, push)
// and small formatters. Nothing here runs by itself: every transfer starts from a button.
import { get, post, del, ApiError } from './api.js';
import { enc, poll } from './util.js';
export const nodeUrls = {
    list: '/api/nodes',
    invite: '/api/nodes/invite',
    join: '/api/nodes/join',
    peer: (name) => `/api/nodes/${enc(name)}`,
    grants: (name) => `/api/nodes/${enc(name)}/grants`,
    address: (name) => `/api/nodes/${enc(name)}/address`,
    signin: (name) => `/api/nodes/${enc(name)}/signin`,
    cloning: (name) => `/api/nodes/${enc(name)}/cloning`,
    kind: (name) => `/api/nodes/${enc(name)}/kind`,
    sameStart: (name) => `/api/nodes/${enc(name)}/same-account/start`,
    sameFinish: (name) => `/api/nodes/${enc(name)}/same-account/finish`,
    remote: (name) => `/api/nodes/${enc(name)}/remote`,
    jobs: (name) => `/api/nodes/${enc(name)}/jobs`,
    job: (id) => `/api/nodes/jobs/${enc(id)}`,
};
export const getNodes = () => get(nodeUrls.list);
export const unpair = (name) => del(nodeUrls.peer(name));
export async function runJob(peer, body, onTick) {
    const { id } = await post(nodeUrls.jobs(peer), body);
    let lastJob = { state: 'running' };
    const job = await poll(async () => {
        // A blip in the connection must not end a transfer the node is still running: the page keeps
        // asking, and conn.ts says it is waiting. Anything else (a 404, a sign-out) still ends it.
        let j;
        try {
            j = await get(nodeUrls.job(id));
        }
        catch (e) {
            if (e instanceof ApiError && e.status === 0)
                return lastJob;
            throw e;
        }
        lastJob = j;
        onTick?.(j);
        return j;
    }, (j) => j.state !== 'running', { every: (i) => (i < 3 ? 400 : 1000), tries: 7200 });
    if (!job)
        throw new ApiError(0, 'the transfer is taking very long. check sync ▸ nodes later.');
    return job;
}
// "██████░░░░░░" in a fixed width. Partial cells are not drawn: the numbers beside it are exact.
export function asciiBar(fraction, width = 28) {
    const f = Math.max(0, Math.min(1, Number.isFinite(fraction) ? fraction : 0));
    const filled = Math.round(f * width);
    return '█'.repeat(filled) + '░'.repeat(width - filled);
}
export function ago(ts, now = Math.floor(Date.now() / 1000)) {
    if (!ts)
        return 'never';
    const s = Math.max(0, now - ts);
    if (s < 90)
        return 'just now';
    if (s < 5400)
        return `${Math.round(s / 60)} min ago`;
    if (s < 129600)
        return `${Math.round(s / 3600)} h ago`;
    return `${Math.round(s / 86400)} days ago`;
}
export const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
// "about 1.2 GB": download sizes are estimates, so they are never shown as exact.
export function approx(bytes, fmt) {
    return bytes === 0 ? '0 B' : `about ${fmt(bytes)}`;
}
export function describeCheck(result, fmt) {
    const out = [];
    for (const p of result.projects || []) {
        const news = p.lines.filter((l) => l.change !== 'same');
        let text;
        if (p.new_project)
            text = `new to you · ${plural(p.snapshots, 'version')}, ${approx(p.est_bytes, fmt)}`;
        else if (p.snapshots === 0 && news.length === 0)
            text = 'nothing new';
        else
            text = `${plural(p.snapshots, 'new version')}, ${approx(p.est_bytes, fmt)}`;
        out.push({
            project: p.project, text, snapshots: p.snapshots, bytes: p.est_bytes,
            lines: news.map((l) => `${l.line} (${l.change})`),
            nothing: p.snapshots === 0 && !p.new_project && news.length === 0,
        });
    }
    return out;
}
