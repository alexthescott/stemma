// Drives the web UI in a headless Edge/Chrome against a THROWAWAY pair of nodes with mock data,
// checks the Storage and Nodes pages end to end (link, directions, fetch, push, limit) and, with
// --shots <dir>, writes the README screenshots. It never touches a real library: it makes its own
// temporary data directories, serves on spare localhost ports, and shuts everything down.
//
//   cargo build && node tools/ui_check.mjs [--shots docs/screenshots] [--keep] [--all-sizes] [--only <scenario>[,<scenario>]] [--look <dir>]
//
// The harness (tools/ui/harness.mjs) holds what is shared; each scenario is one file in tools/ui/
// and runs in the order listed below, in the one browser page, on the same two nodes.
// No dependencies: Node 22+ (global WebSocket) and a Chromium-family browser. Set BROWSER=/path
// to choose one.

import { spawn } from 'node:child_process';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { rmSync } from 'node:fs';
import { A_PORT, B_PORT, C_PORT, CDP_PORT, LOCAL_PORT, PASSWORD, SETUP_PORT, Page, browserPath, check, cli, failures, folder, keep, noise, only, passed, portFree, procs, serve, sleep, tmp, waitHttp } from './ui/harness.mjs';
import { a11y } from './ui/a11y.mjs';
import { account } from './ui/account.mjs';
import { player } from './ui/player.mjs';
import { settings } from './ui/settings.mjs';
import { lines } from './ui/lines.mjs';
import { nodes, syncUnread } from './ui/nodes.mjs';
import { signin } from './ui/signin.mjs';
import { move } from './ui/move.mjs';
import { folders } from './ui/folders.mjs';
import { projectfolders } from './ui/projectfolders.mjs';
import { plates } from './ui/plates.mjs';
import { desktop } from './ui/desktop.mjs';
import { convert } from './ui/convert.mjs';
import { localsync } from './ui/localsync.mjs';
import { firstrun } from './ui/firstrun.mjs';
import { themes } from './ui/themes.mjs';
import { worker } from './ui/worker.mjs';
import { playback } from './ui/playback.mjs';
import { offline } from './ui/offline.mjs';
import { sharelinks } from './ui/sharelinks.mjs';
import { sharein } from './ui/sharein.mjs';
import { comments } from './ui/comments.mjs';
import { live } from './ui/live.mjs';
import { nodegone } from './ui/nodegone.mjs';
import { leftbehind } from './ui/leftbehind.mjs';
import { layout } from './ui/layout.mjs';
import { reviewfixes } from './ui/reviewfixes.mjs';
import { messyuser } from './ui/messyuser.mjs';
import { messypeers } from './ui/messypeers.mjs';
import { messydrop } from './ui/messydrop.mjs';
import { messynotes } from './ui/messynotes.mjs';
import { phone } from './ui/phone.mjs';

