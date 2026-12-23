// Folders inside the node's own pages.
import { spawnSync } from 'node:child_process';
import { writeFileSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { check, folder, serve, PASSWORD, BIN, tmp } from './harness.mjs';
import { phoneFits } from './audit.mjs';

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
    mkdirSync(join(here, 'takes')); // an empty folder counts as a change here too

    // The project page shows the node's version next to the local one.
    await page.go('#/p/Night%20Drive');
    await page.waitFor("document.querySelector('.local-folder-win')", 'the local folder on the project page', 30000);
    check(/changed here/.test(await page.text('.chip-sync')) && await page.eval("document.querySelector('.chip-sync').classList.contains('attention') && !document.querySelector('.chip-sync').hidden"), 'the sync chip says the folder here has changes, without opening it');
    await page.click('.chip-sync');
    check(/2 files and 1 empty folder changed/.test(await page.text('.local-folder-win')) && /push 2 files and 1 empty folder/.test(await page.text('.local-folder-win')), 'the folder row counts changed files and empty folders, and opens to list them');
    await page.eval("document.querySelectorAll('.local-folder-win details').forEach((d) => { d.open = true; })");
    t = await page.text('.local-folder-win');
    check(/on the node/.test(t) && /on this computer/.test(t), 'a project followed by a folder here shows the node\'s version and the local one together');
    check(/changed here/.test(t) && /notes\.txt/.test(t) && /idea\.txt/.test(t), 'the project page lists what changed in the local folder');
    check(await page.eval("[...document.querySelectorAll('.local-folder-win a')].some((a) => a.getAttribute('href').startsWith('#/folders/folder?dir='))"), 'and links to that folder\'s own screen');
    await page.eval('location.reload()'); // a dialog from the section before may still be open
    await page.waitFor("document.querySelector('.local-folder-win')", 'the local folder after reloading', 30000);
    await page.click('.chip-sync');
    await page.quiet();
    await page.shot('project-local-folder.png');
    await phoneFits(page, 'project with a local folder');

    // The project list says what follows what (from the last look, which the first visit starts).
    let seen = false;
    for (let i = 0; i < 12 && !seen; i++) {
      await page.go('#/');
      await page.reload('the project list again', '.project-list');
      seen = await page.waitFor("document.querySelector('.ls-follow')", 'the followed folder', 1500).catch(() => false);
    }
    check(seen && /night-drive-here/.test(await page.text('.project-list')), 'the project list shows which projects have a folder on this computer');

    // The folders screens are part of the node's own app: same top bar, no separate page.
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table')", 'the folders overview inside the node app', 30000);
    check(await page.eval("location.hash") === '#/sync/folders', 'on a node the folders list is the folders section of the sync page');
    check(await page.eval("[...document.querySelectorAll('.topbar nav a')].some((a) => a.textContent === 'projects') && location.pathname === '/'"), 'on a node, folders sits inside the same app and top bar as projects');
    check(/Night Drive/.test(await page.text('.sync-table')), 'the node\'s own folders page lists the followed project');
    check(await page.eval("!document.querySelector('.ls-syncing')"), 'no folder row says "syncing" while nothing moves');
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
    // What this computer is for is its own section, said first, with its folders' settings below.
    await page.go('#/sync/computer');
    await page.waitFor("document.querySelector('#hub-computer .hub-this-computer .ls-card')", 'the this computer section', 30000);
    t = await page.text('#hub-computer');
    check(/this computer is/.test(t) && /hosting a node/.test(t), 'the this computer section says first what the computer is for');
    check(/nodes this computer uses/.test(t) && /files only/.test(t) && !/the whole node/.test(t), 'the this computer section holds the folders\' settings, not the node pairings');
    check(!/hosting a node/.test(await page.text('#hub-nodes')), 'the nodes section is only about other nodes');

    // Accounts: who this computer is signed in as, and which projects it lists, chosen in one click.
    await page.go('#/sync/accounts');
    await page.settled();
    await page.waitFor("document.querySelector('#hub-accounts .accounts-win input[value=node]')", 'the accounts section', 30000);
    t = await page.text('#hub-accounts');
    check(/signed in as admin/.test(t) && /projects i bring in/.test(t) && /everything shared with me/.test(t), 'the accounts section names the sign-in and offers which projects to list');
    check(/separate from links between nodes/.test(t) && await page.eval("[...document.querySelectorAll('#hub-accounts .account-remote button')].some((b) => b.textContent === 'sign out')"), 'each sign-in says it is separate from links and can be signed out of');
    check(await page.eval("document.querySelectorAll('#hub-accounts .account-remote').length === 1"), 'a node is one sign-in row, not one per address');
    await page.eval("document.getElementById('hub-computer').scrollIntoView({ block: 'start' })");    await page.shot('sync-settings.png', { full: false });
    // Every request the click makes is noted, so a failure says how far it got.
    await page.eval(`(() => { const real = window.fetch; window.__scopeLog = []; window.__scopeReal = real;
      window.fetch = (u, o) => { const what = (o?.method || 'GET') + ' ' + String(u?.url ?? u); window.__scopeLog.push(what);
        return real(u, o).then((r) => { window.__scopeLog.push(r.status + ' ' + what); return r; }, (e) => { window.__scopeLog.push('failed ' + what); throw e; }); }; })()`);
    await page.eval("document.querySelector('#hub-accounts .accounts-win input[value=node]').click()");
    // (waitFor takes an expression, and a promise is always truthy: ask and wait for each answer instead.)
    const scopeIs = (s) => `fetch('/api/local/overview').then((r) => r.json()).then((o) => o.remotes[0]?.scope === '${s}')`;
    const until = (s) => page.waitFor(scopeIs(s), 'the choice kept').catch(() => false);
    await until('node');
    const kept = await page.eval("fetch('/api/local/overview').then((r) => r.json()).then((o) => JSON.stringify(o.remotes.map((r) => [r.server, r.scope])))");
    const asked = await page.eval("(window.__scopeLog || []).filter((l) => !/overview|activity/.test(l)).join(' ; ')");
    await page.eval('window.fetch = window.__scopeReal');
    check(/"node"\]/.test(kept), `choosing "everything shared with me" is kept (${kept}; requests: ${asked || 'none'}; error shown: ${await page.eval("[...document.querySelectorAll('#hub-accounts .error')].map((e) => e.textContent).join(' | ') || 'none'")})`);
    if (/"node"\]/.test(kept)) {
      await page.go('#/sync/accounts');
      await page.waitFor("document.querySelector('#hub-accounts .accounts-win input[value=projects]')", 'the accounts section again', 30000);
      await page.eval("document.querySelector('#hub-accounts .accounts-win input[value=projects]').click()");
      check(await until('projects'), 'and "projects i bring in" again');
    }

    // The same admin through `tailscale serve` (or any proxy) is on another device: that device
    // has no Stemma to sync with, and the node's own folders are not shown or reachable there.
    await page.send('Network.enable');
    await page.send('Network.setExtraHTTPHeaders', { headers: { 'Tailscale-User-Login': 'phone@example.com' } });
    try {
      await page.eval('location.hash = "#/p/Night%20Drive"; location.reload()');
      await page.waitFor("document.querySelector('.copies-slot') && document.body.innerText.includes('song.wav')", 'the project page from another device', 30000);
      await page.quiet(); // the checks below are that nothing about folders appears
      check(await page.eval("fetch('/api/instance').then((r) => r.json()).then((i) => i.kind === 'remote' && !i.local_folders)"), 'through a proxy the page knows it is remote');
      check(await page.eval("!document.querySelector('.local-folder-win')"), 'from another device the project page offers no local folder');
      check(await page.eval("fetch('/api/local/overview?peek=1').then((r) => r.status)") === 403, 'from another device the host\'s folders are refused by the server too');
      await page.go('#/sync/folders');
      await page.waitFor("document.querySelector('#hub-projects')", 'the sync page from another device', 30000);
      check(await page.eval("!document.querySelector('#hub-folders') && ![...document.querySelectorAll('.tabs a')].some((a) => a.textContent === 'folders')"), 'from another device the sync page has no folders section');
      // An admin there is an admin for reading only: the node's accounts, nodes and storage change at its computer.
      check(await page.eval("!document.querySelector('.admin-mode-btn') && ![...document.querySelectorAll('.topbar nav a')].some((a) => a.textContent === 'people')"), 'from another device there is no admin-mode button and no people link');
      await page.go('#/users');
      await page.becomes("location.hash === '#/'", 'from another device the people page sends you back to the projects');
      await page.go('#/sync/nodes');
      await page.waitFor("document.querySelector('.setup-elsewhere')", 'the setup screen from another device', 30000);
      check(await page.eval("!document.querySelector('.node-win, .peer-win, .join-form')"), 'from another device the setup screen offers no node linking');
      await page.go('#/settings/storage');
      await page.waitFor("document.querySelector('.storage-elsewhere')", 'storage from another device', 30000);
      check(await page.eval("!document.querySelector('.limit-form, .cache-win')"), 'from another device storage offers no limit or preview-cache controls');
      await page.go('#/folders/setup');
      await page.becomes("location.hash === '#/sync'", 'from another device the folders screens send you back to sync');
      await page.go('#/');
      await page.waitFor("document.querySelector('.project-list')", 'the project list from another device', 30000);
      await page.quiet(); // and here, that the folder marks never come
      check(await page.eval("!document.querySelector('.ls-follow')"), 'from another device the project list claims no folders "on this computer"');
    } finally {
      await page.send('Network.setExtraHTTPHeaders', { headers: {} });
      await page.reload('the app from this computer again');
    }
    await page.go('#/');
  }

}
