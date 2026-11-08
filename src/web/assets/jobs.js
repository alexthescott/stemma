// Shared bits for the Storage and Nodes pages: the explicit node actions (check, fetch, push)
// and small formatters. Nothing here runs by itself: every transfer starts from a button.
import { get, post, del, ApiError } from './api.js';

export const enc = encodeURIComponent;
export const message = (err) => (err instanceof ApiError ? err.message : 'Something went wrong');

export const nodeUrls = {
  list: '/api/nodes',
  invite: '/api/nodes/invite',
  join: '/api/nodes/join',
  peer: (name) => `/api/nodes/${enc(name)}`,
  grants: (name) => `/api/nodes/${enc(name)}/grants`,
  address: (name) => `/api/nodes/${enc(name)}/address`,
  remote: (name) => `/api/nodes/${enc(name)}/remote`,
  jobs: (name) => `/api/nodes/${enc(name)}/jobs`,
  job: (id) => `/api/nodes/jobs/${enc(id)}`,
};

export const getNodes = () => get(nodeUrls.list);
export const unpair = (name) => del(nodeUrls.peer(name));

/**
 * Starts one action with a node and waits for it. `body` is {action, project?, lines?}.
 * `onTick` hears each poll. Resolves with the finished job; rejects if it couldn't start.
 * A failed transfer resolves with state "failed" and its message in `error`.
 */
export async function runJob(peer, body, onTick) {
  const { id } = await post(nodeUrls.jobs(peer), body);
  for (let i = 0; i < 7200; i++) {
    await new Promise((r) => setTimeout(r, i < 3 ? 400 : 1000));
    const job = await get(nodeUrls.job(id));
    onTick?.(job);
    if (job.state !== 'running') return job;
  }
  throw new ApiError(0, 'The transfer is taking very long. Check the Nodes page later.');
}

// Sizes the way drives are sold (1 GB = 1,000,000,000 bytes), matching the limit the server enforces.
export function fmtSize(n) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n, i = 0;
  while (v >= 1000 && i < units.length - 1) { v /= 1000; i++; }
  if (i === 0) return `${n} B`;
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

// "██████░░░░░░" in a fixed width. Partial cells are not drawn: the numbers beside it are exact.
export function asciiBar(fraction, width = 28) {
  const f = Math.max(0, Math.min(1, Number.isFinite(fraction) ? fraction : 0));
  const filled = Math.round(f * width);
  return '█'.repeat(filled) + '░'.repeat(width - filled);
}

export function ago(ts, now = Math.floor(Date.now() / 1000)) {
  if (!ts) return 'never';
  const s = Math.max(0, now - ts);
  if (s < 90) return 'just now';
  if (s < 5400) return `${Math.round(s / 60)} min ago`;
  if (s < 129600) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} days ago`;
}

export const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

// "about 1.2 GB": download sizes are estimates, so they are never shown as exact.
export function approx(bytes, fmt) {
  return bytes === 0 ? '0 B' : `about ${fmt(bytes)}`;
}

// Turns a finished `check` job into plain sentences, one per project.
export function describeCheck(result, fmt) {
  const out = [];
  for (const p of result.projects || []) {
    const news = p.lines.filter((l) => l.change !== 'same');
    let text;
    if (p.new_project) text = `new to you · ${plural(p.snapshots, 'version')}, ${approx(p.est_bytes, fmt)}`;
    else if (p.snapshots === 0 && news.length === 0) text = 'nothing new';
    else text = `${plural(p.snapshots, 'new version')}, ${approx(p.est_bytes, fmt)}`;
    out.push({
      project: p.project, text, snapshots: p.snapshots, bytes: p.est_bytes,
      lines: news.map((l) => `${l.line} (${l.change})`),
      nothing: p.snapshots === 0 && !p.new_project && news.length === 0,
    });
  }
  return out;
}
