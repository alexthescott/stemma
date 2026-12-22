import { h, plural } from './dom.js';
// Nothing here runs by itself: every node transfer starts from a button.
import { get, post, del, urls, ApiError } from './api.js';
import { FormError, enc, poll } from './util.js';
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
export const peerSyncStatus = (project) => get(urls.peerSync(project));
/** Waits for the pull that is running for `project`. Rejects with its failure; resolves with what it
 *  left out, if anything. */
export async function pullFinished(project) {
    const s = await poll(() => peerSyncStatus(project), (x) => !x.running, { every: 1500, tries: 600 });
    if (!s)
        throw new FormError('the pull is taking a long time. check sync ▸ nodes later.');
    if (s.error)
        throw new FormError(s.error);
    return s.note ?? null;
}
/** Pulls `project` from the nodes it was copied from. */
export async function pullProject(project) {
    await post(urls.peerSync(project), {});
    return pullFinished(project);
}
/** After a pull: `onDone` at once, or first what was left out, with a button to go on. */
export function afterPull(leftOut, note, onDone) {
    if (!leftOut) {
        onDone();
        return;
    }
    note.replaceChildren(`pulled, but ${leftOut} `, h('button', { type: 'button', class: 'button small', onclick: onDone }, 'ok'));
}
/** Rejects if it couldn't start; a failed transfer resolves with state "failed" and its message
  *  in `error`. */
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
        throw new ApiError(0, 'the transfer is taking a long time. check sync ▸ nodes later.');
    return job;
}
// Partial cells are not drawn: the numbers beside it are exact.
export function asciiBar(fraction, width = 28) {
    const f = Math.max(0, Math.min(1, Number.isFinite(fraction) ? fraction : 0));
    const filled = Math.round(f * width);
    return '█'.repeat(filled) + '░'.repeat(width - filled);
}
/** What a transfer in a node's history was, in words. `sentence`: "You fetched" (a node's own page);
 *  `phrase`: "fetched from" (it is followed by the node's name). */
const ACTIVITY = {
    fetch: { sentence: 'you fetched', phrase: 'fetched from' },
    push: { sentence: 'you pushed', phrase: 'pushed to' },
    received: { sentence: 'they pushed', phrase: 'received a push from' },
};
export const activityWords = (kind, form) => ACTIVITY[kind]?.[form] || kind;
// "about 1.2 GB": download sizes are estimates, so they are never shown as exact.
export function approx(bytes, fmt) {
    return bytes === 0 ? '0 B' : `about ${fmt(bytes)}`;
}
export function describeCheck(result, fmt) {
    const out = [];
    for (const p of result.projects || []) {
        const news = p.lines.filter((l) => l.change !== 'same');
        const picture = !p.new_project && !!p.picture_differs;
        const history = p.snapshots > 0 || news.length > 0;
        let text;
        // A node passes on only its own lines, never its copies of another node's (docs/sync-model.md).
        if (p.nothing_of_its_own)
            text = 'nothing of their own yet: a node passes on only its own lines, not its copies of another node’s';
        else if (p.new_project)
            text = `new to you · ${plural(p.snapshots, 'version')}, ${approx(p.est_bytes, fmt)}`;
        else if (!history)
            text = picture ? 'newer picture' : 'nothing new';
        else
            text = `${plural(p.snapshots, 'new version')}, ${approx(p.est_bytes, fmt)}${picture ? ' · newer picture' : ''}`;
        out.push({
            project: p.project, text, snapshots: p.snapshots, bytes: p.est_bytes,
            lines: news.map((l) => `${l.line} (${l.change})`),
            picture,
            nothing: !!p.nothing_of_its_own || (!p.new_project && !history && !picture),
        });
    }
    return out;
}
export function downloadLabel(rows, fmt) {
    const versions = rows.reduce((n, r) => n + r.snapshots, 0);
    if (versions === 0)
        return `download ${plural(rows.filter((r) => r.picture).length, 'newer picture')}`;
    return `download ${plural(versions, 'version')} (about ${fmt(rows.reduce((n, r) => n + r.bytes, 0))})`;
}
export function describeFetched(done, peer, fmt) {
    const versions = done.reduce((n, p) => n + p.snapshots, 0);
    const bytes = done.reduce((n, p) => n + p.bytes, 0);
    let text = `done: ${plural(versions, 'version')}, ${fmt(bytes)} from ${peer}. their lines are here as copies named line@${peer}; yours did not move.`;
    const replaced = done.filter((p) => p.picture === 'replaced').map((p) => p.project);
    if (replaced.length > 0)
        text += ` the picture of ${replaced.join(', ')} was replaced by ${peer}’s.`;
    return text;
}
