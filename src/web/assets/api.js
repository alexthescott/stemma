let csrf = '';
export const pageId = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, '0')).join('');
let onUnauthorized = () => { };
export class ApiError extends Error {
    constructor(status, message) { super(message); this.status = status; }
}
export function setCsrf(token) { csrf = token || ''; }
export function setUnauthorizedHandler(fn) { onUnauthorized = fn; }
let confirmPasskey = null;
export function setPasskeyConfirmer(fn) { confirmPasskey = fn; }
function changeHeaders() {
    return { 'x-csrf-token': csrf, 'x-stemma-local': '1', 'x-stemma-page': pageId };
}
const isSignInAttempt = (url) => url.endsWith('/api/login') || url.includes('/api/webauthn/login/');
const TIMEOUT_MS = 20000;
const READ_RETRIES = 2;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function fetchOnce(url, opts) {
    const ctl = new AbortController();
    const timer = opts.method === 'GET' || isSignInAttempt(url) ? setTimeout(() => ctl.abort(), TIMEOUT_MS) : undefined;
    try {
        return await fetch(url, { ...opts, signal: ctl.signal });
    }
    catch {
        throw new ApiError(0, 'could not reach the node');
    }
    finally {
        clearTimeout(timer);
    }
}
async function send(method, url, opts) {
    const retries = method === 'GET' ? READ_RETRIES : 0;
    for (let attempt = 0;; attempt++) {
        try {
            return await fetchOnce(url, opts);
        }
        catch (e) {
            if (attempt >= retries) {
                window.dispatchEvent(new CustomEvent('stemma:node', { detail: { offline: true } }));
                throw e;
            }
            await sleep(300 * 2 ** attempt * (0.85 + Math.random() * 0.3));
        }
    }
}
export const nodeIsAway = (res) => [502, 503, 504].includes(res.status) || (res.status >= 520 && res.status <= 530)
    || !!res.headers.get('x-stemma-offline');
