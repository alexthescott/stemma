// Same rules as src/client/webcache.rs: only what is named here is kept, and while the node answers
// it is always asked. Never answers a Range request: one answered by a service worker breaks iOS scrubbing.

// A classic script, not a module: module service workers are too new for the iPhones this runs on.
// The DOM and worker type libraries conflict, so the few worker types used are spelled out here.
interface FetchEventLike extends Event { request: Request; respondWith(r: Promise<Response>): void }
interface ExtendableEventLike extends Event { waitUntil(p: Promise<unknown>): void }
interface MessageEventLike extends Event { data: unknown }
interface WorkerScope {
  addEventListener(type: 'install' | 'activate', fn: (e: ExtendableEventLike) => void): void;
  addEventListener(type: 'fetch', fn: (e: FetchEventLike) => void): void;
  addEventListener(type: 'message', fn: (e: MessageEventLike & ExtendableEventLike) => void): void;
  clients: { claim(): Promise<void> };
  skipWaiting(): Promise<void>;
  location: Location;
}
const worker = self as unknown as WorkerScope;

const SHELL = 'stemma-shell-v1';
const DATA = 'stemma-data-v1';
// Written by the page (offline.ts), never here: only kept so a new worker doesn't clear it.
const AUDIO = 'stemma-audio-v1';
const PREVIEW_KINDS = ['thumb256', 'thumb1024', 'waveform'];
const MAX_PREVIEWS = 1500;
const MAX_LISTINGS = 200;
const TRIM_EVERY = 25;
let sinceTrim = 0;
const OFFLINE_HEADER = 'x-stemma-offline';

type Kept = 'validated' | 'listing' | null;

