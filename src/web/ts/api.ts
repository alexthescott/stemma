import type { SignedIn } from './model.js';

let csrf = '';
/** Names this page to the node, so the change events its own work causes can be told from others'. */
export const pageId = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, '0')).join('');
let onUnauthorized: () => void = () => {};

export class ApiError extends Error {
  declare status: number;
  declare body: any;
  /** What the server says would let this go through (e.g. `passkey`, `internal-ok`). */
  declare needs: string;
  constructor(status: number, message: string) { super(message); this.status = status; }
}

export function setCsrf(token: string | null | undefined) { csrf = token || ''; }
export function setUnauthorizedHandler(fn: () => void) { onUnauthorized = fn; }

// Changes to this computer's settings answer 403 `{ needs: 'passkey' }` until the admin confirms
// with a passkey made on this computer (see webauthn.ts). The page asks once and sends it again.
let confirmPasskey: (() => Promise<unknown>) | null = null;
export function setPasskeyConfirmer(fn: () => Promise<unknown>) { confirmPasskey = fn; }

/** The CSRF token, and the mark this computer's own server asks for: with no store it serves the
  *  page and accepts changes only from its own page. */
function changeHeaders(): Record<string, string> {
  return { 'x-csrf-token': csrf, 'x-stemma-local': '1', 'x-stemma-page': pageId };
}

// A wrong passkey or password answers 401 as well; that is a failed sign-in, not an expired session.
const isSignInAttempt = (url: string) => url.endsWith('/api/login') || url.includes('/api/webauthn/login/');

// A read or a sign-in that takes longer than this is treated as the node being gone. Any other
// change is waited for: saving or converting big files takes minutes, and giving up would show a
// failure for something the node goes on to do.
const TIMEOUT_MS = 20000;
// Reads can be asked again without harm; a change is never sent twice on its own.
const READ_RETRIES = 2;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** `fetch` that gives up after a while and turns "could not reach it" into an ApiError with status 0. */
async function fetchOnce(url: string, opts: RequestInit): Promise<Response> {
  const ctl = new AbortController();
  const timer = opts.method === 'GET' || isSignInAttempt(url) ? setTimeout(() => ctl.abort(), TIMEOUT_MS) : undefined;
  try {
    return await fetch(url, { ...opts, signal: ctl.signal });
  } catch {
    throw new ApiError(0, 'could not reach the node');
  } finally {
    clearTimeout(timer);
  }
}

async function send(method: string, url: string, opts: RequestInit): Promise<Response> {
  const retries = method === 'GET' ? READ_RETRIES : 0;
  for (let attempt = 0; ; attempt++) {
    try {
      return await fetchOnce(url, opts);
    } catch (e) {
      if (attempt >= retries) {
        window.dispatchEvent(new CustomEvent('stemma:node', { detail: { offline: true } }));
        throw e;
      }
      await sleep(300 * 2 ** attempt * (0.85 + Math.random() * 0.3));
    }
  }
}

