// Drives the web UI in a headless Edge/Chrome against a THROWAWAY pair of nodes with mock data,
// checks the Storage and Nodes pages end to end (link, directions, fetch, push, limit) and, with
// --shots <dir>, writes the README screenshots. It never touches a real library: it makes its own
// temporary data directories, serves on spare localhost ports, and shuts everything down.
//
//   cargo build && node tools/ui_check.mjs [--shots docs/screenshots] [--keep]
//
// No dependencies: Node 22+ (global WebSocket) and a Chromium-family browser. Set BROWSER=/path
// to choose one. It does not move your mouse or take over the screen (headless, DevTools only).

import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, readFileSync, mkdirSync, existsSync, rmSync, realpathSync, readdirSync, renameSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'node:net';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const BIN = process.env.STEMMA_BIN || join(root, 'target/debug/stemma');
const args = process.argv.slice(2);
const shotsDir = args.includes('--shots') ? resolve(args[args.indexOf('--shots') + 1]) : null;
const keep = args.includes('--keep');
const PASSWORD = 'correct horse battery';
const A_PORT = 18480, B_PORT = 18481, LOCAL_PORT = 18482, SETUP_PORT = 18483, CDP_PORT = 19333;

const BROWSERS = [
  process.env.BROWSER,
  '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/microsoft-edge',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
].filter(Boolean);
const browserPath = BROWSERS.find((p) => existsSync(p));
if (!browserPath) { console.error('No Chromium-family browser found; set BROWSER=/path/to/it'); process.exit(2); }
if (!existsSync(BIN)) { console.error(`Build first: cargo build (${BIN} not found)`); process.exit(2); }

const tmp = mkdtempSync(join(tmpdir(), 'stemma-ui-'));
const procs = [];
let passed = 0;
const failures = [];
const check = (ok, what) => { if (ok) { passed++; console.log(`  ok   ${what}`); } else { failures.push(what); console.log(`  FAIL ${what}`); } };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function cli(store, argv, input) {
  const r = spawnSync(BIN, ['--data-dir', store, ...argv], { input, encoding: 'utf8', env: { ...process.env, STEMMA_CLIENT_DIR: join(tmp, 'client') } });
  if (r.status !== 0) throw new Error(`stemma ${argv.join(' ')} failed:\n${r.stdout}${r.stderr}`);
  return r.stdout;
}

function noise(len, seed) {
  const b = Buffer.alloc(len);
  let x = (BigInt(seed) * 0x9E3779B97F4A7C15n) | 1n;
  for (let i = 0; i < len; i++) { x ^= (x << 13n) & 0xFFFFFFFFFFFFFFFFn; x ^= x >> 7n; x ^= (x << 17n) & 0xFFFFFFFFFFFFFFFFn; b[i] = Number((x >> 24n) & 0xFFn); }
  return b;
}
function folder(name, files) {
  const dir = join(tmp, 'src', name);
  for (const [p, data] of Object.entries(files)) {
    const full = join(dir, p);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, data);
  }
  return dir;
}

function serve(store, port) {
  // A node reads the client config directory for its own folder links; keep it to this run's, never the real one.
  const p = spawn(BIN, ['--data-dir', store, 'serve', '--bind', `127.0.0.1:${port}`, '--no-prebuild'], { stdio: 'ignore', env: { ...process.env, STEMMA_CLIENT_DIR: join(tmp, 'client') } });
  procs.push(p);
  return p;
}
async function waitHttp(url) {
  for (let i = 0; i < 100; i++) { try { const r = await fetch(url); if (r.ok) return; } catch { /* not yet */ } await sleep(100); }
  throw new Error(`${url} never came up`);
}

// ---- minimal DevTools client ----
class Page {
  constructor(ws) { this.ws = ws; this.id = 0; this.pending = new Map(); ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && this.pending.has(d.id)) { const { res, rej } = this.pending.get(d.id); this.pending.delete(d.id); d.error ? rej(new Error(d.error.message)) : res(d.result); } }; }
  send(method, params = {}) { const id = ++this.id; this.ws.send(JSON.stringify({ id, method, params })); return new Promise((res, rej) => this.pending.set(id, { res, rej })); }
  async eval(expr) {
    const r = await this.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  }
  async waitFor(expr, what, ms = 15000) {
    const end = Date.now() + ms;
    while (Date.now() < end) { try { if (await this.eval(`!!(${expr})`)) return true; } catch { /* page navigating */ } await sleep(120); }
    const seen = await this.eval("document.body.innerText.slice(0, 400)").catch(() => '(page not readable)');
    throw new Error(`timed out waiting for: ${what}\nthe page said: ${seen}`);
  }
  async go(hash) { await this.eval(`location.hash = ${JSON.stringify(hash)}`); await sleep(150); }
  async click(selector, text) {
    const ok = await this.eval(`(() => { const els = [...document.querySelectorAll(${JSON.stringify(selector)})]; const el = ${text ? `els.find((e) => e.textContent.trim().includes(${JSON.stringify(text)}))` : 'els[0]'}; if (!el) return false; el.click(); return true; })()`);
    if (!ok) throw new Error(`nothing to click: ${selector} ${text || ''}`);
  }
  text(selector = 'body') { return this.eval(`document.querySelector(${JSON.stringify(selector)})?.innerText ?? ''`); }
  async shot(name, { full = true } = {}) {
    if (!shotsDir) return;
    mkdirSync(shotsDir, { recursive: true });
    const r = await this.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: full });
    writeFileSync(join(shotsDir, name), Buffer.from(r.data, 'base64'));
  }
  async theme(t) {
    await this.eval(`(async () => { const csrf = (await fetch('/api/me').then((r) => r.json())).csrf; await fetch('/api/me/prefs', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify({ theme: ${JSON.stringify(t)} }) }); })()`);
    await this.eval('location.reload()');
    await sleep(800);
    await this.waitFor("document.querySelector('.topbar')", 'page after changing theme');
  }
  async size(w, h, mobile = false) {
    await this.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
  }
}

/** Throws if something already listens on `port`: a node left over from an earlier run would
 *  answer in place of this run's, and its old data makes checks fail for no reason. */
function portFree(port) {
  return new Promise((ok, fail) => {
    const srv = createServer();
    srv.once('error', () => fail(new Error(`port ${port} is in use (a node left from an earlier run? see \`lsof -nP -iTCP:${port} -sTCP:LISTEN\`)`)));
    srv.listen(port, '127.0.0.1', () => srv.close(() => ok()));
  });
}