async function request(method, url, body, retried = false) {
    const opts = { method, headers: {}, credentials: 'same-origin' };
    if (body !== undefined) {
        opts.headers['content-type'] = 'application/json';
        opts.body = JSON.stringify(body);
    }
    if (method !== 'GET')
        Object.assign(opts.headers, changeHeaders());
    const res = await send(method, url, opts);
    if (nodeIsAway(res)) {
        const drive = !!res.headers.get('x-stemma-drive-missing');
        window.dispatchEvent(new CustomEvent('stemma:node', { detail: { offline: true, drive } }));
    }
    else if (res.ok && url.startsWith('/api/')) {
        window.dispatchEvent(new CustomEvent('stemma:node', { detail: { offline: false } }));
    }
    if (res.status === 401 && !isSignInAttempt(url)) {
        onUnauthorized();
        throw new ApiError(401, 'sign in to continue');
    }
    if (!res.ok) {
        let msg = res.statusText;
        let needs = '';
        let detail;
        try {
            const b = await res.json();
            detail = b;
            msg = b.error || msg;
            needs = b.needs || '';
        }
        catch { }
        if (res.status === 403 && needs === 'passkey' && confirmPasskey && !retried) {
            await confirmPasskey();
            return request(method, url, body, true);
        }
        const failure = new ApiError(res.status, msg);
        failure.needs = needs;
        failure.body = detail;
        throw failure;
    }
    return res.json();
}
export const get = (url) => request('GET', url);
export const raw = (url, init = {}) => fetch(url, { credentials: 'same-origin', ...init });
export async function getText(url, init) {
    const res = await raw(url, init);
    if (!res.ok)
        throw new ApiError(res.status, res.statusText);
    return res.text();
}
export async function getTextUpTo(url, limit) {
    const res = await raw(url, { headers: { range: `bytes=0-${limit - 1}` } });
    if (!res.ok)
        throw new ApiError(res.status, res.statusText);
    if (!res.body)
        return (await res.text()).slice(0, limit);
    const reader = res.body.getReader();
    const parts = [];
    let got = 0;
    while (got < limit) {
        const { done, value } = await reader.read();
        if (done)
            break;
        parts.push(value);
        got += value.length;
    }
    if (got >= limit)
        void reader.cancel();
    const all = new Uint8Array(Math.min(got, limit));
    let at = 0;
    for (const p of parts) {
        const take = p.subarray(0, all.length - at);
        all.set(take, at);
        at += take.length;
        if (at >= all.length)
            break;
    }
    return new TextDecoder('utf-8', { fatal: false }).decode(all);
}
export const answers = (url) => raw(url, { method: 'HEAD' }).then((r) => r.status === 200, () => false);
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
export const deleteProjectUrl = (project) => `${proj(project)}?${q({ confirm: project })}`;
export const urls = {
    file: (project, ref, path, download = false) => `${proj(project)}/file?${q({ ref, path, ...(download ? { download: '1' } : {}) })}`,
    zip: (project, ref, path) => `${proj(project)}/zip?${q({ ref, ...(path ? { path } : {}) })}`,
    preview: (project, ref, path, kind) => `${proj(project)}/preview?${q({ ref, path, kind })}`,
    detail: proj,
    log: (project, line, all = false, path = '') => `${proj(project)}/log?${q({ line, ...(all ? { all: '1' } : {}), ...(path ? { path } : {}) })}`,
    tree: (project, ref) => `${proj(project)}/tree?${q({ ref })}`,
    forkLine: (project) => `${proj(project)}/fork-line`,
    remove: (project) => `${proj(project)}/remove`,
    edit: (project) => `${proj(project)}/edit`,
    purge: (project) => `${proj(project)}/purge`,
    archive: (project) => `${proj(project)}/archive`,
    restore: (project) => `${proj(project)}/restore`,
    folder: (project) => `${proj(project)}/folder`,
    plate: (project) => `${proj(project)}/plate`,
    cover: (project, version) => `${proj(project)}/cover${version ? `?v=${version}` : ''}`,
    peerSync: (project) => `${proj(project)}/peer-sync`,
    projectNodes: (project) => `${proj(project)}/nodes`,
    projectNode: (project, peer) => `${proj(project)}/nodes/${encodeURIComponent(peer)}`,
    dismissRemoval: (project, id) => `${proj(project)}/removals/${id}/dismiss`,
};
export function sendFile(method, url, file, onProgress) {
    return new Promise((resolve, reject) => {
        const xhr = new XMLHttpRequest();
        xhr.open(method, url);
        for (const [name, value] of Object.entries(changeHeaders()))
            xhr.setRequestHeader(name, value);
        xhr.setRequestHeader('content-type', 'application/octet-stream');
        let stall = 0;
        const watch = () => { clearTimeout(stall); stall = window.setTimeout(() => xhr.abort(), UPLOAD_STALL_MS); };
        xhr.upload.onprogress = (e) => { watch(); if (e.lengthComputable)
            onProgress?.(e.loaded); };
        xhr.onloadend = () => clearTimeout(stall);
        xhr.onabort = () => reject(new ApiError(0, 'the upload stalled'));
        xhr.onload = () => {
            let body = null;
            try {
                body = JSON.parse(xhr.responseText);
            }
            catch { }
            if (xhr.status === 401) {
                onUnauthorized();
                reject(new ApiError(401, 'sign in to continue'));
            }
            else if (xhr.status >= 200 && xhr.status < 300)
                resolve(body);
            else {
                const err = new ApiError(xhr.status, body?.error || xhr.statusText);
                err.body = body;
                reject(err);
            }
        };
        xhr.onerror = () => reject(new ApiError(0, 'network error during upload'));
        xhr.send(file);
        watch();
    });
}
const UPLOAD_STALL_MS = 60_000;
export const del = (url) => request('DELETE', url);
export const uploadUrls = {
    create: (project) => `${proj(project)}/uploads`,
    file: (id, path) => `/api/uploads/${id}/file?${q({ path })}`,
    zip: (id) => `/api/uploads/${id}/zip`,
    summary: (id, mode) => `/api/uploads/${id}?${q({ mode })}`,
    commit: (id) => `/api/uploads/${id}/commit`,
    abort: (id) => `/api/uploads/${id}`,
    parts: (id) => `/api/uploads/${id}/parts`,
    part: (id, part, offset) => `/api/uploads/${id}/parts/${part}?offset=${offset}`,
    partStatus: (id, part) => `/api/uploads/${id}/parts/${part}`,
    partFinish: (id, part) => `/api/uploads/${id}/parts/${part}/finish`,
};
export const accountUrls = {
    users: '/api/users',
    user: (name) => `/api/users/${encodeURIComponent(name)}`,
    invite: (name) => `/api/users/${encodeURIComponent(name)}/invite`,
    role: (name) => `/api/users/${encodeURIComponent(name)}/role`,
    password: '/api/me/password',
    name: '/api/me/name',
    tokens: '/api/tokens',
    token: (id) => `/api/tokens/${encodeURIComponent(id)}`,
    invitePublic: (token) => `/api/invites/${encodeURIComponent(token)}`,
};
export async function acceptInvite(token, password) {
    const r = await post(accountUrls.invitePublic(token), { password });
    setCsrf(r.csrf);
    return r;
}
export const shareUrls = {
    access: (project) => `${proj(project)}/access`,
    members: (project) => `${proj(project)}/members`,
    member: (project, user) => `${proj(project)}/members/${encodeURIComponent(user)}`,
    people: '/api/people',
};
export const lineUrls = {
    remove: (project) => `${proj(project)}/delete-line`,
    deleted: (project) => `${proj(project)}/deleted-lines`,
    restore: (project) => `${proj(project)}/restore-line`,
    purge: (project) => `${proj(project)}/purge-line`,
    undoMerge: (project) => `${proj(project)}/undo-merge`,
};
export const mergeUrls = {
    preview: (project, from, into) => `${proj(project)}/merge-preview?${q({ from, into })}`,
    merge: (project) => `${proj(project)}/merge`,
};