async function request<T = unknown>(method: string, url: string, body?: unknown, retried = false): Promise<T> {
  const opts: RequestInit & { headers: Record<string, string> } = { method, headers: {}, credentials: 'same-origin' };
  if (body !== undefined) {
    opts.headers['content-type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  if (method !== 'GET') Object.assign(opts.headers, changeHeaders());
  const res = await send(method, url, opts);
  // This computer's own server says when the node it uses cannot be reached (see app.js's banner).
  if (res.status === 503 || res.headers.get('x-stemma-offline')) {
    const drive = !!res.headers.get('x-stemma-drive-missing');
    window.dispatchEvent(new CustomEvent('stemma:node', { detail: { offline: true, drive } }));
  } else if (res.ok && url.startsWith('/api/')) {
    window.dispatchEvent(new CustomEvent('stemma:node', { detail: { offline: false } }));
  }
  if (res.status === 401 && !isSignInAttempt(url)) {
    onUnauthorized();
    throw new ApiError(401, 'sign in to continue');
  }
  if (!res.ok) {
    let msg = res.statusText;
    let needs = '';
    let detail: unknown;
    try { const b = await res.json(); detail = b; msg = b.error || msg; needs = b.needs || ''; } catch { /* not json */ }
    if (res.status === 403 && needs === 'passkey' && confirmPasskey && !retried) {
      await confirmPasskey();
      return request<T>(method, url, body, true);
    }
    const failure = new ApiError(res.status, msg);
    failure.needs = needs;
    failure.body = detail; // the whole answer, for one that says more than `error` (e.g. `busy`)
    throw failure;
  }
  return res.json();
}

// The last answer this page got for each GET. A tab switch paints from it at once while the fresh
// answer is on its way; sign-out forgets it (see app.ts).
const seen = new Map<string, { body: unknown; asked: number }>();
let asked = 0;
export const lastSeen = <T = unknown>(url: string): T | undefined => seen.get(url)?.body as T | undefined;
export function forgetSeen() { seen.clear(); }

export const get = async <T = unknown>(url: string): Promise<T> => {
  const n = ++asked;
  const body = await request<T>('GET', url);
  // A slow answer to an older request must not replace a newer one that came back first.
  if ((seen.get(url)?.asked ?? 0) < n) seen.set(url, { body, asked: n });
  return body;
};

/** A read of something that is not an API answer (a file, a preview, a HEAD probe): same origin,
 * and the caller looks at the status itself. */
export const raw = (url: string, init: RequestInit = {}) => fetch(url, { credentials: 'same-origin', ...init });

/** Rejects with the node's status when it says no. */
export async function getText(url: string, init?: RequestInit): Promise<string> {
  const res = await raw(url, init);
  if (!res.ok) throw new ApiError(res.status, res.statusText);
  return res.text();
}

/** The first `limit` bytes of `url` as text. Asks for a range, and stops reading at `limit` even
 *  if the answer is the whole file (a proxy that drops Range), so a huge file never loads whole. */
export async function getTextUpTo(url: string, limit: number): Promise<string> {
  const res = await raw(url, { headers: { range: `bytes=0-${limit - 1}` } });
  if (!res.ok) throw new ApiError(res.status, res.statusText);
  if (!res.body) return (await res.text()).slice(0, limit);
  const reader = res.body.getReader();
  const parts: Uint8Array[] = [];
  let got = 0;
  while (got < limit) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value);
    got += value.length;
  }
  if (got >= limit) void reader.cancel();
  const all = new Uint8Array(Math.min(got, limit));
  let at = 0;
  for (const p of parts) {
    const take = p.subarray(0, all.length - at);
    all.set(take, at);
    at += take.length;
    if (at >= all.length) break;
  }
  // `fatal: false`: a cut in the middle of a character shows as one replacement mark.
  return new TextDecoder('utf-8', { fatal: false }).decode(all);
}

/** Whether a HEAD of `url` answers 200 (asking is what makes the node build a preview). */
export const answers = (url: string) => raw(url, { method: 'HEAD' }).then((r) => r.status === 200, () => false);

export const post = <T = unknown>(url: string, body?: unknown) => request<T>('POST', url, body ?? {});

export async function login(name: string, password: string) {
  const r = await post<SignedIn>('/api/login', { name, password });
  setCsrf(r.csrf);
  return r;
}

export async function restoreSession() {
  const r = await get<SignedIn>('/api/me');
  setCsrf(r.csrf);
  return r;
}

const q = (params: Record<string, string>) => new URLSearchParams(params).toString();
const proj = (name: string) => `/api/projects/${encodeURIComponent(name)}`;

export const deleteProjectUrl = (project: string) => `${proj(project)}?${q({ confirm: project })}`;

export const urls = {
  file: (project: string, ref: string, path: string, download = false) =>
    `${proj(project)}/file?${q({ ref, path, ...(download ? { download: '1' } : {}) })}`,
  zip: (project: string, ref: string, path?: string) => `${proj(project)}/zip?${q({ ref, ...(path ? { path } : {}) })}`,
  preview: (project: string, ref: string, path: string, kind: string) => `${proj(project)}/preview?${q({ ref, path, kind })}`,
  detail: proj,
  log: (project: string, line: string, all = false, path = '') => `${proj(project)}/log?${q({ line, ...(all ? { all: '1' } : {}), ...(path ? { path } : {}) })}`,
  tree: (project: string, ref: string) => `${proj(project)}/tree?${q({ ref })}`,
  forkLine: (project: string) => `${proj(project)}/fork-line`,
  remove: (project: string) => `${proj(project)}/remove`,
  edit: (project: string) => `${proj(project)}/edit`,
  purge: (project: string) => `${proj(project)}/purge`,
  archive: (project: string) => `${proj(project)}/archive`,
  restore: (project: string) => `${proj(project)}/restore`,
  folder: (project: string) => `${proj(project)}/folder`,
  plate: (project: string) => `${proj(project)}/plate`,
  cover: (project: string, version?: string | null) => `${proj(project)}/cover${version ? `?v=${version}` : ''}`,
  peerSync: (project: string) => `${proj(project)}/peer-sync`,
  projectNodes: (project: string) => `${proj(project)}/nodes`,
  projectNode: (project: string, peer: string) => `${proj(project)}/nodes/${encodeURIComponent(peer)}`,
  dismissRemoval: (project: string, id: number) => `${proj(project)}/removals/${id}/dismiss`,
};