async function main() {
  for (const port of [A_PORT, B_PORT, LOCAL_PORT, SETUP_PORT, CDP_PORT]) await portFree(port);
  console.log('Setting up two throwaway nodes\u2026');
  const A = join(tmp, 'mini'), B = join(tmp, 'laptop');
  mkdirSync(join(tmp, 'client'), { recursive: true });
  for (const s of [A, B]) cli(s, ['init', '--password-stdin'], `${PASSWORD}\n`);

  // Mock library on the Mac Mini ("A"): an album, a fork of it, and a field-recording set.
  const album = folder('album', { 'song.wav': noise(4_200_000, 1), 'stems/drums.wav': noise(2_600_000, 2), 'notes.txt': 'first mix\n', 'cover/art.png': noise(90_000, 3) });
  cli(A, ['project', 'create', 'Night Drive']);
  cli(A, ['snapshot', 'Night Drive', '--dir', album, '--author', 'admin', '-m', 'first mix']);
  cli(A, ['fork-project', 'Night Drive', '--from', 'main', '--name', 'Night Drive (remix)']);
  const field = folder('field', { 'rain.flac': noise(3_100_000, 4), 'notes.md': '# field recordings\n' });
  cli(A, ['project', 'create', 'Field Recordings']);
  cli(A, ['snapshot', 'Field Recordings', '--dir', field, '-m', 'rain at the pier']);
  // A project with two lines that both edited notes.txt, for the merge flow and line deletion.
  const l0 = folder('lines0', { 'notes.txt': 'one\n', 'kick.txt': 'kick\n' });
  const l1 = folder('lines1', { 'notes.txt': 'main edit\n', 'kick.txt': 'kick\n' });
  const l2 = folder('lines2', { 'notes.txt': 'take edit\n', 'kick.txt': 'kick\n', 'new.txt': 'only on take-2\n' });
  cli(A, ['project', 'create', 'Lines Test']);
  cli(A, ['snapshot', 'Lines Test', '--dir', l0, '-m', 'base']);
  cli(A, ['fork', 'Lines Test', '--from', 'main', '--line', 'take-2']);
  cli(A, ['snapshot', 'Lines Test', '--dir', l1, '-m', 'main edit']);
  cli(A, ['snapshot', 'Lines Test', '--dir', l2, '--line', 'take-2', '-m', 'take edit']);
  // The laptop ("B") has its own sketch pad.
  const sketch = folder('sketch', { 'idea.wav': noise(1_800_000, 5), 'todo.txt': 'finish the bridge\n' });
  cli(B, ['project', 'create', 'Sketches']);
  cli(B, ['snapshot', 'Sketches', '--dir', sketch, '-m', 'first idea']);

  const nodeA = serve(A, A_PORT); serve(B, B_PORT);
  await Promise.all([waitHttp(`http://127.0.0.1:${A_PORT}/healthz`), waitHttp(`http://127.0.0.1:${B_PORT}/healthz`)]);
  // The mini is opened at `localhost`, the one address a passkey for this computer works at (changes
  // to its settings need one); the laptop by IP, like a node somewhere else.
  const aUrl = `http://localhost:${A_PORT}`, bUrl = `http://127.0.0.1:${B_PORT}`;

  // The laptop links to the mini the usual way (invite code made in the browser below), and the mini
  // links to the laptop from the browser so its Nodes page has something to show.
  const bCode = cli(B, ['peer', 'invite']).match(/Pairing code: (\S+)/)[1];

  console.log('Starting the browser\u2026');
  const profile = join(tmp, 'profile');
  const b = spawn(browserPath, ['--headless=new', `--remote-debugging-port=${CDP_PORT}`, `--user-data-dir=${profile}`, '--no-first-run', '--no-default-browser-check', '--hide-scrollbars', '--disable-gpu', 'about:blank'], { stdio: 'ignore' });
  procs.push(b);
  let wsUrl;
  for (let i = 0; i < 100 && !wsUrl; i++) { try { const l = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`)).json(); wsUrl = l.find((t) => t.type === 'page')?.webSocketDebuggerUrl; } catch { /* starting */ } if (!wsUrl) await sleep(150); }
  if (!wsUrl) throw new Error('browser did not start');
  const ws = new WebSocket(wsUrl);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
  const page = new Page(ws);
  await page.send('Page.enable'); await page.send('Runtime.enable');
  await page.size(1280, 900);
  // Screenshots are dark. Pages with no account (client mode) follow the system's choice, so ask for dark there too.
  await page.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
  const errors = [];
  page.ws.addEventListener('message', (m) => { const d = JSON.parse(m.data); if (d.method === 'Runtime.exceptionThrown') errors.push(d.params.exceptionDetails.exception?.description || d.params.exceptionDetails.text); });

  console.log('Sign in');
  await page.send('Page.navigate', { url: `${aUrl}/#/login` });
  await page.waitFor("document.querySelector('input[name=name]')", 'login form');
  await page.eval(`(() => { document.querySelector('input[name=name]').value = 'admin'; document.querySelector('input[name=password]').value = ${JSON.stringify(PASSWORD)}; document.querySelector('form').requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.topbar')", 'top bar after login');
  await page.theme('dark'); // screenshots are dark; the light theme is still checked further down

  // ---------- changes to this computer need a passkey ----------
  // A virtual authenticator stands in for Touch ID: it answers every prompt as a verified user.
  await page.send('WebAuthn.enable', { enableUI: false });
  const { authenticatorId } = await page.send('WebAuthn.addVirtualAuthenticator', { options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true } });
  const limitPost = (gb) => `fetch('/api/me').then((r) => r.json()).then((m) => fetch('/api/storage/limit', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': m.csrf }, body: JSON.stringify({ limit_bytes: ${gb} * 1e9 }) })).then(async (r) => ({ status: r.status, body: await r.json() }))`;
  const before = await page.eval(limitPost(500));
  check(before.status === 403 && before.body.needs === 'passkey', 'a change to this computer is refused until the admin confirms with a passkey');
  // The page's own modules, at the versioned address it loaded them from (one instance each).
  const mod = (file) => `import(document.querySelector('script[type=module]').src.replace(/app\\.js$/, '${file}'))`;
  await page.eval(`${mod('webauthn.js')}.then((m) => m.registerPasskey('ui check', ${JSON.stringify(PASSWORD)}))`);
  const keys = await page.send('WebAuthn.getCredentials', { authenticatorId });
  check(keys.credentials.length === 1, 'a passkey for this computer is made at http://localhost');
  // The page's own request helper asks for the passkey and sends the change again by itself.
  await page.eval(`${mod('api.js')}.then((m) => m.post('/api/storage/limit', { limit_bytes: 500e9 }))`);
  const after = await page.eval(limitPost(500));
  check(after.status === 200, 'after the passkey prompt the page’s changes go through');
  // ---------- profile pictures ----------
  // A picture set once shows wherever that name does: the top bar, and versions they made.
  const putAvatar = await page.eval(`(async () => {
    const c = document.createElement('canvas'); c.width = c.height = 64;
    const g = c.getContext('2d'); g.fillStyle = '#ff5a2e'; g.fillRect(0, 0, 64, 64); g.fillStyle = '#ecebe4'; g.fillRect(16, 16, 32, 32);
    const blob = await new Promise((r) => c.toBlob(r, 'image/png'));
    const csrf = (await fetch('/api/me').then((r) => r.json())).csrf;
    return (await fetch('/api/me/avatar', { method: 'PUT', headers: { 'x-csrf-token': csrf }, body: blob })).status;
  })()`);
  check(putAvatar === 200, 'a profile picture can be set');
  await page.send('Page.reload');
  await page.waitFor("document.querySelector('.user-link .avatar img')", 'the top bar shows your picture');
  check(true, 'the top bar shows your profile picture');
  await page.go(`#/p/${encodeURIComponent('Night Drive')}`);
  await page.waitFor("document.querySelector('.snap-by .avatar img')", 'a version shows its author\'s picture');
  check(true, 'a version shows its author\'s profile picture');
  await page.go('#/users');
  await page.waitFor("document.querySelector('.user-who .avatar')", 'the people page shows avatars');
  check(await page.eval("[...document.querySelectorAll('.user-who .avatar')].length >= 1 && !!document.querySelector('.user-who .avatar img')"), 'the people page shows each person\'s picture, or initials');

  // ---------- invite links point where the invited person can reach ----------
  // This node has no public address: the link is this computer's, and the dialog says so.
  const inviteLink = async (name) => {
    await page.click('button', 'invite someone');
    await page.eval(`(() => { const d = document.querySelector('dialog[open]'); d.querySelector('input').value = ${JSON.stringify(name)}; d.querySelector('form').requestSubmit(); })()`);
    await page.waitFor("document.querySelector('dialog[open] .link-box input')?.value", 'the invite link');
    const r = await page.eval("({ link: document.querySelector('dialog[open] .link-box input').value, who: document.querySelector('dialog[open] .invite-reach').textContent, choices: [...document.querySelectorAll('dialog[open] .invite-addresses button')].map((b) => b.textContent) })");
    await page.eval("document.querySelector('dialog[open]').close()");
    return r;
  };
  const local = await inviteLink('ui-invite-a');
  check(local.link.startsWith(`http://localhost:${A_PORT}/#/invite/`) && /only works on this computer/.test(local.who), 'with no public address the invite link is this computer\'s, and says it only works here');
  // With public addresses (the server ranks them; this stands in for its answer), the widest one
  // is the link, never the localhost the admin happens to be at, and the others are a tap away.
  await page.eval(`(() => { const real = window.fetch; window.__realFetch = real;
    window.fetch = async (u, o) => { const r = await real(u, o); if (!(o && o.method === 'POST' && String(u).endsWith('/api/users'))) return r;
      const j = await r.json(); j.addresses = [{ url: 'https://node.example.com', reach: 'internet' }, { url: 'https://mini.tail1234.ts.net', reach: 'tailnet' }, { url: 'http://localhost:${A_PORT}', reach: 'this-computer' }];
      return new Response(JSON.stringify(j), { status: r.status, headers: r.headers }); }; })()`);
  const pub = await inviteLink('ui-invite-b');
  await page.eval('window.fetch = window.__realFetch');
  check(pub.link.startsWith('https://node.example.com/#/invite/') && /anyone on the internet/.test(pub.who), 'the invite link uses the address that reaches the most people');
  check(JSON.stringify(pub.choices) === JSON.stringify(['anyone', 'tailscale', 'this computer']), 'the node\'s other addresses are offered by who they reach');
  await page.eval(`${mod('api.js')}.then(async (m) => { await m.del(m.accountUrls.user('ui-invite-a')); await m.del(m.accountUrls.user('ui-invite-b')); })`);

  // ---------- cover art follows the player from track to track ----------
  // Art and tags arrive separately and in either order; the later one must not wipe the earlier,
  // and art arriving after a track starts must reach the dock without waiting for a play/pause.
  const art = await page.eval(`${mod('player.js')}.then((p) => {
    const img = (c) => 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="' + c + '"/></svg>');
    p.setTrackInfo('ui-a', { artwork: [{ src: img('red') }] });
    p.setTrackInfo('ui-a', { tagTitle: 'track a', artist: 'ui' });
    p.loadTrack({ key: 'ui-a', title: 'a.mp3', src: '' });
    const first = { art: !!p.getTrack().artwork?.length, title: p.getTrack().tagTitle, dock: document.querySelector('.dock-art img')?.getAttribute('src') === img('red') };
    p.loadTrack({ key: 'ui-b', title: 'b.mp3', src: '' });
    const blank = !document.querySelector('.dock-art img');
    p.setTrackInfo('ui-b', { artwork: [{ src: img('blue') }] });
    const late = document.querySelector('.dock-art img')?.getAttribute('src') === img('blue');
    p.clearTrack();
    return { ...first, blank, late };
  })`);
  check(art.art && art.title === 'track a', 'a track keeps its cover art when its tags arrive after it');
  check(art.dock, 'the dock shows the cover art of the track it loads');
  check(art.blank, 'the next track does not keep the previous track\'s cover');
  check(art.late, 'cover art that arrives after the track starts appears in the dock straight away');

  // The mini player opens a "now playing" sheet with the queue; Escape closes it, stop ends playback.
  const sheet = await page.eval(`${mod('player.js')}.then(async (p) => {
    const tick = () => new Promise((r) => setTimeout(r, 60));
    const q = (sel) => document.querySelector(sel);
    const item = (n) => ({ key: 'ui-q' + n, path: n + '.mp3', title: n + '.mp3', load: async () => ({ src: '' }) });
    p.setQueue('ui-queue', [item(1), item(2), item(3)]);
    p.loadTrack({ key: 'ui-q1', title: '1.mp3', src: '' });
    await tick();
    const out = { dock: !q('.dock').hidden && q('.dock-title').textContent === '1.mp3', hasDockClass: document.body.classList.contains('has-dock') };
    q('.dock-open').click(); await tick();
    out.sheet = !!q('.sheet') && q('.sheet').getAttribute('role') === 'dialog' && document.body.classList.contains('sheet-open');
    out.title = q('.sheet-title')?.textContent;
    out.queue = [...document.querySelectorAll('.queue-list li')].map((li) => li.className);
    q('.queue-list li:nth-child(2) button').click(); await tick();
    out.moved = p.getTrack()?.key;
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })); await tick();
    out.closed = !q('.sheet') && !document.body.classList.contains('sheet-open');
    q('.dock-open').click(); await tick();
    const stop = [...document.querySelectorAll('.sheet button')].find((b) => b.textContent === 'stop');
    stop.click(); await tick();
    out.stopped = !q('.sheet') && p.getTrack() === null && q('.dock').hidden;
    return out;
  })`);
  check(sheet.dock && sheet.hasDockClass, 'a loaded track shows in the mini player');
  check(sheet.sheet && sheet.title === '1.mp3', 'the mini player opens the now-playing sheet');
  check(JSON.stringify(sheet.queue) === JSON.stringify(['current', '', '']), `the sheet lists the queue with the current track marked (${JSON.stringify(sheet.queue)})`);
  check(sheet.moved === 'ui-q2', `choosing a queue entry plays it (${sheet.moved})`);
  check(sheet.closed, 'Escape closes the sheet');
  check(sheet.stopped, 'stop on the sheet ends playback and hides the mini player');

  await page.go('#/');
  await page.waitFor("document.querySelector('.project-list')", 'the project list');
  await sleep(500);
  await page.shot('projects.png');
  await page.go(`#/p/${encodeURIComponent('Night Drive')}`);
  await page.waitFor("document.body.innerText.includes('song.wav')", 'the project page');
  await sleep(500);
  await page.shot('project.png');
  check(await page.eval("[...document.querySelectorAll('.topbar nav a')].map((a) => a.textContent).join(',')") === 'projects,sync,people,settings', 'the top bar has one sync entry (folders and nodes sit inside it) and no storage entry (it is in settings)');

  // ---------- storage ----------
  console.log('Storage');
  await page.go('#/settings/storage');
  await page.waitFor("document.querySelector('table.grid')", 'storage table');
  let t = await page.text();
  check(await page.eval("[...document.querySelectorAll('.tabs a')].map((a) => a.textContent).join(',')") === 'look & account,storage', 'settings has a look & account tab and a storage tab');
  // The preview cache: listed, and clearing removes derived files only.
  check(/preview cache/i.test(t) && await page.eval("!!document.querySelector('.cache-win button')"), 'the storage tab shows the preview cache with a clear button');
  const cacheBefore = await page.eval("fetch('/api/storage/previews').then((r) => r.json())");
  const cleared = await page.eval("fetch('/api/me').then((r) => r.json()).then((m) => fetch('/api/storage/previews/clear', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': m.csrf }, body: '{}' })).then((r) => r.json())");
  check(cacheBefore.files === 0 || cleared.files > 0, 'clearing the cache removes the derived files');
  check(await page.eval("!!document.querySelector('.device-win table tbody tr')"), 'the storage tab has a "this device" window with what the browser keeps');
  // The cache has a global switch and one per kind, biggest first; a click saves at once.
  const kindsShown = await page.eval("[...document.querySelectorAll('.cache-win tbody tr')].map((r) => r.dataset.kind).join(',')");
  check(kindsShown.split(',').length === 6 && await page.eval("!!document.querySelector('#cache-on')"), 'the cache lists every kind with a switch, and has a global switch');
  // The redraw after a save is what proves it: the "Off:" note appears with it (the old box is
  // disabled while saving, so wait for the new one before clicking again).
  await page.eval("document.querySelector('#cache-on').click()");
  await page.waitFor("document.querySelector('.cache-win') && /off: nothing new is made/.test(document.querySelector('.cache-win').innerText)", 'the global switch turns the cache off');
  check(await page.eval("fetch('/api/storage/previews').then((r) => r.json()).then((j) => j.enabled === false)"), 'the global switch is saved on the server');
  await page.eval("document.querySelector('#cache-on').click()");
  await page.waitFor("document.querySelector('.cache-win') && !/off: nothing new is made/.test(document.querySelector('.cache-win').innerText) && document.querySelector('#cache-on').checked", 'the global switch turns the cache back on');
  check(true, 'the cache switches save and redraw');
  await page.go('#/storage'); // the old address still lands on it
  await page.waitFor("document.querySelector('.cache-win')", 'the old storage address opens the storage tab');
  check(true, 'the old storage address opens the storage tab of settings');

  check(/drive & limit/i.test(t) && /500 GB/.test(t), 'the drive & limit window shows the default 500 GB limit');
  check(/Night Drive \(remix\)/.test(t) && /fork of Night Drive/.test(t), 'the fork appears in the table with its origin');
  const rows = await page.eval(`[...document.querySelectorAll('table.grid tbody tr')].map((r) => [...r.children].map((c) => c.innerText.split('\\n')[0]))`);
  const night = rows.find((r) => r[0] === 'Night Drive'), remix = rows.find((r) => r[0] === 'Night Drive (remix)');
  check(night && remix && night[1] === remix[1] && night[2] === '0 B', 'a fork shares everything: same size, nothing "only here"');
  check(await page.eval("document.documentElement.scrollWidth <= innerWidth"), 'no horizontal scroll at desktop width');
  // Set a tiny limit, see the over-limit warning, then put it back.
  await page.eval(`(async () => { const i = document.querySelector('.limit-form input[type=text]'); i.value = '1'; document.querySelector('.limit-form select').value = 'MB'; document.querySelector('.limit-form').requestSubmit(); })()`);
  await page.waitFor("document.body.innerText.includes('over its limit')", 'over-limit warning');
  check(true, 'a limit below what is stored shows the over-limit warning and says nothing was removed');
  await page.shot('storage-over-limit.png');
  await page.eval(`(async () => { const i = document.querySelector('.limit-form input[type=text]'); i.value = '500'; document.querySelector('.limit-form').requestSubmit(); })()`);
  await page.waitFor("!document.body.innerText.includes('over its limit')", 'limit restored');
  await page.shot('storage.png');

  // ---------- changing your own name ----------
  console.log('Account name');
  await page.go('#/settings');
  await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent === 'change name')", 'the change name button');
  await page.eval("[...document.querySelectorAll('button')].find((b) => b.textContent === 'change name').click()");
  await page.waitFor("document.querySelector('dialog[open] input[autocomplete=username]')", 'the change name dialog');
  await page.eval(`(() => { const d = document.querySelector('dialog[open]'); d.querySelector('input[autocomplete=username]').value = 'admin-renamed'; d.querySelector('input[type=password]').value = ${JSON.stringify(PASSWORD)}; d.querySelector('form').requestSubmit(); })()`);
  await page.waitFor("!document.querySelector('dialog[open]') && document.body.innerText.includes('Signed in as admin-renamed')", 'the settings page with the new name');
  check(await page.eval("fetch('/api/me').then((r) => r.json()).then((m) => m.user)") === 'admin-renamed', 'settings renames the signed-in account and the session stays');
  // Put the name back: later steps sign in as admin.
  const back = await page.eval(`fetch('/api/me').then((r) => r.json()).then((m) => fetch('/api/me/name', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': m.csrf }, body: JSON.stringify({ name: 'admin', current: ${JSON.stringify(PASSWORD)} }) })).then((r) => r.status)`);
  check(back === 200, 'renaming back to admin works');

  // ---------- sync overview ----------
  await page.go('#/sync');
  await page.waitFor("document.querySelector('.info-pane')", 'the sync overview');
  check(await page.eval("!document.querySelector('.info-pane').open && !document.querySelector('.win .sync-legend')"), 'the explanation of the sync states is an info pane, closed until asked for');
  await page.click('.info-pane summary');
  check(await page.eval("document.querySelector('.info-pane').open && document.querySelectorAll('.info-pane dt').length >= 5"), 'opening the info pane lists what each state means');
  // The "projects" jump tab used to write `#/sync/`, which the router sent to the project list.
  await page.go('#/sync/');
  await page.waitFor("document.querySelector('.info-pane')", 'the sync overview from a trailing slash');
  check(await page.eval("document.querySelector('.tabs') !== null"), 'the sync address with a trailing slash is still the sync page');

  // ---------- merge flow and deleting a line ----------
  console.log('Lines');
  await page.go('#/p/Lines%20Test');
  await page.waitFor("document.querySelector('.proj-head select')", 'the Lines Test page');
  const opts = await page.eval("[...document.querySelectorAll('.proj-head select option')].map((o) => o.textContent).join('|')");
  check(/take-2 \u00b7 1 ahead/.test(opts), 'the line picker says a line is ahead of the others');
  check(opts.split('|').includes('main'), `main is what lines are measured against, so it has no "ahead" note (${opts})`);
  // A file's history lists only the versions that changed it: kick.txt is the same in "main edit".
  await page.go('#/p/Lines%20Test?line=main&path=kick.txt');
  await page.waitFor("document.querySelector('.history-scope')", 'the file history scope buttons');
  await page.eval("[...document.querySelectorAll('[aria-label=\"History view\"] button')].find((b) => b.textContent === 'list').click()");
  const msgs = () => page.eval("[...document.querySelectorAll('.history-list .snap-msg')].map((m) => m.textContent).join('|')");
  check(await msgs() === 'base', `a file's history shows only the versions that changed it (${await msgs()})`);
  await page.eval("[...document.querySelectorAll('.history-scope button')].find((b) => b.textContent === 'every version').click()");
  check(await msgs() === 'main edit|base', `"every version" shows the whole line again (${await msgs()})`);
  // A filtered list hides the parent of "take edit", but it is still on the line: not "forked here".
  await page.go('#/p/Lines%20Test?line=take-2&path=new.txt');
  await page.waitFor("document.querySelector('.history-scope') && document.querySelector('.history-list .snap-msg')", 'the history of new.txt on take-2');
  check(await msgs() === 'take edit', `new.txt's history is the version that added it (${await msgs()})`);
  check(!/forked here/.test(await page.text('.history-list')), 'a version whose parent is filtered out of the list is not called "forked here"');
  check(await page.eval("(() => { const w = document.querySelector('.history-scope').getBoundingClientRect(); return [...document.querySelectorAll('.history-scope button')].every((b) => b.getBoundingClientRect().right <= w.right + 1); })()"), 'the history scope buttons stay inside the history window');
  // Deleting a line that holds versions nobody else has asks for its name; it can be restored.
  await page.go('#/p/Lines%20Test?line=take-2');
  await page.waitFor("document.querySelector('.menu summary')", 'menu');
  await page.eval("document.querySelector('.menu summary').click()");
  await page.click('.menu-item', 'delete this line');
  await page.waitFor("document.querySelector('dialog.line-dialog input[type=text]')", 'the delete dialog');
  check(/in no other line/.test(await page.text('dialog.line-dialog')) && await page.eval("document.querySelector('dialog.line-dialog button[type=submit]').disabled"), 'deleting a line that holds versions nobody else has asks for its name first');
  await page.eval("(() => { const i = document.querySelector('dialog.line-dialog input[type=text]'); i.value = 'take-2'; i.dispatchEvent(new Event('input')); })()");
  await page.eval("document.querySelector('dialog.line-dialog form').requestSubmit()");
  await page.waitFor("!document.querySelector('dialog.line-dialog') && !/take-2/.test([...document.querySelectorAll('.proj-head select option')].map((o) => o.textContent).join())", 'the line disappears from the picker');
  check(true, 'a deleted line leaves the picker');
  await page.eval("document.querySelector('.menu summary').click()");
  await page.click('.menu-item', 'deleted lines');
  await page.waitFor("document.querySelector('dialog.line-dialog .deleted-line')", 'the deleted lines list');
  check(/14 days|days left|day left/.test(await page.text('dialog.line-dialog')), 'a deleted line is listed with the time left to restore it');
  await page.click('dialog.line-dialog button', 'restore');
  await page.waitFor("!document.querySelector('dialog.line-dialog .deleted-line')", 'restore');
  await page.click('dialog.line-dialog button', 'close');

  await page.go('#/p/Lines%20Test');
  await page.waitFor("document.querySelector('.proj-head select')", 'the Lines Test page again');
  check(await page.eval("document.querySelectorAll('.proj-head .ph-row').length === 2 && !!document.querySelector('.proj-head .ph-line .ph-actions')"), 'the project header is one block: identity, then the line and its actions');
  check(await page.eval("[...document.querySelectorAll('.ph-actions button')].some((b) => /^merge/.test(b.textContent))"), 'merge is a visible button beside upload and fork, not buried in a menu');
  await page.click('.ph-actions button', 'upload');
  await page.waitFor("document.querySelector('dialog.wide .dropzone')", 'the upload dialog');
  check(await page.eval("[...document.querySelectorAll('dialog.wide label')].every((l) => !/Project name/.test(l.textContent) || l.offsetParent === null)"), 'the upload dialog for an existing project has no visible "Project name" field');
  // Uploads that go wrong. The page's XHR is wrapped: a.txt's first send drops the connection,
  // b.txt is refused while window.__failB is set, and every file goes to an upload the node
  // doesn't know while window.__lose is set (as after a restart).
  await page.eval(`(() => {
    const P = XMLHttpRequest.prototype;
    window.__xhr = { open: P.open, send: P.send };
    P.open = function (method, url, ...rest) {
      this.__url = url;
      if (/\\/file\\?path=b\\.txt/.test(url) && window.__failB) method = 'POST';
      if (/\\/file\\?/.test(url) && window.__lose) url = url.replace(/uploads\\/[^/]+\\//, 'uploads/nosuchupload/');
      return window.__xhr.open.call(this, method, url, ...rest);
    };
    P.send = function (body) {
      if (/\\/file\\?path=a\\.txt/.test(this.__url) && !window.__droppedA) { window.__droppedA = true; setTimeout(() => this.onerror()); return; }
      return window.__xhr.send.call(this, body);
    };
  })()`);
  const pickTxt = "(() => { const dt = new DataTransfer(); for (const n of ['a', 'b', 'c']) dt.items.add(new File([n], n + '.txt')); const i = document.querySelectorAll('dialog.wide input[type=file]')[1]; i.files = dt.files; i.dispatchEvent(new Event('change')); })()";
  await page.eval('window.__failB = true');
  await page.eval(pickTxt);
  await page.waitFor("!document.querySelector('dialog.wide .upload-failed').hidden", 'the failed-files box', 20000);
  const failText = await page.text('dialog.wide .upload-failed');
  check(/1 file didn’t upload/.test(failText) && /b\.txt/.test(failText) && !/a\.txt/.test(failText), `a dropped connection is retried by itself; a refused file is listed on its own (${failText})`);
  check(!/rename these/.test(await page.text('dialog.wide')), 'a file that failed to arrive is not called a name to fix');
  check(await page.eval("[...document.querySelectorAll('dialog.wide button')].find((b) => b.textContent === 'save version').disabled"), 'save stays off while a file is missing');
  await page.eval('window.__failB = false');
  await page.click('dialog.wide .upload-failed button', 'retry 1 file');
  await page.waitFor("document.querySelector('dialog.wide .upload-failed').hidden && /3 new/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", 'the retry');
  check(/3 new/.test(await page.text('dialog.wide .summary-line')), `retrying sends the missing file and the upload is whole (${await page.text('dialog.wide .summary-line')})`);
  check(!await page.eval("[...document.querySelectorAll('dialog.wide button')].find((b) => b.textContent === 'save version').disabled"), 'after the retry the version can be saved');
  await page.eval("document.querySelector('dialog.wide').close()");
  await page.waitFor("!document.querySelector('dialog.wide')", 'the upload dialog closing');
  // The node lost the upload: everything goes again into a fresh one.
  await page.click('.ph-actions button', 'upload');
  await page.waitFor("document.querySelector('dialog.wide .dropzone')", 'the upload dialog again');
  await page.eval('window.__lose = true');
  await page.eval(pickTxt);
  await page.waitFor("!document.querySelector('dialog.wide .upload-failed').hidden", 'the lost-upload box', 20000);
  check(/lost this upload/.test(await page.text('dialog.wide .upload-failed')), 'when the node forgets an upload, the dialog says so');
  await page.eval('window.__lose = false');
  await page.click('dialog.wide .upload-failed button', 'upload again');
  await page.waitFor("document.querySelector('dialog.wide .upload-failed').hidden && /3 new/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", 'a lost upload sent again from the start');
  await page.click('dialog.wide button', 'cancel');
  await page.waitFor("!document.querySelector('dialog.wide')", 'the upload dialog closing');
  await page.eval("(() => { XMLHttpRequest.prototype.open = window.__xhr.open; XMLHttpRequest.prototype.send = window.__xhr.send; })()");
  // Names Windows can't have: the dialog waits for a choice, and each choice does what it says.
  const pickNames = (names) => `(() => { const dt = new DataTransfer(); for (const n of ${JSON.stringify(names)}) dt.items.add(new File([n], n)); const i = document.querySelectorAll('dialog.wide input[type=file]')[1]; i.files = dt.files; i.dispatchEvent(new Event('change')); })()`;
  for (const choice of ['rename', 'skip']) {
    await page.click('.ph-actions button', 'upload');
    await page.waitFor("document.querySelector('dialog.wide .dropzone')", 'the upload dialog for odd names');
    await page.eval(pickNames(['fine.txt', 'what?.txt']));
    await page.waitFor("!document.querySelector('dialog.wide fieldset.modes').hidden || [...document.querySelectorAll('dialog.wide legend')].some((l) => /can.t exist on Windows/.test(l.textContent))", 'the name choice');
    check(/1 name can.t exist on Windows/.test(await page.text('dialog.wide')) && await page.eval("![...document.querySelectorAll('dialog.wide button')].find((b) => b.textContent === 'upload').disabled"), `a name Windows can't have waits for a choice (${choice})`);
    check(await page.eval("document.querySelector('dialog.wide .upload-summary').children.length === 0"), 'nothing is uploaded before the choice is made');
    if (choice === 'skip') await page.eval("document.querySelector('dialog.wide input[name=names][value=skip]').click()");
    await page.click('dialog.wide button', 'upload');
    await page.waitFor("/new/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", `the summary after ${choice}`);
    const noteText = await page.text('dialog.wide');
    check(choice === 'rename' ? /2 new/.test(noteText) && /1 name renamed to work on Windows/.test(noteText) : /1 new/.test(noteText) && /1 file left out/.test(noteText), `choosing "${choice}" is applied to what is uploaded (${noteText.slice(0, 200).replace(/\s+/g, ' ')})`);
    if (choice === 'rename') {
      // Replacing the whole version leaves out what was not uploaded, and the summary says so.
      await page.eval("document.querySelector('dialog.wide input[name=mode][value=replace]').click()");
      await page.waitFor("/removed/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", 'the replace summary');
      check(/removed/.test(await page.text('dialog.wide .summary-line')), 'replace mode recounts the summary with the files it would leave out');
    }
    await page.click('dialog.wide button', 'cancel');
    await page.waitFor("!document.querySelector('dialog.wide')", 'the upload dialog closing');
  }
  await page.click('.ph-actions button', 'merge');
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-headline')", 'the merge preview');
  await page.eval("(() => { const s = document.querySelector('dialog.merge-flow select'); s.value = 'take-2'; s.dispatchEvent(new Event('change')); })()");
  await page.waitFor("/need/.test(document.querySelector('dialog.merge-flow .merge-headline')?.textContent || '')", 'the preview names what needs a decision');
  check(/1 file needs you/.test(await page.text('dialog.merge-flow .merge-headline')), 'the merge preview says how many files need a decision, before anything changes');
  await page.click('dialog.merge-flow button', 'review the 1 file');
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-pair')", 'the side-by-side step');
  check(await page.eval("document.querySelector('dialog.merge-flow .merge-text')?.textContent !== undefined && [...document.querySelectorAll('dialog.merge-flow button')].find((b) => /^merge/.test(b.textContent)).disabled"), 'merge stays off until every file has a choice');
  check(await page.eval("!!document.querySelector('dialog.merge-flow input[value=both]') && /0 of 1 decided/.test(document.querySelector('dialog.merge-flow .badge')?.textContent || '') && document.querySelectorAll('dialog.merge-flow .merge-nav-item').length === 1"), 'a file changed on both sides offers keep ours, take theirs and keep both, and counts what is decided');
  await page.eval("document.querySelector('dialog.merge-flow input[value=theirs]').click()");
  await page.waitFor("/1 of 1 decided/.test(document.querySelector('dialog.merge-flow .badge')?.textContent || '')", 'the decision counted');
  await page.waitFor("![...document.querySelectorAll('dialog.merge-flow button')].find((b) => /^merge/.test(b.textContent)).disabled", 'merge enabled after choosing');
  await page.click('dialog.merge-flow button', 'merge \u2192');
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-headline.done')", 'the done step');
  check(/take-2 is now in main/.test(await page.text('dialog.merge-flow .merge-headline')), 'after merging the dialog says what is now in what');
  check(await page.eval("!!document.querySelector('#merge-tidy')"), 'the done step offers to delete the merged line, unticked');
  await page.click('dialog.merge-flow button', 'move main back');
  await page.waitFor("/is back at/.test(document.querySelector('dialog.merge-flow .merge-headline')?.textContent || '')", 'undo');
  check(/undo-main-/.test(await page.text('dialog.merge-flow')), 'undoing a merge keeps the result on a line of its own');
  await page.click('dialog.merge-flow button', 'close');
  // After the undo, take-2 is contained in the kept result, so it counts as merged and can be tidied.
  await page.waitFor("!document.querySelector('dialog.merge-flow')", 'the merge dialog closing');
  await sleep(500); // closing sends the page to the merged line; let that settle before going elsewhere
  await page.go('#/p/Lines%20Test?line=take-2');
  await page.waitFor("document.querySelector('.ph-line .line-note')", 'the merged note on the line');
  check(/merged into undo-main-/.test(await page.text('.ph-line')), 'a merged line says where it went, beside the picker');
  await page.click('.ph-which button', 'delete line');
  await page.waitFor("document.querySelector('dialog.line-dialog')", 'delete dialog for a merged line');
  check(!await page.eval("!!document.querySelector('dialog.line-dialog input[type=text]')") && /Nothing is lost/.test(await page.text('dialog.line-dialog')), 'deleting a merged line needs no typing and says nothing is lost');
  await page.eval("document.querySelector('.undo-toast')?.remove()"); // the earlier delete's toast must not satisfy the wait
  await page.eval("document.querySelector('dialog.line-dialog form').requestSubmit()");
  await page.waitFor("document.querySelector('.undo-toast')", 'the undo toast');
  check(/restorable for 14 days/.test(await page.text('.undo-toast')), 'after a delete a toast offers undo');
  await page.click('.undo-toast button', 'undo');
  await page.waitFor("!document.querySelector('.undo-toast')", 'toast gone after undo');
  // ---------- nodes ----------
  console.log('Nodes');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.node-win')", 'nodes page');
  check(await page.eval("[...document.querySelectorAll('.tabs a')].map((a) => a.textContent).join(',')") === 'folders,projects,nodes', 'the sync page is one page with jump links to folders, projects and nodes');
  check(await page.eval("['hub-folders', 'hub-projects', 'hub-nodes'].every((id) => !!document.getElementById(id)) && document.getElementById('hub-nodes').open"), 'the folders, projects and nodes sections are all on the page, and the one asked for is open');
  check(/no node is linked yet/.test(await page.text()), 'before linking, the page says so');
  await page.eval(`(() => { const f = document.querySelector('.join-form'); const [u, c] = f.querySelectorAll('input[type=text]'); u.value = ${JSON.stringify(bUrl)}; c.value = ${JSON.stringify(bCode)}; const t = f.querySelectorAll('input[type=text]'); t[2].value = 'laptop'; t[3].value = ${JSON.stringify(aUrl)}; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.peer-win')", 'the linked node');
  t = await page.text();
  check(/node \u25b8 laptop/.test(t), 'joining with the code links the node');
  await page.waitFor("document.querySelector('.peer-win .badge')?.textContent !== ''", 'status');
  await page.waitFor("[...document.querySelectorAll('.peer-win .badge')].some((b) => b.textContent === 'reachable')", 'reachable status');
  check(true, 'the linked node is shown as reachable');

  // Because the form gave the mini\u2019s address, the laptop can reach the mini as well. Each side grants one direction.
  const mini = cli(B, ['peer', 'list']).split(/\s+/)[0]; // what the laptop calls the mini (the mini\u2019s own name for itself)
  cli(B, ['peer', 'allow', mini, 'Sketches']);          // the mini may fetch the laptop's sketches
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .grid')", 'grant table');
  check(/Night Drive/.test(await page.text('.peer-win .grid')), 'the direction table lists this node\u2019s projects');
  // Allow the laptop to fetch Night Drive from the mini, in the browser.
  await page.eval("[...document.querySelectorAll('.peer-win .grid tbody tr')].find((r) => r.querySelector('th').textContent === 'Night Drive').querySelector('td:nth-child(2) button').click()");
  await page.waitFor("document.querySelector('.peer-win .grid button[aria-pressed=true]')", 'fetch grant');
  const pressed = await page.eval("[...document.querySelectorAll('.peer-win .grid tbody tr')].map((r) => r.querySelector('th').textContent + ':' + [...r.querySelectorAll('button')].map((b) => b.getAttribute('aria-pressed')).join('/'))");
  check(pressed.some((r) => /Night Drive:true\/false/.test(r)), 'allowing one direction leaves the other off');
  await page.shot('nodes.png');

  // What the mini may fetch from the laptop: the Sketches the laptop allowed.
  await page.waitFor("document.querySelector('.peer-win .remote .fetch-panel')", 'fetch panel for the laptop');
  check(/Sketches/.test(await page.text('.peer-win .remote')), 'what the laptop shares appears under "what you may do on laptop"');

  // ---------- the big FETCH ----------
  console.log('Fetch');
  await page.click('.fetch-win .big');
  await page.waitFor("document.querySelector('.fetch-all .download')", 'a download offer', 30000);
  t = await page.text('.fetch-all');
  check(/Sketches/.test(t) && /new to you/.test(t) && /Nothing has been downloaded/.test(t), 'FETCH only looks: it offers the laptop\u2019s Sketches and says nothing was downloaded');
  check(!/Sketches/.test(cli(A, ['peer', 'status', 'laptop'])), 'nothing was recorded yet: the copy does not exist until download is pressed');
  await page.shot('nodes-fetch.png');
  await page.click('.fetch-all .download');
  await page.waitFor("document.querySelector('.fetch-all')?.innerText.includes('done:')", 'fetch to finish', 60000);
  check(/line@laptop|@laptop/.test(await page.text('.fetch-all')), 'after download, the lines are copies named line@laptop and the node says its own did not move');
  const lines = cli(A, ['peer', 'status', 'laptop']);
  check(/Sketches/.test(lines), 'the copy is in the library (peer status)');

  // ---------- push ----------
  console.log('Push');
  // The laptop pulls Night Drive from the mini, then allows pushes into it for the mini.
  cli(A, ['peer', 'allow', 'laptop', 'Night Drive']);
  cli(B, ['peer', 'pull', mini, 'Night Drive']);
  cli(B, ['peer', 'allow-push', mini, 'Night Drive']);
  // A new line of work on the mini, to push to the laptop.
  cli(A, ['fork', 'Night Drive', '--from', 'main', '--line', 'brighter']);
  const brighter = folder('brighter', { 'song.wav': noise(4_200_000, 1), 'stems/drums.wav': noise(2_600_000, 2), 'notes.txt': 'brighter mix\n', 'cover/art.png': noise(90_000, 3), 'stems/synth.wav': noise(1_200_000, 8) });
  cli(A, ['snapshot', 'Night Drive', '--dir', brighter, '--line', 'brighter', '-m', 'brighter mix with synth']);
  await page.go('#/p/Night%20Drive?line=brighter');
  await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim().startsWith('push'))", 'push button on the project page');
  check(true, 'an admin sees a push button on a line of their own');
  await page.click('button', 'push');
  await page.waitFor("document.querySelector('.push-dialog select')", 'push dialog with a node to pick');
  check(/laptop/.test(await page.text('.push-dialog')), 'the dialog offers only nodes that accept pushes for this project');
  await page.eval("[...document.querySelectorAll('.push-dialog input[type=checkbox]')].forEach((c) => { c.checked = c.value === 'brighter'; })");
  await page.click('.push-dialog button', 'preview');
  await page.waitFor("document.querySelector('.push-out')?.innerText.includes('would be sent')", 'push preview', 30000);
  check(!cli(B, ['peer', 'status', mini]).includes('brighter'), 'the preview sent nothing');
  await page.shot('push-dialog.png', { full: false });
  await page.click('.push-dialog button', 'push');
  await page.waitFor("document.querySelector('.push-out')?.innerText.includes('pushed')", 'push to finish', 60000);
  const arrived = cli(B, ['peer', 'status', mini]);
  check(/brighter/.test(arrived), 'after the push the laptop holds the line as a copy it can merge');
  check(/pushed 1 version/.test(await page.text('.push-out')), 'the dialog reports what was sent');

  // ---------- history scoped to the folder being browsed ----------
  // On "brighter", stems/ changed and cover/ did not: inside cover/ only the first version shows.
  await page.eval("document.querySelectorAll('dialog[open]').forEach((d) => d.close())");
  const histMsgs = "[...document.querySelectorAll('.history-list .snap-msg')].map((m) => m.textContent).join('|')";
  await page.go('#/p/Night%20Drive?line=brighter&path=cover');
  await page.waitFor("document.querySelector('.history-scope')", 'the history scope buttons inside a folder');
  check(await page.eval(histMsgs) === 'first mix', 'inside a folder that has not changed since the first version, history shows only that version');
  check(await page.eval("document.querySelector('.history-scope [aria-pressed=true]').textContent") === 'changes in cover/', 'the history says it is showing changes in this folder');
  await page.click('.history-scope button', 'every version');
  check(await page.eval(histMsgs) === 'brighter mix with synth|first mix', 'asked for every version, the folder\'s history shows the whole line');
  await page.go('#/p/Night%20Drive?line=brighter&path=stems');
  await page.waitFor("document.querySelector('.history-scope')", 'the history scope buttons in stems/');
  check(await page.eval(histMsgs) === 'brighter mix with synth|first mix', 'a folder that changed shows each version that changed it');
  await page.click('.win.history .view-toggle button', 'graph');
  await page.go('#/p/Night%20Drive?line=brighter&path=cover');
  await page.waitFor("document.querySelector('.graph-list')", 'the graph inside cover/');
  check(await page.eval("[...document.querySelectorAll('.graph-row .graph-msg')].map((m) => m.textContent).join('|')") === 'first mix', 'the graph inside a folder shows only the versions that changed it');
  await page.click('.win.history .view-toggle button', 'list');
  await page.go('#/p/Night%20Drive?line=brighter');
  await page.waitFor("document.querySelector('.history-list') && !document.querySelector('.history-scope')", 'the project root history');
  check(await page.eval(histMsgs) === 'brighter mix with synth|first mix', 'at the top of the project, history shows every version with no scope buttons');

  // ---------- folders inside the node's own pages ----------
  console.log('Folders inside projects');
  {
    const clientDir = join(tmp, 'client'); // the node here reads the same client config the checks use
    const here = join(tmp, 'night-drive-here');
    const run = (argv, input) => {
      const r = spawnSync(BIN, argv, { input, encoding: 'utf8', env: { ...process.env, STEMMA_CLIENT_DIR: clientDir } });
      if (r.status !== 0) throw new Error(`stemma ${argv.join(' ')} failed:\n${r.stdout}${r.stderr}`);
      return r.stdout;
    };
    run(['login', aUrl, '--user', 'admin', '--password-stdin', '--device', 'ui-check'], `${PASSWORD}\n`);
    mkdirSync(here, { recursive: true });
    run(['link', 'Night Drive', '--dir', here, '--line', 'main']);
    run(['sync', here, '--down']);
    writeFileSync(join(here, 'notes.txt'), 'edited on this computer\n');
    writeFileSync(join(here, 'idea.txt'), 'only here\n');

    // The project page shows the node's version next to the local one.
    await page.go('#/p/Night%20Drive');
    await page.waitFor("document.querySelector('.local-folder-win')", 'the local folder on the project page', 30000);
    check(/2 files changed/.test(await page.text('.local-folder-win')), 'the folder row says how many files changed, and opens to list them');
    await page.eval("document.querySelectorAll('.local-folder-win details').forEach((d) => { d.open = true; })");
    t = await page.text('.local-folder-win');
    check(/on the node/.test(t) && /on this computer/.test(t), 'a project followed by a folder here shows the node\'s version and the local one together');
    check(/changed here/.test(t) && /notes\.txt/.test(t) && /idea\.txt/.test(t), 'the project page lists what changed in the local folder');
    check(await page.eval("[...document.querySelectorAll('.local-folder-win a')].some((a) => a.getAttribute('href').startsWith('#/folders/folder?dir='))"), 'and links to that folder\'s own screen');
    await page.eval('location.reload()'); // a dialog from the section before may still be open
    await page.waitFor("document.querySelector('.local-folder-win')", 'the local folder after reloading', 30000);
    await sleep(500);
    await page.shot('project-local-folder.png');

    // The project list says what follows what (from the last look, which the first visit starts).
    let seen = false;
    for (let i = 0; i < 12 && !seen; i++) {
      await page.eval('location.hash = "#/"; location.reload()');
      await sleep(900);
      seen = await page.eval("!!document.querySelector('.ls-follow')");
    }
    check(seen && /night-drive-here/.test(await page.text('.project-list')), 'the project list shows which projects have a folder on this computer');

    // The folders screens are part of the node's own app: same top bar, no separate page.
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table')", 'the folders overview inside the node app', 30000);
    check(await page.eval("location.hash") === '#/sync/folders', 'on a node the folders list is the folders section of the sync page');
    check(await page.eval("[...document.querySelectorAll('.topbar nav a')].some((a) => a.textContent === 'projects') && location.pathname === '/'"), 'on a node, folders sits inside the same app and top bar as projects');
    check(/Night Drive/.test(await page.text('.sync-table')), 'the node\'s own folders page lists the followed project');
    check(await page.eval("(() => { const c = document.querySelector('.live-count'); return !!c && c.hidden === true; })()"), 'the at-a-glance strip hides "syncing now" while nothing moves');
    check(await page.eval("fetch('/api/instance').then((r) => r.json()).then((i) => i.kind === 'host' && i.local_folders)"), 'opened on the node\'s own computer, the page knows it is the host');
    // This computer's settings live in the nodes section, above the node's pairings.
    await page.go('#/sync/nodes');
    await page.waitFor("document.querySelector('#hub-nodes[open] .hub-this-computer .ls-card')", 'this computer in the nodes section', 30000);
    t = await page.text('#hub-nodes');
    check(/nodes this computer uses/.test(t) && /files only/.test(t) && !/the whole node/.test(t), 'the sync page\'s nodes section holds this computer\'s settings');

    // The same admin through `tailscale serve` (or any proxy) is on another device: that device
    // has no Stemma to sync with, and the node's own folders are not shown or reachable there.
    await page.send('Network.enable');
    await page.send('Network.setExtraHTTPHeaders', { headers: { 'Tailscale-User-Login': 'phone@example.com' } });
    try {
      await page.eval('location.hash = "#/p/Night%20Drive"; location.reload()');
      await page.waitFor("document.querySelector('.copies-slot') && document.body.innerText.includes('song.wav')", 'the project page from another device', 30000);
      await sleep(1200);
      check(await page.eval("fetch('/api/instance').then((r) => r.json()).then((i) => i.kind === 'remote' && !i.local_folders)"), 'through a proxy the page knows it is remote');
      check(await page.eval("!document.querySelector('.local-folder-win')"), 'from another device the project page offers no local folder');
      check(await page.eval("fetch('/api/local/overview?peek=1').then((r) => r.status)") === 403, 'from another device the host\'s folders are refused by the server too');
      await page.go('#/sync/folders');
      await page.waitFor("document.querySelector('#hub-projects')", 'the sync page from another device', 30000);
      check(await page.eval("!document.querySelector('#hub-folders') && ![...document.querySelectorAll('.tabs a')].some((a) => a.textContent === 'folders')"), 'from another device the sync page has no folders section');
      await page.go('#/folders/setup');
      await sleep(300);
      check(await page.eval('location.hash') === '#/sync', 'from another device the folders screens send you back to sync');
      await page.go('#/');
      await page.waitFor("document.querySelector('.project-list')", 'the project list from another device', 30000);
      await sleep(500);
      check(await page.eval("!document.querySelector('.ls-follow')"), 'from another device the project list claims no folders "on this computer"');
    } finally {
      await page.send('Network.setExtraHTTPHeaders', { headers: {} });
      await page.eval('location.reload()');
      await sleep(800);
    }
    await page.go('#/');
  }

  // ---------- local sync: a computer with no store follows a project, diverges, reconciles ----------
  // ---------- the file desktop: keyboard, rename, delete, copy, drag (pins behaviour before refactors) ----------
  console.log('File desktop');
  {
    await page.go('#/p/Night%20Drive');
    await page.eval('window.confirm = () => true');
    await page.waitFor("document.querySelector('.desktop .item')", 'the file desktop');
    const names = () => page.eval("[...document.querySelectorAll('.desktop .item')].map((i) => i.dataset.path)");
    const selected = () => page.eval("[...document.querySelectorAll('.desktop .item[aria-selected=\"true\"]')].map((i) => i.dataset.path)");
    const key = (k, mods = {}) => page.eval(`(() => { const s = document.querySelector('.desktop .surface'); s.focus(); s.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true, ...${JSON.stringify(mods)} })); })()`);
    const clickItem = (path) => page.eval(`document.querySelector('.desktop .item[data-path=${JSON.stringify(path)}]').click()`);
    const pendingText = () => page.eval("document.querySelector('.pending-bar')?.innerText ?? ''");
    const discard = async () => { if (await page.eval("!!document.querySelector('.pending-bar')")) { await page.click('.pending-bar button', 'discard all'); await sleep(200); } };
    const flash = () => page.eval("(() => { const f = document.querySelector('.desktop .flash'); return f && !f.hidden ? f.textContent : ''; })()");

    let n = await names();
    check(['song.wav', 'notes.txt', 'stems', 'cover'].every((x) => n.includes(x)), `the desktop lists the version's files and folders (${n.join(', ')})`);
    await key('Escape'); await sleep(50);
    check((await selected()).length === 0, 'nothing is selected at first');
    await key('ArrowRight'); await sleep(50);
    check((await selected()).length === 1, 'an arrow key selects one item');
    await key('a', { ctrlKey: true }); await sleep(50);
    check((await selected()).length === n.length, 'Ctrl+A selects every item');
    await key('Escape'); await sleep(50);
    check((await selected()).length === 0, 'Escape clears the selection');
    await key('s'); await sleep(50);
    check(JSON.stringify(await selected()) === JSON.stringify(['stems']), 'typing a letter jumps to the first name (in display order) that starts with it');
    await page.eval('document.querySelector(".desktop .item[data-path=\\"notes.txt\\"]").dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }))');
    await clickItem('notes.txt'); await sleep(50);
    check(JSON.stringify(await selected()) === JSON.stringify(['notes.txt']), 'clicking an item selects just it');

    // Rename in place (F2): a clash is refused, a free name is staged and shows as moved.
    await key('F2'); await sleep(100);
    check(await page.eval("!!document.querySelector('.desktop .rename-input')"), 'F2 opens an in-place rename box');
    const rename = (name) => page.eval(`(() => { const i = document.querySelector('.desktop .rename-input'); i.value = ${JSON.stringify(name)}; i.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); })()`);
    await rename('song.wav'); await sleep(100);
    check(/already here/.test(await flash()), 'renaming onto an existing name is refused, and says why');
    await rename('liner-notes.txt'); await sleep(150);
    n = await names();
    check(n.includes('liner-notes.txt') && !n.includes('notes.txt'), 'a rename shows the new name at once');
    check(await page.eval("document.querySelector('.desktop .item[data-path=\"liner-notes.txt\"]')?.classList.contains('is-moved')"), 'a renamed item is marked as not saved yet');
    check(/1 change|1 pending|change/i.test(await pendingText()), `the pending changes bar says something changed (${(await pendingText()).slice(0, 40).replace(/\n/g, ' ')})`);
    await key('z', { ctrlKey: true }); await sleep(150);
    n = await names();
    check(n.includes('notes.txt') && !n.includes('liner-notes.txt'), 'Ctrl+Z takes the last change back');

    // Delete, then duplicate and copy/paste.
    await clickItem('notes.txt'); await key('Delete'); await sleep(150);
    n = await names();
    check(!n.includes('notes.txt'), 'Delete removes the item from the next version');
    check(/only removed from the next version/.test(await flash()), 'and says older versions keep it');
    await key('z', { ctrlKey: true }); await sleep(150);
    check((await names()).includes('notes.txt'), 'the deletion can be undone');
    await clickItem('notes.txt'); await key('d', { ctrlKey: true }); await sleep(150);
    n = await names();
    check(n.filter((x) => x.startsWith('notes')).length === 2, `Ctrl+D makes a copy beside the original (${n.filter((x) => x.startsWith('notes')).join(', ')})`);
    await discard();
    await clickItem('song.wav'); await key('c', { ctrlKey: true }); await key('v', { ctrlKey: true }); await sleep(150);
    n = await names();
    check(n.filter((x) => x.startsWith('song')).length === 2, 'Ctrl+C then Ctrl+V pastes a copy into the same folder');
    await discard();

    // Drag a file onto a folder tile moves it there.
    const drag = (from, to, extra = {}) => page.eval(`(() => {
      const dt = new DataTransfer();
      const a = document.querySelector('.desktop .item[data-path=${JSON.stringify(from)}]');
      const b = document.querySelector('.desktop .item[data-path=${JSON.stringify(to)}]');
      const fire = (el, type) => el.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt, ...${JSON.stringify(extra)} }));
      fire(a, 'dragstart'); fire(b, 'dragover'); fire(b, 'drop'); fire(a, 'dragend');
    })()`);
    await drag('notes.txt', 'stems'); await sleep(200);
    n = await names();
    check(!n.includes('notes.txt'), 'dropping a file on a folder moves it out of this folder');
    check(/change|moved/i.test(await pendingText()), 'and it is a pending change, not saved yet');
    await discard();
    await drag('notes.txt', 'stems', { altKey: true }); await sleep(200);
    n = await names();
    check(n.includes('notes.txt'), 'dropping with Alt copies instead: the original stays');
    await discard();

    // The right-click menu and the keyboard route to it.
    await page.eval('document.querySelector(".desktop .item[data-path=\\"notes.txt\\"]").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 100, clientY: 100 }))');
    await page.waitFor("document.querySelector('.ctx-menu')", 'the file menu');
    t = await page.text('.ctx-menu');
    check(/rename/i.test(t) && /delete/i.test(t) && /download/i.test(t), 'right-click offers rename, delete and download');
    await page.eval("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))"); await sleep(100);
    await page.eval("document.querySelectorAll('.ctx-menu').forEach((m) => m.remove())");

    // The list view shows the same files in a table with sortable columns.
    await discard();
    await page.go('#/p/Night%20Drive');
    await page.waitFor("document.querySelector('.desktop .item')", 'the desktop again');
    check(await page.eval("document.querySelectorAll('.desktop .item').length") === n.length, 'reloading the page shows the same items; nothing was saved by accident');
  }

  console.log('Local sync (client mode)');
  {
    const clientDir = join(tmp, 'client2'), home = join(tmp, 'home2');
    mkdirSync(home, { recursive: true });
    const env = { ...process.env, STEMMA_CLIENT_DIR: clientDir, HOME: home, XDG_CONFIG_HOME: join(home, 'config') };
    delete env.STEMMA_DATA_DIR; delete env.APPDATA;
    procs.push(spawn(BIN, ['serve', '--bind', `127.0.0.1:${LOCAL_PORT}`], { stdio: 'ignore', env }));
    await waitHttp(`http://127.0.0.1:${LOCAL_PORT}/healthz`);
    for (let i = 0; i < 50 && !existsSync(join(clientDir, 'local-url')); i++) await sleep(100);
    // A new token for every run, left in the address the tray opens.
    const token = readFileSync(join(clientDir, 'local-url'), 'utf8').trim().split('?t=')[1];

    // Opening the address with the token lands on the page; first run goes to set up.
    await page.send('Page.navigate', { url: `http://127.0.0.1:${LOCAL_PORT}/?t=${token}` });
    // A computer with no store and no node is new: it is asked what it is for before anything else.
    await page.waitFor("location.hash === '#/welcome' && document.querySelector('a[href=\"#/folders/setup\"]')", 'the welcome page');
    t = await page.text();
    check(/keep my music here/.test(t) && /join someone else/.test(t), 'first run asks what this computer is for: keep the music here, or join a node');
    await page.click('a[href="#/folders/setup"]');
    await page.waitFor("location.pathname === '/' && location.hash.startsWith('#/folders') && document.querySelector('.ls-form')", 'first-run connect form');
    check(await page.eval("[...document.querySelectorAll('.topbar nav a')].map((a) => a.textContent).join(',')") === 'folders,set up', 'with no store the main app shows a short nav: folders and set up');
    check(!/log out/.test(await page.text('.topbar')), 'with no store there is nothing to sign in to');
    check(/connect to a node/.test(await page.text()), 'first run asks which node to connect to');
    await page.eval(`(() => { document.getElementById('c-url').value = ${JSON.stringify(aUrl)}; document.getElementById('c-user').value = 'admin'; document.getElementById('c-pass').value = ${JSON.stringify(PASSWORD)}; document.querySelector('.ls-form').requestSubmit(); })()`);
    await page.waitFor("document.querySelector('.ls-card')", 'this computer\'s settings after connecting');
    t = await page.text();
    check(/files only/.test(t) && /files and full history/.test(t) && /nodes this computer uses/.test(t), 'after connecting, set up shows what this computer keeps and which node it uses');
    check(!/the whole node/.test(t) && !/bring in selected/.test(t), 'set up no longer asks what to follow or lists projects to bring in');
    await page.shot('local-setup.png');

    // Uploads, covers and avatars go up as raw files (XHR); this computer's own server refuses a
    // change that is not marked as coming from its page. A file the node has no use for is answered
    // by the node (404, not found), never turned back at the gate with 403.
    const upload = await page.eval(`import('/api.js').then((m) => m.sendFile('PUT', '/api/projects/nothing-here/files/x', new Blob(['x'])).then(() => 0, (e) => e.status))`);
    check(upload !== 403, `a file sent from this computer's page passes its own server's gate (answered ${upload})`);

    // The shared poll helper: waits first, stops when satisfied, gives up after `tries`, aborts on a signal.
    const polled = await page.eval(`import('/util.js').then(async ({ poll }) => {
      let n = 0;
      const t0 = Date.now();
      const hit = await poll(async () => ++n, (v) => v >= 3, { every: 20 });
      const waited = Date.now() - t0;
      const first = await poll(async () => 'now', () => true, { every: 5000, immediate: true });
      const none = await poll(async () => 0, () => false, { every: 1, tries: 4 });
      const ac = new AbortController();
      const stopped = poll(async () => 0, () => false, { every: 30, signal: ac.signal }).then(() => 'finished', (e) => e.name);
      setTimeout(() => ac.abort(), 60);
      return { hit, waited, first, none: none === undefined, stopped: await stopped };
    })`);
    check(polled.hit === 3 && polled.waited >= 40 && polled.first === 'now' && polled.none && polled.stopped === 'AbortError', `poll waits, stops when satisfied, gives up after its tries and aborts (${JSON.stringify(polled)})`);

    // Reads that are not JSON: a file's text, and a HEAD probe for whether a preview exists.
    const rawReads = await page.eval(`import('/api.js').then(async (m) => ({
      text: typeof (await m.getText('/api/instance')) === 'string',
      refused: await m.getText('/api/nothing-here').then(() => 0, (e) => e.status),
      yes: await m.answers('/api/instance'),
      no: await m.answers('/api/nothing-here'),
    }))`);
    check(rawReads.text && rawReads.refused > 0 && rawReads.yes === true && rawReads.no === false, `getText and answers read plain files and say no plainly (${JSON.stringify(rawReads)})`);

    // Bring one project in to a new folder, from its own page.
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.ls-nf')", 'the projects not followed yet');
    t = await page.text();
    check(/Field Recordings/.test(t) && /Night Drive/.test(t), 'the node\'s shared projects are listed as not following');
    await page.go('#/folders/setup?project=Field%20Recordings');
    await page.waitFor("document.querySelector('#bring-dir') && /to come in/.test(document.querySelector('.ls-compare')?.textContent || '')", 'the bring-in page, from an old set up link');
    t = await page.text();
    check(/bring Field Recordings into a folder/.test(t) && /an empty or new folder/.test(t), 'bring in is a page about one project, saying what happens to the folder');
    check(!/Night Drive/.test(t) && await page.eval("!document.querySelector('input[type=radio], .ls-card')"),'the bring-in page asks nothing about other projects or this computer\'s settings');
    const frDir = join(tmp, 'SCOTTY_MUSIC');
    await page.eval(`(() => { const i = document.getElementById('bring-dir'); i.value = ${JSON.stringify(frDir)}; i.dispatchEvent(new Event('change')); })()`);
    await page.waitFor("/to come in/.test(document.querySelector('.ls-compare')?.textContent || '')", 'the comparison for the new folder');
    await page.shot('local-bring.png');
    await page.click('button', 'bring in Field Recordings');
    await page.waitFor("document.querySelector('.sync-table') && document.body.innerText.includes('in sync')", 'the followed folder in the overview', 30000);
    const frReal = realpathSync(frDir);
    check(readFileSync(join(frReal, 'notes.md'), 'utf8') === '# field recordings\n', 'bringing a project in downloads its files into the chosen folder');
    t = await page.text();
    check(/not following/.test(t) && /Night Drive/.test(t) && !/shared with you, not following[^]*Field Recordings/.test(t), 'projects not brought in stay listed as "not following"');
    await page.shot('local-overview.png');

    // A project nothing was saved to yet: no error, the page says what bringing it in means.
    cli(A, ['project', 'create', 'Empty Song']);
    await page.go('#/folders/bring?project=Empty%20Song');
    await page.waitFor("document.querySelector('#bring-dir') && !/comparing/.test(document.querySelector('.ls-compare')?.textContent || 'comparing')", 'the bring-in page of an empty project');
    t = await page.text('.ls-compare');
    check(/nothing has been saved to this project yet/.test(t) && !/no versions yet/.test(t), `an empty project can be brought in, and the page says pushing makes the first version (${t.slice(0, 80)})`);
    check(/copy as pathname/.test(await page.text()), 'the bring-in page says how to paste a folder\'s path from Finder');
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table')", 'the overview again');

    // A transfer that was cut off: the folder says what arrived and offers resume, not a fresh start.
    cli(A, ['snapshot', 'Field Recordings', '--dir', folder('field-more', { 'rain.flac': noise(3_100_000, 4), 'notes.md': '# field recordings\n', 'pier.txt': 'more from the pier\n' }), '-m', 'more from the pier']);
    const linkId = readdirSync(clientDir).find((n) => /^link-.*\.lock$/.test(n)).replace(/^link-|\.lock$/g, '');
    mkdirSync(join(clientDir, 'transfers'), { recursive: true });
    const cutOff = join(clientDir, 'transfers', `${linkId}.interrupted.json`);
    writeFileSync(cutOff, JSON.stringify({ op: 'pull', error: 'the connection dropped: timed out', at: 1, files_done: 3, files_total: 9, bytes_done: 3000000, bytes_total: 9000000 }));
    await page.send('Page.reload');
    await page.waitFor("document.querySelector('tr[data-project=\"Field Recordings\"] button')", 'the resume button on the folder row', 30000);
    const rowText = await page.text('tr[data-project="Field Recordings"]');
    check(/interrupted/.test(rowText) && /3 of 9 files here and checked/.test(rowText), 'an interrupted folder says what already arrived');
    check(await page.eval(`document.querySelector('tr[data-project="Field Recordings"] button').textContent === 'resume'`), 'an interrupted folder offers resume');
    await page.go(`#/folders/folder?dir=${encodeURIComponent(frReal)}`);
    await page.waitFor("document.body.innerText.includes('transfer interrupted')", 'the interrupted window on the folder page');
    check(/timed out/.test(await page.text()), 'the folder page says why it stopped');
    await page.shot('local-interrupted.png');
    await page.click('.win button, button', 'resume');
    await page.waitFor("!document.body.innerText.includes('transfer interrupted') && document.querySelector('.page-head')", 'the folder page after resuming', 30000);
    check(!existsSync(cutOff) && readFileSync(join(frReal, 'pier.txt'), 'utf8') === 'more from the pier\n', 'resuming brings the rest in and clears the note');
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table') && document.body.innerText.includes('in sync')", 'the overview after resuming', 30000);

    // The node saves new work; the folder changes too, one file on both sides.
    const fieldNode = folder('field2', { 'rain.flac': noise(3_100_000, 14), 'notes.md': '# field recordings\n', 'wind.wav': noise(500_000, 15) });
    cli(A, ['snapshot', 'Field Recordings', '--dir', fieldNode, '-m', 'wind at the pier']);
    writeFileSync(join(frReal, 'rain.flac'), noise(3_100_000, 16));
    writeFileSync(join(frReal, 'idea.txt'), 'only here\n');
    await page.click('button', 'refresh');
    await page.waitFor("document.querySelector('.ls-hot')", 'the diverged folder', 30000);
    check(/diverged/.test(await page.text('.sync-table')), 'a folder changed on both sides is marked diverged');

    // Reconcile: files that differ, with both versions playable side by side.
    await page.click('a', 'reconcile');
    await page.waitFor("document.querySelector('.ls-files')", 'the file list');
    t = await page.text();
    check(/rain\.flac/.test(t) && /conflict/.test(t) && /wind\.wav/.test(t) && /idea\.txt/.test(t), 'the reconcile screen lists conflicts, the node\'s files and mine');
    await page.click('.ls-file', 'rain.flac');
    await page.waitFor("document.querySelectorAll('.ls-sides audio').length === 2", 'both versions as players');
    check(true, 'selecting a conflicting audio file shows this folder\'s and the node\'s versions side by side');
    await page.shot('local-reconcile.png');
    check(readFileSync(join(frReal, 'idea.txt'), 'utf8') === 'only here\n' && !existsSync(join(frReal, 'wind.wav')), 'looking changed nothing in the folder');

    // The plan: a conflict needs a choice before it can be applied.
    await page.click('a', 'review plan');
    await page.waitFor("document.querySelector('.ls-conflict')", 'the plan with its conflict');
    check(await page.eval("[...document.querySelectorAll('button')].some((b) => /choose for 1 file first/.test(b.textContent) && b.disabled)"), 'apply stays disabled until every conflict has a choice');
    await page.click('.ls-conflict button', 'keep both');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => /apply this plan/.test(b.textContent) && !b.disabled)", 'apply enabled');
    t = await page.text();
    check(/will be added/.test(t) && /wind\.wav/.test(t), 'the plan lists the node\'s new file as an addition');
    await page.shot('local-plan.png');
    await page.click('button', 'apply this plan');
    await page.waitFor("document.body.innerText.includes('review and push')", 'the plan applied', 30000);
    check(existsSync(join(frReal, 'wind.wav')) && readFileSync(join(frReal, 'idea.txt'), 'utf8') === 'only here\n', 'applying brings in the node\'s file and keeps mine');
    check(readdirSync(frReal).some((n) => /^rain \(.+\)\.flac$/.test(n)), 'keep both saves the node\'s version beside mine, named for its author');

    // Pushing is a separate, explicit step.
    check(!/Field Recordings/.test(cli(A, ['log', 'Field Recordings']).split('\n').filter((l) => /idea/.test(l)).join('')), 'nothing was pushed by applying');
    await page.click('a', 'review and push');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => /^push [0-9]+ files?$/.test(b.textContent.trim()))", 'the push button');
    await page.click('button', 'push');
    await page.waitFor("document.body.innerText.includes('in sync')", 'in sync after pushing', 30000);
    check(/idea\.txt/.test(cli(A, ['checkout', 'Field Recordings', 'main', '--to', join(tmp, 'check-fr')]) + readFileSync(join(tmp, 'check-fr', 'idea.txt'), 'utf8') ? 'idea.txt' : ''), 'after the push the node has the merged folder');
    check(await page.eval("document.documentElement.scrollWidth <= innerWidth"), 'no horizontal scroll on the sync screens');

    // The same screens, on a phone.
    await page.size(390, 844, true);
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table')", 'overview on a phone');
    check(await page.eval("document.documentElement.scrollWidth <= innerWidth + 1"), 'the overview fits a phone without sideways scrolling');
    await page.size(1280, 900);

    // A moved folder is found again through the picker; a deleted one can be removed.
    const movedDir = join(dirname(frReal), 'SCOTTY_MUSIC_moved');
    renameSync(frReal, movedDir);
    await page.go('#/folders');
    await page.click('button', 'refresh');
    await page.waitFor("document.body.innerText.includes('folder not found')", 'the missing folder in the overview', 30000);
    await page.click('a', 'locate or remove');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.includes('locate folder'))", 'the locate button');
    t = await page.text();
    check(/moved or deleted\?/.test(t) && /stop following/.test(t), 'a missing folder offers to locate it or stop following');
    check(!/\bnull\b/.test(t), 'no stray "null" on a page with no actions');
    await page.click('button', 'locate folder');
    await page.waitFor("document.querySelector('.ls-modal-body .ls-dirs')", 'the folder picker');
    await page.eval(`(() => { document.querySelector('.ls-modal-body input[type=text]').value = 'SCOTTY_MUSIC_moved'; })()`);
    await page.click('.ls-modal-body button', 'use this folder');
    await page.waitFor("document.body.innerText.includes('in sync') && location.hash.includes('SCOTTY_MUSIC_moved')", 'the folder linked at its new place', 30000);
    check(true, 'pointing the link at the moved folder brings it back in sync, remembered state and all');
    rmSync(movedDir, { recursive: true, force: true });
    await page.go('#/folders');
    await page.click('button', 'refresh');
    await page.waitFor("document.body.innerText.includes('folder not found')", 'the deleted folder reported missing', 30000);
    await page.click('a', 'locate or remove');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.includes('stop following'))", 'the stop following button');
    await page.click('button', 'stop following');
    await page.click('.ls-confirm button', 'yes');
    await page.waitFor("document.body.innerText.includes('no folders yet')", 'the sync removed', 30000);
    check(/Field Recordings/.test(await page.text()), 'after removing the sync the project is offered again as "not following"');

    // The server answers nobody without the token.
    const noCookie = await fetch(`http://127.0.0.1:${LOCAL_PORT}/api/local/overview`);
    check(noCookie.status === 401, 'without the access token the local server refuses everything');
  }

  // Back to the node's own pages (still signed in there) for the rest of the run.
  await page.send('Page.navigate', { url: `${aUrl}/#/nodes` });
  await page.waitFor("document.querySelector('.topbar')", 'the node page again');

  // ---------- first run: this computer becomes a node ----------
  console.log('First-run setup (host)');
  {
    const clientDir = join(tmp, 'client3'), home = join(tmp, 'home3'), drive = join(tmp, 'music-drive');
    mkdirSync(home, { recursive: true }); mkdirSync(drive, { recursive: true });
    const env = { ...process.env, STEMMA_CLIENT_DIR: clientDir, HOME: home, XDG_CONFIG_HOME: join(home, 'config') };
    delete env.STEMMA_DATA_DIR; delete env.APPDATA;
    procs.push(spawn(BIN, ['serve', '--bind', `127.0.0.1:${SETUP_PORT}`, '--no-prebuild'], { stdio: 'ignore', env }));
    await waitHttp(`http://127.0.0.1:${SETUP_PORT}/healthz`);
    for (let i = 0; i < 50 && !existsSync(join(clientDir, 'local-url')); i++) await sleep(100);
    const setupToken = readFileSync(join(clientDir, 'local-url'), 'utf8').trim().split('?t=')[1];
    await page.send('Page.navigate', { url: `http://127.0.0.1:${SETUP_PORT}/?t=${setupToken}` });
    await page.waitFor("location.hash === '#/welcome'", 'the welcome page of a new computer');
    await page.click('a', 'set up a node here');
    await page.waitFor("document.querySelector('#s-path') && document.querySelector('#s-pass')", 'the node setup form');
    check(/where will the music live/.test(await page.text()) && /who are you/.test(await page.text()), 'setting up a node asks where the music lives and who the admin is');
    const fill = (id, v) => `(() => { const i = document.getElementById(${JSON.stringify(id)}); i.value = ${JSON.stringify(v)}; })()`;
    await page.eval(fill('s-path', drive)); await page.eval(fill('s-name', 'sam'));
    await page.eval(fill('s-pass', 'a long enough passphrase')); await page.eval(fill('s-again', 'something else entirely'));
    await page.eval("document.querySelector('.ls-form').requestSubmit()");
    await page.waitFor("/not the same/.test(document.querySelector('[role=alert]')?.textContent || '')", 'the mismatch message');
    check(!existsSync(join(drive, 'stemma')), 'two different passwords create nothing');
    await page.eval(fill('s-again', 'a long enough passphrase'));
    await page.eval("document.querySelector('.ls-form').requestSubmit()");
    // The drive here is this computer's own disk, so it asks once more before creating anything.
    await page.waitFor("document.getElementById('s-internal') && !document.getElementById('s-internal').closest('label').hidden", 'the question about the computer\'s own disk');
    check(!existsSync(join(drive, 'stemma')), 'the computer\'s own disk is not used until the person says yes');
    await page.eval("document.getElementById('s-internal').click(); document.querySelector('.ls-form').requestSubmit()");
    await page.waitFor("location.pathname === '/' && document.querySelector('.topbar .logout-btn')", 'the new node, signed in', 60000);
    check(existsSync(join(drive, 'stemma', 'config.toml')), 'the store was created in a folder called stemma on the chosen drive');
    check(/sam/.test(await page.text('.topbar')), 'the page lands signed in as the admin who was just created');
    check((await (await fetch(`http://127.0.0.1:${SETUP_PORT}/api/instance`, { headers: { host: `localhost:${SETUP_PORT}` } })).json()).kind === 'host', 'the same address now serves the node');
    check(readFileSync(join(home, 'config', 'stemma', 'config.toml'), 'utf8').includes('music-drive'), 'the new store is remembered for the next start');
    await page.send('Page.navigate', { url: `${aUrl}/#/` });
    await page.waitFor("document.querySelector('.topbar')", 'the first node again');
  }

  // ---------- both themes, phone width, errors ----------
  console.log('Themes and phone width');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .remote .fetch-panel, .peer-win .remote .muted')", 'nodes again');
  await sleep(500);
  await page.theme('light');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .remote .fetch-panel, .peer-win .remote .muted')", 'nodes in light');
  await page.go('#/settings/storage');
  await page.waitFor("document.querySelector('table.grid')", 'storage in light');
  await page.theme('dark');
  await page.size(390, 844, true);
  for (const route of ['#/settings/storage', '#/sync/nodes']) {
    await page.go(route);
    await page.waitFor("document.querySelector('.win')", 'page');
    await sleep(500);
    check(await page.eval('document.documentElement.scrollWidth <= innerWidth + 1'), `${route} fits a phone with no horizontal scroll`);
  }
  await page.shot('nodes-phone.png', { full: false });
  check(errors.length === 0, `no uncaught page errors${errors.length ? `: ${errors[0]}` : ''}`);

  // ---------- the service worker, ending with the node gone (so this comes last) ----------
  console.log('Offline (service worker)');
  await page.size(1280, 900, false);
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.waitFor("navigator.serviceWorker && navigator.serviceWorker.controller", 'the service worker to take control', 20000);
  check(true, 'a service worker runs on a node');
  await page.go(`#/p/${encodeURIComponent('Night Drive')}`);
  await page.waitFor("document.body.innerText.includes('song.wav')", 'the project page');
  const dataKeys = "caches.open('stemma-data-v1').then((c) => c.keys()).then((k) => k.map((r) => r.url))";
  await page.waitFor(`${dataKeys}.then((k) => k.some((u) => u.includes('/tree?')) && k.some((u) => u.includes('/log?')))`, 'the listings to be kept');
  check(true, 'the worker keeps a project page\'s listings');
  const ranged = await page.eval(`fetch('/api/projects/Night%20Drive/file?ref=main&path=notes.txt', { headers: { range: 'bytes=0-3' } }).then((r) => r.status)`);
  check(ranged === 206, 'a Range request is answered by the node, as a range');
  check(!(await page.eval(`${dataKeys}.then((k) => k.some((u) => u.includes('/file?')))`)), 'original files are never kept by the worker');
  // A song plays without waiting for its waveform: hold every waveform request open and open one.
  await page.eval(`(() => { const real = window.fetch; window.__realFetch = real; window.fetch = (u, o) => String(u?.url ?? u).includes('kind=waveform') ? new Promise(() => {}) : real(u, o); const d = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src'); Object.defineProperty(HTMLMediaElement.prototype, 'src', { ...d, set(v) { window.__audioSrc = v; d.set.call(this, v); } }); })()`);
  await page.go(`#/p/${encodeURIComponent('Night Drive')}?path=song.wav`);
  await page.waitFor("String(window.__audioSrc || '').includes('song.wav')", 'the song to be loaded while its waveform is still pending');
  check(true, 'a song is loaded into the player without waiting for its waveform');
  // iOS only lets the lock screen scrub a media element that is in the document.
  check(await page.eval("String(document.querySelector('body > audio')?.src || '').includes('song.wav')"), 'the player\'s audio element is in the document (the lock screen can scrub it)');
  // A paused track whose element has gone bad (iOS drops a paused stream) must resume, not stay
  // stuck until the app is relaunched: play reloads the same file and goes back to where it was.
  const resumed = await page.eval(`${mod('player.js')}.then(async (p) => {
    const a = p.audio;
    const within = (ms, pr) => Promise.race([pr, new Promise((r) => setTimeout(r, ms))]);
    // A real, decodable file (the seeded song.wav is random bytes): 3 s of 8 kHz 8-bit silence.
    const n = 24000, b = new DataView(new ArrayBuffer(44 + n)); let o = 0;
    const s4 = (t) => { for (const c of t) b.setUint8(o++, c.charCodeAt(0)); };
    const u32 = (v) => { b.setUint32(o, v, true); o += 4; }; const u16 = (v) => { b.setUint16(o, v, true); o += 2; };
    s4('RIFF'); u32(36 + n); s4('WAVE'); s4('fmt '); u32(16); u16(1); u16(1); u32(8000); u32(8000); u16(1); u16(8); s4('data'); u32(n);
    for (let i = 0; i < n; i++) b.setUint8(44 + i, 128);
    const src = URL.createObjectURL(new Blob([b.buffer], { type: 'audio/wav' }));
    const meta = () => within(5000, new Promise((r) => { if (a.readyState >= 1) r(); else a.addEventListener('loadedmetadata', r, { once: true }); }));
    p.loadTrack({ key: 'ui-resume', title: 'silence.wav', src });
    await meta();
    a.currentTime = 1.5; a.dispatchEvent(new Event('timeupdate'));
    window.__audioSrc = '';
    a.dispatchEvent(new Event('error')); // paused, mid-track: the connection went, not the file
    const stayed = p.getTrack()?.key === 'ui-resume' && window.__audioSrc === '';
    const real = a.play;
    a.play = function () { a.play = real; return Promise.reject(new DOMException('gone', 'NotSupportedError')); };
    p.resume();
    await new Promise((r) => setTimeout(r, 50));
    const reloaded = window.__audioSrc === src;
    await meta();
    await new Promise((r) => setTimeout(r, 100));
    a.pause();
    const at = a.currentTime;
    p.clearTrack();
    return { stayed, reloaded, at };
  })`);
  check(resumed.stayed, 'an error while paused mid-track keeps the track (no skip, no reload yet)');
  check(resumed.reloaded && Math.abs(resumed.at - 1.5) < 0.2, `play after the element went bad reloads the track at the same place (at ${resumed.at})`);
  // The waveform view itself: it paints, a click seeks, the keys skip and zoom, a wheel zooms and a
  // drag pans a zoomed view without seeking.
  const wave = await page.eval(`Promise.all([${mod('waveform.js')}, ${mod('player.js')}]).then(async ([w, p]) => {
    const n = 24000, b = new DataView(new ArrayBuffer(44 + n)); let o = 0;
    const s4 = (t) => { for (const c of t) b.setUint8(o++, c.charCodeAt(0)); };
    const u32 = (v) => { b.setUint32(o, v, true); o += 4; }; const u16 = (v) => { b.setUint16(o, v, true); o += 2; };
    s4('RIFF'); u32(36 + n); s4('WAVE'); s4('fmt '); u32(16); u16(1); u16(1); u32(8000); u32(8000); u16(1); u16(8); s4('data'); u32(n);
    for (let i = 0; i < n; i++) b.setUint8(44 + i, 128);
    const src = URL.createObjectURL(new Blob([b.buffer], { type: 'audio/wav' }));
    p.loadTrack({ key: 'ui-wave', title: 'wave.wav', src });
    await new Promise((r) => { if (p.audio.readyState >= 1) r(); else p.audio.addEventListener('loadedmetadata', r, { once: true }); });
    const host = document.createElement('div'); host.style.cssText = 'position:fixed;left:0;top:0;width:600px;z-index:99999';
    document.body.append(host);
    const peaks = Array.from({ length: 600 }, (_, i) => 0.2 + 0.8 * Math.abs(Math.sin(i / 7)));
    const view = w.waveformPlayer({ key: 'ui-wave', peaks, duration: 3 });
    host.append(view);
    const canvas = view.querySelector('canvas');
    canvas.setPointerCapture = () => {};
    await new Promise((r) => setTimeout(r, 100));
    const frame = () => canvas.toDataURL();
    const painted = () => { const d = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height).data; let n = 0; for (let i = 3; i < d.length; i += 4) if (d[i]) n++; return n; };
    const rect = canvas.getBoundingClientRect();
    const at = (f) => rect.left + rect.width * f;
    const pointer = (type, x) => canvas.dispatchEvent(new PointerEvent(type, { clientX: x, clientY: rect.top + 10, pointerId: 1, bubbles: true }));
    const key = (k) => canvas.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true }));
    const tick = () => new Promise((r) => setTimeout(r, 30));
    const out = { painted: painted() };
    pointer('pointerdown', at(0.25)); pointer('pointerup', at(0.25)); await tick();
    out.sought = p.audio.currentTime;
    key('ArrowRight'); await tick();
    out.skipped = p.audio.currentTime - out.sought;
    const whole = frame();
    key('+'); await tick(); key('+'); await tick();
    const zoomed = frame();
    out.zoomChanges = zoomed !== whole;
    const before = p.audio.currentTime;
    pointer('pointerdown', at(0.5)); pointer('pointermove', at(0.2)); pointer('pointerup', at(0.2)); await tick();
    out.dragPans = frame() !== zoomed && p.audio.currentTime === before;
    key('0'); await tick();
    out.fitBack = frame() === whole;
    canvas.dispatchEvent(new WheelEvent('wheel', { ctrlKey: true, deltaY: -100, clientX: at(0.5), clientY: rect.top + 10, bubbles: true, cancelable: true })); await tick();
    out.wheelZooms = frame() !== whole;
    key('0'); await tick();
    view.setStatus('nothing here'); await tick();
    out.status = frame() !== whole;
    host.remove(); p.clearTrack();
    return out;
  })`);
  check(wave.painted > 500, `the waveform paints bars (${wave.painted} pixels)`);
  check(Math.abs(wave.sought - 0.75) < 0.1, `a click on the waveform seeks to that point (${wave.sought})`);
  check(Math.abs(wave.skipped - 0.3) < 0.05, `the right arrow skips a tenth of a short clip (${wave.skipped})`);
  check(wave.zoomChanges && wave.fitBack, 'the + key zooms and the 0 key shows the whole file again');
  check(wave.dragPans, 'dragging a zoomed waveform pans it without seeking');
  check(wave.wheelZooms, 'ctrl + wheel zooms the waveform');
  check(wave.status, 'a status line is drawn over the waveform');
  // While the waveform is pending the placeholder moves (a swell travels along it); it is still when it is not.
  const frame1 = await page.eval("document.querySelector('canvas.waveform').toDataURL()");
  await page.eval("new Promise((r) => setTimeout(r, 400))");
  const frame2 = await page.eval("document.querySelector('canvas.waveform').toDataURL()");
  check(frame1 !== frame2, 'the waveform placeholder animates while the waveform is being made');
  await page.eval('window.fetch = window.__realFetch');
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.body.innerText.includes('song.wav')", 'the project page after a reload', 20000);
  await page.waitFor("performance.getEntriesByType('resource').some((r) => r.name.includes('/v/'))", 'the assets of the reloaded page');
  const fetched = await page.eval("performance.getEntriesByType('resource').filter((r) => r.name.includes('/v/') && r.transferSize > 0).map((r) => r.name)");
  check(fetched.length === 0, `a reload asks the node for no versioned assets (asked for: ${fetched.slice(0, 3).join(', ')})`);
  await nodeA.kill();
  await sleep(500);
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.querySelector('.node-banner') && document.body.innerText.includes('song.wav')", 'the project page with the node gone', 20000);
  check(await page.eval("!document.querySelector('.node-banner').hidden"), 'with the node gone a kept project page opens and the banner says so');
  check(await page.eval("location.hash.startsWith('#/p/')"), 'with the node gone the app stays on the page asked for');
  await page.click('.logout-btn');
  await page.waitFor("document.querySelector('input[name=name]')", 'the login form after signing out');
  await page.waitFor(`${dataKeys}.then((k) => k.length === 0)`, 'the kept data to be cleared');
  check(true, 'signing out empties the kept data');
}

try { await main(); } catch (err) { failures.push(String(err.stack || err)); console.error(err); }
for (const p of procs) { try { p.kill(); } catch { /* gone */ } }
await sleep(300);
if (!keep) { try { rmSync(tmp, { recursive: true, force: true }); } catch { /* best effort */ } }
console.log(`\n${passed} checks passed${failures.length ? `, ${failures.length} failed:\n - ${failures.join('\n - ')}` : ''}`);
process.exit(failures.length ? 1 : 0);