function classify(url: URL): Kept {
  const parts = url.pathname.replace(/^\//, '').split('/');
  if (parts[0] !== 'api') return null;
  if (parts[1] === 'users' || parts[1] === 'people') return parts.length === 4 && parts[3] === 'avatar' ? 'validated' : null;
  if (parts[1] !== 'projects') return null;
  if (parts.length === 2 || parts.length === 3) return 'listing';
  if (parts.length !== 4) return null;
  if (parts[3] === 'log') return 'listing';
  if (parts[3] === 'tree' || parts[3] === 'cover') return 'validated';
  if (parts[3] === 'preview' && !url.searchParams.has('retry') && PREVIEW_KINDS.includes(url.searchParams.get('kind') ?? '')) return 'validated';
  return null;
}

function offlineCopy(kept: Response): Response {
  const headers = new Headers(kept.headers);
  headers.set(OFFLINE_HEADER, '1');
  headers.set('cache-control', 'no-store');
  return new Response(kept.body, { status: kept.status, statusText: kept.statusText, headers });
}

const noNode = () => new Response(
  JSON.stringify({ error: 'no node is reachable from this device', offline: true }),
  { status: 503, headers: { 'content-type': 'application/json', [OFFLINE_HEADER]: '1' } },
);

async function trim(cache: Cache, kind: Kept, limit: number) {
  const mine = (await cache.keys()).filter((r) => classify(new URL(r.url)) === kind);
  await Promise.all(mine.slice(0, Math.max(0, mine.length - limit)).map((r) => cache.delete(r)));
}

async function keep(request: Request, response: Response, kind: Kept) {
  try {
    const cache = await caches.open(DATA);
    const etag = response.headers.get('etag');
    if (etag && (await cache.match(request))?.headers.get('etag') === etag) return;
    await cache.put(request, response);
    // Reading every key costs more than the few extra answers kept in between.
    if (sinceTrim++ % TRIM_EVERY === 0) await trim(cache, kind, kind === 'validated' ? MAX_PREVIEWS : MAX_LISTINGS);
  } catch { /* full, or storage is blocked: this answer just is not kept */ }
}

async function apiGet(request: Request, kind: Kept): Promise<Response> {
  let response: Response;
  try {
    response = await fetch(request);
  } catch {
    const kept = kind && await (await caches.open(DATA)).match(request);
    return kept ? offlineCopy(kept) : noNode();
  }
  if (kind) {
    // The node no longer gives this to this person, so no copy may outlive that.
    if ([401, 403, 404].includes(response.status)) await (await caches.open(DATA)).delete(request).catch(() => false);
    else if (response.status === 200) void keep(request, response.clone(), kind);
  }
  return response;
}

async function shellGet(request: Request): Promise<Response> {
  const cache = await caches.open(SHELL);
  // This build's files never change. Another build's address may answer with this build's file, not
  // marked immutable, so only a marked copy is good without asking.
  if (new URL(request.url).pathname.startsWith('/v/')) {
    const kept = await cache.match(request);
    if (kept?.headers.get('cache-control')?.includes('immutable')) return kept;
  }
  try {
    const response = await fetch(request);
    if (response.ok) void cache.put(request, response.clone()).catch(() => {});
    return response;
  } catch {
    const kept = await cache.match(request, { ignoreSearch: request.mode === 'navigate' })
      ?? (request.mode === 'navigate' ? await cache.match('/index.html') ?? await cache.match('/') : undefined);
    return kept ?? Response.error();
  }
}

worker.addEventListener('install', (e) => { e.waitUntil(worker.skipWaiting()); });

worker.addEventListener('activate', (e) => {
  e.waitUntil((async () => {
    const current = [SHELL, DATA, AUDIO];
    await Promise.all((await caches.keys())
      .filter((n) => n.startsWith('stemma-') && !current.includes(n))
      .map((n) => caches.delete(n)));
    await worker.clients.claim();
  })());
});

// The page sends what it loaded before this worker was in control, so a first visit works offline.
worker.addEventListener('message', (e) => {
  const urls = (e.data as { shell?: unknown })?.shell;
  if (!Array.isArray(urls)) return;
  e.waitUntil((async () => {
    const cache = await caches.open(SHELL);
    await Promise.all(urls.map((u) => cache.add(String(u)).catch(() => {})));
    // Each build's assets have their own addresses, so the earlier builds' would pile up.
    const wanted = new Set(urls.map((u) => new URL(String(u), worker.location.origin).pathname));
    await Promise.all((await cache.keys())
      .filter((r) => { const p = new URL(r.url).pathname; return p.startsWith('/v/') && !wanted.has(p); })
      .map((r) => cache.delete(r)));
  })());
});

// The share sheet (manifest `share_target`) POSTs files to /share-in. They go into IndexedDB, as
// blobs the browser keeps on disk, and the person lands on a page that asks which project.
const SHARE_DB = 'stemma-share-in';
function saveShared(files: File[]): Promise<void> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open(SHARE_DB, 1);
    open.onupgradeneeded = () => { open.result.createObjectStore('files', { autoIncrement: true }); };
    open.onerror = () => reject(open.error);
    open.onblocked = () => reject(new Error('the browser is holding the share store open'));
    open.onsuccess = () => {
      const db = open.result;
      try {
        const tx = db.transaction('files', 'readwrite');
        for (const f of files) tx.objectStore('files').add({ name: f.name, type: f.type, blob: f });
        tx.oncomplete = () => { db.close(); resolve(); };
        // A full disk aborts the transaction instead of erroring it.
        tx.onabort = () => { db.close(); reject(tx.error ?? new Error('the files could not be kept (no room?)')); };
      } catch (e) { db.close(); reject(e); }
    };
  });
}

async function shareIn(request: Request): Promise<Response> {
  let failed = '';
  try {
    const form = await request.formData();
    const files = form.getAll('files').filter((v): v is File => typeof v !== 'string' && v.size > 0);
    if (files.length) await saveShared(files);
  } catch (e) {
    failed = (e as Error)?.name === 'QuotaExceededError' ? 'room' : 'kept';
  }
  // The page says so when the files could not be kept, rather than that nothing was shared.
  return Response.redirect(failed ? `/#/share-in?failed=${failed}` : '/#/share-in', 303);
}

worker.addEventListener('fetch', (e) => {
  const { request } = e;
  if (request.method === 'POST' && new URL(request.url).pathname === '/share-in' && new URL(request.url).origin === worker.location.origin) {
    e.respondWith(shareIn(request));
    return;
  }
  if (request.method !== 'GET' || request.headers.has('range')) return;
  const url = new URL(request.url);
  if (url.origin !== worker.location.origin) return;
  // A visitor's share link is none of the app's business: nothing of it is kept here.
  if (url.pathname.startsWith('/s/')) return;
  if (url.pathname.startsWith('/api/')) {
    const kind = classify(url);
    // Files and streams must go straight to the network, online or off.
    if (!kind && /\/(file|zip)$/.test(url.pathname)) return;
    if (!kind && url.pathname.endsWith('/preview')) return;
    e.respondWith(apiGet(request, kind));
    return;
  }
  e.respondWith(shellGet(request));
});