async function main() {
  for (const port of [A_PORT, B_PORT, C_PORT, LOCAL_PORT, SETUP_PORT, CDP_PORT]) await portFree(port);
  console.log('Setting up three throwaway nodes\u2026');
  const A = join(tmp, 'mini'), B = join(tmp, 'laptop'), C = join(tmp, 'studio');
  mkdirSync(join(tmp, 'client'), { recursive: true });
  for (const s of [A, B, C]) cli(s, ['init', '--password-stdin'], `${PASSWORD}\n`);

  // Mock library on the Mac Mini ("A"): an album and a field-recording set.
  const album = folder('album', { 'song.wav': noise(4_200_000, 1), 'stems/drums.wav': noise(2_600_000, 2), 'notes.txt': 'first mix\n', 'cover/art.png': noise(90_000, 3) });
  cli(A, ['project', 'create', 'Night Drive']);
  cli(A, ['snapshot', 'Night Drive', '--dir', album, '--author', 'admin', '-m', 'first mix']);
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

  // A third node ("studio"), paired only by the scenarios that need three (messypeers), so the
  // others see the same two-node world as before.
  const nodeA = serve(A, A_PORT); serve(B, B_PORT); serve(C, C_PORT);
  await Promise.all([A_PORT, B_PORT, C_PORT].map((p) => waitHttp(`http://127.0.0.1:${p}/healthz`)));
  // The mini is opened at `localhost`, the one address a passkey for this computer works at (changes
  // to its settings need one); the laptop by IP, like a node somewhere else.
  const aUrl = `http://localhost:${A_PORT}`, bUrl = `http://127.0.0.1:${B_PORT}`, cUrl = `http://127.0.0.1:${C_PORT}`;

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
  await page.track();
  await page.send('Page.enable'); await page.send('Runtime.enable');
  // Keep the page visible and focused. Headless Edge on Windows turns it "hidden" in the middle of a run
  // (the upload dialog is where it showed); a hidden page gets no animation frames and the app closes its
  // event stream, so the waveform, live-update and upload-retry checks failed for no fault of the app.
  await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await page.send('Page.bringToFront');
  // Desktop size, mouse input, and dark: pages with no account (client mode) follow the system's choice.
  await page.restore();
  const errors = [];
  page.ws.addEventListener('message', (m) => { const d = JSON.parse(m.data); if (d.method === 'Runtime.exceptionThrown') errors.push(d.params.exceptionDetails.exception?.description || d.params.exceptionDetails.text); });

  console.log('Sign in');
  await page.send('Page.navigate', { url: `${aUrl}/#/login` });
  await page.waitFor("document.querySelector('input[name=name]')", 'login form');
  await page.eval(`(() => { document.querySelector('input[name=name]').value = 'admin'; document.querySelector('input[name=password]').value = ${JSON.stringify(PASSWORD)}; document.querySelector('form').requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.topbar')", 'top bar after login');
  await page.theme('dark'); // screenshots are dark; the light theme is still checked further down
  // The harness itself: a wait on a promise waits for what it resolves to. (It once took the promise
  // for a yes, so a check after it raced the page: playing from a synced folder failed on Windows.)
  check(await page.waitFor('new Promise((r) => setTimeout(() => r(false), 50))', 'a promise of false', 400).then(() => false, () => true)
    && await page.waitFor('new Promise((r) => setTimeout(() => r(true), 50))', 'a promise of true', 2000), 'waiting on a promise waits for its answer');


  const ctx = { page, A, B, C, aUrl, bUrl, cUrl, bCode, nodeA, errors };
  // In order: signin is late because it takes the tab to the laptop and back, and the passkey kept
  // for localhost does not survive that. Everything after it starts from a fresh page and changes no
  // settings. layout, reviewfixes and the messy walks come before nodegone, which stops the mini.
  const scenarios = { account, player, settings, lines, nodes, folders, projectfolders, plates, desktop, convert, localsync, firstrun, themes, signin, move, worker, playback, offline, sharelinks, sharein, syncUnread, leftbehind, a11y, comments, live, layout, reviewfixes, messyuser, messypeers, messydrop, messynotes, phone, nodegone };
  const wanted = only?.split(',');
  const missing = wanted?.find((n) => !scenarios[n]);
  if (missing) throw new Error(`no scenario called ${missing} (there are: ${Object.keys(scenarios).join(', ')})`);
  for (const [name, run] of Object.entries(scenarios)) if (!wanted || wanted.includes(name)) await run(ctx);
}

try { await main(); } catch (err) { failures.push(String(err.stack || err)); console.error(err); }
for (const p of procs) { try { p.kill(); } catch { /* gone */ } }
await sleep(300);
if (!keep) { try { rmSync(tmp, { recursive: true, force: true }); } catch { /* best effort */ } }
console.log(`\n${passed} checks passed${failures.length ? `, ${failures.length} failed:\n - ${failures.join('\n - ')}` : ''}`);
process.exit(failures.length ? 1 : 0);