/** PUT/POST a raw file body with progress callbacks (fetch can't report upload progress). */
export function sendFile(method: string, url: string, file: XMLHttpRequestBodyInit, onProgress?: (loaded: number) => void): Promise<any> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open(method, url);
    for (const [name, value] of Object.entries(changeHeaders())) xhr.setRequestHeader(name, value);
    xhr.setRequestHeader('content-type', 'application/octet-stream');
    // A dead mobile connection can leave a request open forever; with no progress for a minute it
    // is given up, so the upload's retry takes over.
    let stall = 0;
    const watch = () => { clearTimeout(stall); stall = window.setTimeout(() => xhr.abort(), UPLOAD_STALL_MS); };
    xhr.upload.onprogress = (e) => { watch(); if (e.lengthComputable) onProgress?.(e.loaded); };
    xhr.onloadend = () => clearTimeout(stall);
    xhr.onabort = () => reject(new ApiError(0, 'the upload stalled'));
    xhr.onload = () => {
      let body: any = null;
      try { body = JSON.parse(xhr.responseText); } catch { /* not json */ }
      if (xhr.status === 401) { onUnauthorized(); reject(new ApiError(401, 'sign in to continue')); }
      else if (xhr.status >= 200 && xhr.status < 300) resolve(body);
      else {
        const err = new ApiError(xhr.status, body?.error || xhr.statusText);
        err.body = body; // e.g. {offset} when a piece arrives out of step
        reject(err);
      }
    };
    xhr.onerror = () => reject(new ApiError(0, 'network error during upload'));
    xhr.send(file);
    watch();
  });
}

const UPLOAD_STALL_MS = 60_000;

export const del = (url: string) => request('DELETE', url);

export const uploadUrls = {
  create: (project: string) => `${proj(project)}/uploads`,
  file: (id: string, path: string) => `/api/uploads/${id}/file?${q({ path })}`,
  zip: (id: string) => `/api/uploads/${id}/zip`,
  summary: (id: string, mode: string) => `/api/uploads/${id}?${q({ mode })}`,
  commit: (id: string) => `/api/uploads/${id}/commit`,
  abort: (id: string) => `/api/uploads/${id}`,
  parts: (id: string) => `/api/uploads/${id}/parts`,
  part: (id: string, part: number, offset: number) => `/api/uploads/${id}/parts/${part}?offset=${offset}`,
  partStatus: (id: string, part: number) => `/api/uploads/${id}/parts/${part}`,
  partFinish: (id: string, part: number) => `/api/uploads/${id}/parts/${part}/finish`,
};

export const accountUrls = {
  users: '/api/users',
  user: (name: string) => `/api/users/${encodeURIComponent(name)}`,
  invite: (name: string) => `/api/users/${encodeURIComponent(name)}/invite`,
  role: (name: string) => `/api/users/${encodeURIComponent(name)}/role`,
  password: '/api/me/password',
  name: '/api/me/name',
  tokens: '/api/tokens',
  token: (id: string) => `/api/tokens/${encodeURIComponent(id)}`,
  invitePublic: (token: string) => `/api/invites/${encodeURIComponent(token)}`,
};

/** Accept an invite: sets the password and starts a session. */
export async function acceptInvite(token: string, password: string) {
  const r = await post<SignedIn>(accountUrls.invitePublic(token), { password });
  setCsrf(r.csrf);
  return r;
}

export const shareUrls = {
  access: (project: string) => `${proj(project)}/access`,
  members: (project: string) => `${proj(project)}/members`,
  member: (project: string, user: string) => `${proj(project)}/members/${encodeURIComponent(user)}`,
  people: '/api/people',
};

export const lineUrls = {
  remove: (project: string) => `${proj(project)}/delete-line`,
  deleted: (project: string) => `${proj(project)}/deleted-lines`,
  restore: (project: string) => `${proj(project)}/restore-line`,
  purge: (project: string) => `${proj(project)}/purge-line`,
  undoMerge: (project: string) => `${proj(project)}/undo-merge`,
};

export const mergeUrls = {
  preview: (project: string, from: string, into: string) => `${proj(project)}/merge-preview?${q({ from, into })}`,
  merge: (project: string) => `${proj(project)}/merge`,
};
