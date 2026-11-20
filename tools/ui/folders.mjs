// Folders inside the node's own pages.
import { spawnSync } from 'node:child_process';
import { writeFileSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { check, sleep, folder, serve, PASSWORD, BIN, tmp } from './harness.mjs';

export async function folders(ctx) {
  const { page, aUrl } = ctx;
  let t;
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
    // A first upload another process runs (`stemma sync` from the command line): the band says so,
    // with its progress. The band is placed after it is made, as the sync page does; it used to stop
    // asking at once and stay empty.
    t = await page.eval(`(async () => {
      const real = window.fetch;
      window.fetch = (u, o) => String(u).includes('/api/local/activity')
        ? Promise.resolve(new Response(JSON.stringify({ jobs: [], busy: [{ project: 'MP3_Library', folder: '/music/MP3_Library', first: true,
            by: { what: 'a sync', process: 'stemma sync', started: 1795000000 },
            transfer: { direction: 'up', files_done: 1200, files_total: 4000, bytes_done: 5e9, bytes_total: 2e10, current: 'a.mp3', speed_bps: 8e6, eta_secs: 1900 } }] }), { headers: { 'content-type': 'application/json' } }))
        : real(u, o);
      const src = [...document.querySelectorAll('script[src]')].map((s) => s.src).find((s) => s.includes('/app.js'));
      const { activityBand } = await import(src.replace(/app\\.js.*$/, 'foldertransfer.js'));
      const band = activityBand();
      await new Promise((r) => setTimeout(r, 400));
      document.body.append(band);
      await new Promise((r) => setTimeout(r, 1500));
      window.fetch = real;
      const text = band.innerText;
      band.remove();
      return text;
    })()`);
    check(/first upload from the command line/.test(t) && /4000 files/.test(t), `a first upload from the command line shows in "syncing now" with its progress (${t.slice(0, 120)})`);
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

}
