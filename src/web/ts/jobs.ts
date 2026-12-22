import { h, plural } from './dom.js';
// Nothing here runs by itself: every node transfer starts from a button.
import { get, post, del, urls, ApiError } from './api.js';
import type { CheckResult, FetchedProject, NodeJob, NodesOverview } from './model.js';
import { FormError, enc, poll } from './util.js';

export const nodeUrls = {
  list: '/api/nodes',
  invite: '/api/nodes/invite',
  join: '/api/nodes/join',
  peer: (name: string) => `/api/nodes/${enc(name)}`,
  grants: (name: string) => `/api/nodes/${enc(name)}/grants`,
  address: (name: string) => `/api/nodes/${enc(name)}/address`,
  signin: (name: string) => `/api/nodes/${enc(name)}/signin`,
  cloning: (name: string) => `/api/nodes/${enc(name)}/cloning`,
  kind: (name: string) => `/api/nodes/${enc(name)}/kind`,
  sameStart: (name: string) => `/api/nodes/${enc(name)}/same-account/start`,
  sameFinish: (name: string) => `/api/nodes/${enc(name)}/same-account/finish`,
  remote: (name: string) => `/api/nodes/${enc(name)}/remote`,
  jobs: (name: string) => `/api/nodes/${enc(name)}/jobs`,
  job: (id: string) => `/api/nodes/jobs/${enc(id)}`,
};

export const getNodes = () => get<NodesOverview>(nodeUrls.list);
export const unpair = (name: string) => del(nodeUrls.peer(name));

interface PeerSyncStatus { available?: boolean; running?: boolean; error?: string; note?: string }
export const peerSyncStatus = (project: string) => get<PeerSyncStatus>(urls.peerSync(project));

/** Waits for the pull that is running for `project`. Rejects with its failure; resolves with what it
 *  left out, if anything. */
export async function pullFinished(project: string): Promise<string | null> {
  const s = await poll(() => peerSyncStatus(project), (x) => !x.running, { every: 1500, tries: 600 });
  if (!s) throw new FormError('the pull is taking a long time. check sync ▸ nodes later.');
  if (s.error) throw new FormError(s.error);
  return s.note ?? null;
}

/** Pulls `project` from the nodes it was copied from. */
export async function pullProject(project: string) {
  await post(urls.peerSync(project), {});
  return pullFinished(project);
}

/** After a pull: `onDone` at once, or first what was left out, with a button to go on. */
export function afterPull(leftOut: string | null, note: HTMLElement, onDone: () => void) {
  if (!leftOut) { onDone(); return; }
  note.replaceChildren(`pulled, but ${leftOut} `, h('button', { type: 'button', class: 'button small', onclick: onDone }, 'ok'));
}

export interface JobRequest { action: string; project?: string; lines?: string[] }

/** Rejects if it couldn't start; a failed transfer resolves with state "failed" and its message
  *  in `error`. */
export async function runJob(peer: string, body: JobRequest, onTick?: (job: NodeJob) => void) {
  const { id } = await post<{ id: string }>(nodeUrls.jobs(peer), body);
  let lastJob = { state: 'running' } as NodeJob;
  const job = await poll(async () => {
    // A blip in the connection must not end a transfer the node is still running: the page keeps
    // asking, and conn.ts says it is waiting. Anything else (a 404, a sign-out) still ends it.
    let j: NodeJob;
    try { j = await get<NodeJob>(nodeUrls.job(id)); } catch (e) {
      if (e instanceof ApiError && e.status === 0) return lastJob;
      throw e;
    }
    lastJob = j;
    onTick?.(j);
    return j;
  }, (j) => j.state !== 'running', { every: (i) => (i < 3 ? 400 : 1000), tries: 7200 });
  if (!job) throw new ApiError(0, 'the transfer is taking a long time. check sync ▸ nodes later.');
  return job;
}

// Partial cells are not drawn: the numbers beside it are exact.
export function asciiBar(fraction: number, width = 28) {
  const f = Math.max(0, Math.min(1, Number.isFinite(fraction) ? fraction : 0));
  const filled = Math.round(f * width);
  return '█'.repeat(filled) + '░'.repeat(width - filled);
}

/** What a transfer in a node's history was, in words. `sentence`: "You fetched" (a node's own page);
 *  `phrase`: "fetched from" (it is followed by the node's name). */
const ACTIVITY: Record<string, { sentence: string; phrase: string }> = {
  fetch: { sentence: 'you fetched', phrase: 'fetched from' },
  push: { sentence: 'you pushed', phrase: 'pushed to' },
  received: { sentence: 'they pushed', phrase: 'received a push from' },
};
export const activityWords = (kind: string, form: 'sentence' | 'phrase') => ACTIVITY[kind]?.[form] || kind;

// "about 1.2 GB": download sizes are estimates, so they are never shown as exact.
export function approx(bytes: number, fmt: (bytes: number) => string) {
  return bytes === 0 ? '0 B' : `about ${fmt(bytes)}`;
}

/** `picture`: a fetch would bring a newer picture for the project (docs/sync.md, "Project pictures"). */
export interface CheckLine { project: string; text: string; snapshots: number; bytes: number; lines: string[]; picture: boolean; nothing: boolean }

export function describeCheck(result: CheckResult, fmt: (bytes: number) => string) {
  const out: CheckLine[] = [];
  for (const p of result.projects || []) {
    const news = p.lines.filter((l) => l.change !== 'same');
    const picture = !p.new_project && !!p.picture_differs;
    const history = p.snapshots > 0 || news.length > 0;
    let text;
    // A node passes on only its own lines, never its copies of another node's (docs/sync-model.md).
    if (p.nothing_of_its_own) text = 'nothing of their own yet: a node passes on only its own lines, not its copies of another node’s';
    else if (p.new_project) text = `new to you · ${plural(p.snapshots, 'version')}, ${approx(p.est_bytes, fmt)}`;
    else if (!history) text = picture ? 'newer picture' : 'nothing new';
    else text = `${plural(p.snapshots, 'new version')}, ${approx(p.est_bytes, fmt)}${picture ? ' · newer picture' : ''}`;
    out.push({
      project: p.project, text, snapshots: p.snapshots, bytes: p.est_bytes,
      lines: news.map((l) => `${l.line} (${l.change})`),
      picture,
      nothing: !!p.nothing_of_its_own || (!p.new_project && !history && !picture),
    });
  }
  return out;
}

export function downloadLabel(rows: CheckLine[], fmt: (bytes: number) => string) {
  const versions = rows.reduce((n, r) => n + r.snapshots, 0);
  if (versions === 0) return `download ${plural(rows.filter((r) => r.picture).length, 'newer picture')}`;
  return `download ${plural(versions, 'version')} (about ${fmt(rows.reduce((n, r) => n + r.bytes, 0))})`;
}

export function describeFetched(done: FetchedProject[], peer: string, fmt: (bytes: number) => string) {
  const versions = done.reduce((n, p) => n + p.snapshots, 0);
  const bytes = done.reduce((n, p) => n + p.bytes, 0);
  let text = `done: ${plural(versions, 'version')}, ${fmt(bytes)} from ${peer}. their lines are here as copies named line@${peer}; yours did not move.`;
  const replaced = done.filter((p) => p.picture === 'replaced').map((p) => p.project);
  if (replaced.length > 0) text += ` the picture of ${replaced.join(', ')} was replaced by ${peer}’s.`;
  return text;
}
