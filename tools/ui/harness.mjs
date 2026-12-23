// What every UI scenario shares: the temporary directory, the nodes' command line, the browser's
// DevTools client, and the pass/fail count. Importing this checks that a browser and a build exist.
//
// No dependencies: Node 22+ (global WebSocket) and a Chromium-family browser. Set BROWSER=/path
// to choose one.

import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, readFileSync, mkdirSync, existsSync, rmSync, realpathSync, readdirSync, renameSync, openSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'node:net';

export const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
export const BIN = process.env.STEMMA_BIN || join(root, process.platform === 'win32' ? 'target/debug/stemma.exe' : 'target/debug/stemma');
export const args = process.argv.slice(2);
export const shotsDir = args.includes('--shots') ? resolve(args[args.indexOf('--shots') + 1]) : null;
export const keep = args.includes('--keep');
/** `--all-sizes` adds the edge sizes (wide desktop) to the layout sweep. */
export const allSizes = args.includes('--all-sizes');
/** `--only <scenario>`: set up the nodes and sign in, then run just that scenario, or a comma-separated few
 *  (settings, folders and move need the passkey that account makes). */
export const only = args.includes('--only') ? args[args.indexOf('--only') + 1] : null;
/** The sizes the layout sweep runs at. `edge` ones run only with --all-sizes. Touch sizes report
 *  `pointer: coarse` and `hover: none` like a phone or tablet does. */
export const VIEWPORTS = {
  phone: { w: 390, h: 844, touch: true },
  'small-phone': { w: 320, h: 568, touch: true },
  'big-phone': { w: 402, h: 874, touch: true },
  tablet: { w: 820, h: 1180, touch: true },
  desktop: { w: 1280, h: 900, touch: false },
  wide: { w: 1920, h: 1080, touch: false, edge: true },
};
export const PHONES = ['small-phone', 'phone', 'big-phone'];
export const PASSWORD = 'correct horse battery';
/** `STEMMA_UI_PORT=18500` moves every port, so two `--only` runs can go at the same time. */
const BASE = Number(process.env.STEMMA_UI_PORT || 18480);
export const A_PORT = BASE, B_PORT = BASE + 1, LOCAL_PORT = BASE + 2, SETUP_PORT = BASE + 3, C_PORT = BASE + 4, CDP_PORT = BASE + 853;

const BROWSERS = [
  process.env.BROWSER,
  '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/Applications/Chromium.app/Contents/MacOS/Chromium',
  '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/microsoft-edge',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
].filter(Boolean);
export const browserPath = BROWSERS.find((p) => existsSync(p));
if (!browserPath) { console.error('No Chromium-family browser found; set BROWSER=/path/to/it'); process.exit(2); }
if (!existsSync(BIN)) { console.error(`Build first: cargo build (${BIN} not found)`); process.exit(2); }

export const tmp = mkdtempSync(join(tmpdir(), 'stemma-ui-'));
// No test node may see this computer's real Tailscale (its name would end up in the screenshots).
process.env.STEMMA_TAILSCALE = join(tmp, 'no-tailscale');
export const procs = [];
export let passed = 0;
export const failures = [];
export const check = (ok, what) => { if (ok) { passed++; console.log(`  ok   ${what}`); } else { failures.push(what); console.log(`  FAIL ${what}`); } };
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export function cli(store, argv, input) {
  const r = spawnSync(BIN, ['--data-dir', store, ...argv], { input, encoding: 'utf8', env: { ...process.env, STEMMA_CLIENT_DIR: join(tmp, 'client'), STEMMA_CACHE_DIR: join(tmp, 'cache') } });
  if (r.status !== 0) throw new Error(`stemma ${argv.join(' ')} failed:\n${r.stdout}${r.stderr}`);
  return r.stdout;
}

export function noise(len, seed) {
  const b = Buffer.alloc(len);
  let x = (BigInt(seed) * 0x9E3779B97F4A7C15n) | 1n;
  for (let i = 0; i < len; i++) { x ^= (x << 13n) & 0xFFFFFFFFFFFFFFFFn; x ^= x >> 7n; x ^= (x << 17n) & 0xFFFFFFFFFFFFFFFFn; b[i] = Number((x >> 24n) & 0xFFn); }
  return b;
}
export function folder(name, files) {
  const dir = join(tmp, 'src', name);
  for (const [p, data] of Object.entries(files)) {
    const full = join(dir, p);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, data);
  }
  return dir;
}

