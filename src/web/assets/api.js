// Thin fetch wrapper: JSON in/out, CSRF header on writes, 401 -> login.

let csrf = '';
let onUnauthorized = () => {};

export class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

export function setCsrf(token) { csrf = token || ''; }
export function setUnauthorizedHandler(fn) { onUnauthorized = fn; }

async function request(method, url, body) {
  const opts = { method, headers: {}, credentials: 'same-origin' };
  if (body !== undefined) {
    opts.headers['content-type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  if (method !== 'GET') opts.headers['x-csrf-token'] = csrf;
  const res = await fetch(url, opts);
  if (res.status === 401 && !url.endsWith('/api/login')) {
    onUnauthorized();
    throw new ApiError(401, 'Please log in');
  }
  if (!res.ok) {
    let msg = res.statusText;
    try { msg = (await res.json()).error || msg; } catch { /* not json */ }
    throw new ApiError(res.status, msg);
  }
  return res.json();
}

export const get = (url) => request('GET', url);
export const post = (url, body) => request('POST', url, body ?? {});

export async function login(name, password) {
  const r = await post('/api/login', { name, password });
  setCsrf(r.csrf);
  return r;
}

export async function restoreSession() {
  const r = await get('/api/me');
  setCsrf(r.csrf);
  return r;
}

const q = (params) => new URLSearchParams(params).toString();
const proj = (name) => `/api/projects/${encodeURIComponent(name)}`;

export const urls = {
  file: (project, ref, path, download = false) =>
    `${proj(project)}/file?${q({ ref, path, ...(download ? { download: '1' } : {}) })}`,
  zip: (project, ref) => `${proj(project)}/zip?${q({ ref })}`,
  preview: (project, ref, path, kind) => `${proj(project)}/preview?${q({ ref, path, kind })}`,
  detail: proj,
  log: (project, line) => `${proj(project)}/log?${q({ line })}`,
  tree: (project, ref) => `${proj(project)}/tree?${q({ ref })}`,
  forkProject: (project) => `${proj(project)}/fork-project`,
  forkLine: (project) => `${proj(project)}/fork-line`,
};