export function serve(store, port) {
  // A node reads the client config directory for its own folder links; keep it to this run's, never the real one.
  // Its log goes beside the run's data (kept with --keep), for when a check needs to know why.
  const log = openSync(join(tmp, `serve-${port}.log`), 'a');
  const p = spawn(BIN, ['--data-dir', store, 'serve', '--bind', `127.0.0.1:${port}`, '--no-prebuild'], { stdio: ['ignore', log, log], env: { ...process.env, STEMMA_CLIENT_DIR: join(tmp, 'client'), STEMMA_LOG: 'debug' } });
  procs.push(p);
  return p;
}
export async function waitHttp(url) {
  for (let i = 0; i < 100; i++) { try { const r = await fetch(url); if (r.ok) return; } catch { /* not yet */ } await sleep(100); }
  throw new Error(`${url} never came up`);
}

// ---- minimal DevTools client ----
export class Page {
  constructor(ws) { this.ws = ws; this.id = 0; this.pending = new Map(); ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && this.pending.has(d.id)) { const { res, rej } = this.pending.get(d.id); this.pending.delete(d.id); d.error ? rej(new Error(d.error.message)) : res(d.result); } }; }
  /** A browser that never answers fails the run by name instead of leaving it waiting for good. */
  send(method, params = {}, ms = 120000) {
    const id = ++this.id;
    this.ws.send(JSON.stringify({ id, method, params }));
    return new Promise((res, rej) => {
      const late = setTimeout(() => { this.pending.delete(id); rej(new Error(`the browser did not answer ${method} ${JSON.stringify(params).slice(0, 200)} in ${ms / 1000} s`)); }, ms);
      const end = (fn) => (v) => { clearTimeout(late); fn(v); };
      this.pending.set(id, { res: end(res), rej: end(rej) });
    });
  }
  /** `gesture` runs it as if a person had just tapped, which a browser wants before it plays sound. */
  async eval(expr, { gesture = false } = {}) {
    const r = await this.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true, userGesture: gesture });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  }
  /** Waits for `expr` to be truthy. A promise is awaited first: `!!promise` is always true, so a wait on
   *  one (`mod('player.js').then(...)`) used to pass at once and the check after it raced the page. */
  async waitFor(expr, what, ms = 15000) {
    const end = Date.now() + ms;
    while (Date.now() < end) { try { if (await this.eval(`(async () => !!(await (${expr})))()`)) return true; } catch { /* page navigating */ } await sleep(120); }
    const seen = await this.eval("document.body.innerText.slice(0, 400)").catch(() => '(page not readable)');
    throw new Error(`timed out waiting for: ${what}\nthe page said: ${seen}`);
  }
  /** Loads `url` afresh and waits for the new document. The old one still answers while the load runs, and
   *  navigating again at that moment can leave Chromium never answering. */
  async fresh(url, what) {
    await this.eval('window.__old = true');
    await this.send('Page.navigate', { url });
    await this.send('Page.reload', { ignoreCache: false });
    await this.waitFor("!window.__old && document.readyState === 'complete' && document.querySelector('.topbar')", what);
  }
  /** Changes the route and waits until the app has drawn it. `settle: false` returns as soon as the
   *  app has started, for a check about the page while it loads. */
  async go(hash, { settle = true } = {}) {
    await this.eval(`new Promise((done) => { const before = location.href; addEventListener('hashchange', () => done(), { once: true }); location.hash = ${JSON.stringify(hash)}; if (location.href === before) done(); })`);
    if (settle) { await this.settled(); await this.frames(); }
  }
  /** Until the browser has drawn what was just changed, and run the resize and scroll events that
   *  came with it. A tab in the background draws nothing, hence the time limit. */
  frames() { return this.eval('new Promise((done) => { requestAnimationFrame(() => requestAnimationFrame(done)); setTimeout(done, 500); })'); }
  /** Counts the page's requests in flight, for quiet(). Called once, before the first navigation. */
  async track() {
    await this.send('Page.enable');
    await this.send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => { window.__inflight = 0; const real = window.fetch; window.fetch = (...a) => { window.__inflight++; return real(...a).finally(() => { window.__inflight--; }); }; })()` });
  }
  /** Until the page asks the node for nothing more and has drawn the answers. */
  async quiet() {
    for (let i = 0; i < 2; i++) {
      await this.waitFor("!window.__inflight && !document.body.hasAttribute('aria-busy')", 'the page to stop asking the node', 30000);
      await this.frames();
    }
  }
  /** A check of something that is about to be true: waits for it, and fails the check if it never is. */
  async becomes(expr, what, ms = 5000) {
    const ok = await this.waitFor(expr, '', ms).catch(() => false);
    check(ok, typeof what === 'function' ? await what() : what);
  }
  /** Reloads and waits for the new document: the old one still answers while the load runs. */
  async reload(what, ready = '.topbar') {
    await this.eval('window.__old = true');
    await this.send('Page.reload', { ignoreCache: false });
    await this.waitFor(`!window.__old && document.readyState === 'complete' && document.querySelector(${JSON.stringify(ready)})`, what);
  }
  /** Waits until the page being built is swapped in: until then the old one is still on screen. */
  async settled() { await this.waitFor("!document.body.hasAttribute('aria-busy')", 'the page to finish loading', 30000); }
  async click(selector, text) {
    const ok = await this.eval(`(() => { const els = [...document.querySelectorAll(${JSON.stringify(selector)})]; const el = ${text ? `els.find((e) => e.textContent.trim().includes(${JSON.stringify(text)}))` : 'els[0]'}; if (!el) return false; el.click(); return true; })()`);
    if (!ok) throw new Error(`nothing to click: ${selector} ${text || ''}`);
  }
  text(selector = 'body') { return this.eval(`document.querySelector(${JSON.stringify(selector)})?.innerText ?? ''`); }
  /** `height` keeps only the top of the viewport (CSS pixels), for a shot about one strip of the page. */
  async shot(name, { full = true, height, dir = shotsDir } = {}) {
    if (!dir) return;
    mkdirSync(dir, { recursive: true });
    const clip = height ? { x: 0, y: 0, width: await this.eval('innerWidth'), height, scale: 1 } : undefined;
    const r = await this.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: full && !height, ...(clip ? { clip } : {}) });
    writeFileSync(join(dir, name), Buffer.from(r.data, 'base64'));
  }
  async theme(t) {
    await this.eval(`(async () => { const csrf = (await fetch('/api/me').then((r) => r.json())).csrf; await fetch('/api/me/prefs', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify({ theme: ${JSON.stringify(t)} }) }); })()`);
    await this.reload('page after changing theme');
  }
  async size(w, h, mobile = false) {
    this.width = w;
    await this.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
    await this.frames();
  }
  /** How far the page runs past the width it was given, and what does. Not measured with innerWidth:
   *  a phone browser zooms out to fit a page that is too wide, and innerWidth grows with it. */
  overflow() {
    return this.eval(`(() => { const W = ${this.width}, over = document.documentElement.scrollWidth - W; const who = over > 0 ? [...document.querySelectorAll('body *')].filter((e) => e.getBoundingClientRect().right > W + 1).slice(0, 3).map((e) => e.tagName.toLowerCase() + '.' + e.className).join(', ') : ''; return [over, who]; })()`);
  }
  /** One of VIEWPORTS: its size, and touch input (with coarse pointer, no hover) on the touch ones. */
  async device(name) {
    const v = VIEWPORTS[name];
    await this.size(v.w, v.h, v.touch);
    await this.send('Emulation.setTouchEmulationEnabled', { enabled: v.touch, maxTouchPoints: v.touch ? 5 : 1 });
    await this.send('Emulation.setEmulatedMedia', { features: [
      { name: 'prefers-color-scheme', value: 'dark' },
      { name: 'pointer', value: v.touch ? 'coarse' : 'fine' }, { name: 'any-pointer', value: v.touch ? 'coarse' : 'fine' },
      { name: 'hover', value: v.touch ? 'none' : 'hover' }, { name: 'any-hover', value: v.touch ? 'none' : 'hover' },
    ] });
    // The resize closes open menus: it has to have happened before the caller opens one.
    await this.frames();
  }
  /** Back to the desktop size every scenario starts from. */
  restore() { return this.device('desktop'); }
}

/** Throws if something already listens on `port`: a node left over from an earlier run would
 *  answer in place of this run's, and its old data makes checks fail for no reason. */
export function portFree(port) {
  return new Promise((ok, fail) => {
    const srv = createServer();
    srv.once('error', () => fail(new Error(`port ${port} is in use (a node left from an earlier run? see \`lsof -nP -iTCP:${port} -sTCP:LISTEN\`)`)));
    srv.listen(port, '127.0.0.1', () => srv.close(() => ok()));
  });
}

/** The page's own modules, at the versioned address it loaded them from (one instance each). */
export const mod = (file) => `import(document.querySelector('script[type=module]').src.replace(/app\\.js$/, '${file}'))`;

/** What the service worker has kept of the node's answers. */
/** The project page's history starts as a narrow graph; the list and its scope buttons are in the full view. */
export async function fullHistory(page) {
  await page.waitFor("document.querySelector('.history-rail, .win.history')", 'the history beside the files');
  await page.eval("document.querySelector('.history-rail .rail-open')?.click()");
  await page.waitFor("document.querySelector('.win.history')", 'the full history');
}

export const dataKeys = "caches.open('stemma-data-v1').then((c) => c.keys()).then((k) => k.map((r) => r.url))";
