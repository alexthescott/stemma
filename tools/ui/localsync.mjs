// Local sync: a computer with no store follows a project, diverges, reconciles.
import { spawn } from 'node:child_process';
import { writeFileSync, readFileSync, mkdirSync, existsSync, rmSync, realpathSync, readdirSync, renameSync, statSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { check, sleep, cli, noise, folder, waitHttp, mod, PASSWORD, LOCAL_PORT, BIN, tmp, keep, procs } from './harness.mjs';
import { phoneFits } from './audit.mjs';
import { planApplying, planBusy } from './planbusy.mjs';

export async function localsync(ctx) {
  const { page, A, aUrl } = ctx;
  let t;
  // ---------- local sync: a computer with no store follows a project, diverges, reconciles ----------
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
    check(!/sign out/.test(await page.text('.topbar')), 'with no store there is nothing to sign in to');
    check(/connect to a node/.test(await page.text()), 'first run asks which node to connect to');
    await page.eval(`(() => { document.getElementById('c-url').value = ${JSON.stringify(aUrl)}; document.getElementById('c-user').value = 'admin'; document.getElementById('c-pass').value = ${JSON.stringify(PASSWORD)}; document.querySelector('.ls-form').requestSubmit(); })()`);
    await page.waitFor("document.querySelector('.ls-card')", 'this computer\'s settings after connecting');
    t = await page.text();
    check(/files only/.test(t) && /files and full history/.test(t) && /nodes this computer uses/.test(t), 'after connecting, set up shows what this computer keeps and which node it uses');
    check(!/the whole node/.test(t) && !/bring in selected/.test(t), 'set up no longer asks what to follow or lists projects to bring in');
    await page.shot('local-setup.png');
    await phoneFits(page, 'local setup');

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
    await phoneFits(page, 'local bring a project');
    await page.click('button', 'bring in Field Recordings');
    await page.waitFor("document.querySelector('.sync-table') && document.body.innerText.includes('in sync')", 'the followed folder in the overview', 30000);
    const frReal = realpathSync(frDir);
    check(readFileSync(join(frReal, 'notes.md'), 'utf8') === '# field recordings\n', 'bringing a project in downloads its files into the chosen folder');
    t = await page.text();
    check(/not following/.test(t) && /Night Drive/.test(t) && !/shared with you, not following[^]*Field Recordings/.test(t), 'projects not brought in stay listed as "not following"');
    await page.shot('local-overview.png');
    await phoneFits(page, 'local overview');

    // A project nothing was saved to yet: no error, the page says what bringing it in means.
    cli(A, ['project', 'create', 'Empty Song']);
    await page.go('#/folders/bring?project=Empty%20Song');
    await page.waitFor("document.querySelector('#bring-dir') && !/comparing/.test(document.querySelector('.ls-compare')?.textContent || 'comparing')", 'the bring-in page of an empty project');
    t = await page.text('.ls-compare');
    check(/nothing has been saved to this project yet/.test(t) && !/no versions yet/.test(t), `an empty project can be brought in, and the page says pushing makes the first version (${t.slice(0, 80)})`);
    check((process.platform === 'win32' ? /file explorer, right-click the folder ▸ copy as path/ : process.platform === 'darwin' ? /copy as pathname/ : /paste the folder’s whole path/).test(await page.text()),
      'the bring-in page says how to copy a folder\'s path on this system');
    // Nothing is above C:\, so on Windows each drive has a button of its own.
    await page.click('button', 'choose…');
    await page.waitFor("document.querySelector('.ls-modal .ls-dirs')", 'the folder picker');
    const drives = await page.eval(`[...document.querySelectorAll('.ls-modal button[aria-label^="drive "]')].map((b) => b.textContent)`);
    check(process.platform === 'win32' ? drives.includes('C:\\') : drives.length === 0, `the folder picker offers each drive on Windows, and none elsewhere (${drives.join(' ')})`);
    if (process.platform === 'win32') {
      await page.click('.ls-modal button', 'C:\\');
      await page.waitFor("document.querySelector('.ls-modal strong')?.textContent === 'C:\\\\'", 'the top of the drive');
      check(true, 'and its button opens the top of that drive');
    }
    await page.click('.ls-modal button', 'cancel');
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
    await phoneFits(page, 'interrupted sync');
    await page.click('.win button, button', 'resume');
    await page.waitFor("!document.body.innerText.includes('transfer interrupted') && document.querySelector('.page-head')", 'the folder page after resuming', 30000);
    check(!existsSync(cutOff) && readFileSync(join(frReal, 'pier.txt'), 'utf8') === 'more from the pier\n', 'resuming brings the rest in and clears the note');
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table') && document.body.innerText.includes('in sync')", 'the overview after resuming', 30000);

    // Playing a project this computer follows: from the folder when it holds the same bytes, from
    // the node (with a toast saying so) when it holds another version.
    {
      const fr = encodeURIComponent('Field Recordings');
      const audioSrc = `${mod('player.js')}.then((p) => p.audio.src)`;
      await page.go(`#/p/${fr}`);
      await page.waitFor("document.querySelector('.item[data-path=\"rain.flac\"] .where.is-here')", 'rain.flac marked as on this computer');
      check(await page.eval("!!document.querySelector('.item[data-path=\"pier.txt\"] .where.is-here')"), 'files the folder holds are marked as on this computer');
      await page.go(`#/p/${fr}?path=rain.flac`);
      await page.waitFor(`${audioSrc}.then((s) => s.includes('rain.flac'))`, 'rain.flac loaded into the player');
      check((await page.eval(audioSrc)).includes('/api/local/play?'), 'a file the synced folder holds plays from the folder, not the node');
      check(await page.eval("!document.querySelector('.play-toast')"), 'playing from the folder shows no toast');
      const kept = readFileSync(join(frReal, 'rain.flac'));
      writeFileSync(join(frReal, 'rain.flac'), noise(3_100_000, 24));
      await page.go(`#/p/${fr}`);
      await page.go(`#/p/${fr}?path=rain.flac`);
      await page.waitFor("document.querySelector('.play-toast')", 'the streaming-from-the-node toast');
      check(/different version[^]*streaming from the node/.test(await page.text('.play-toast')), 'a folder holding another version says the file streams from the node');
      check((await page.eval(audioSrc)).includes('/api/projects/'), 'another version in the folder plays the node\'s file');
      // An older version opened on purpose: a miss there is expected, so nothing is said.
      await page.eval("document.querySelector('.play-toast')?.remove()");
      const first = cli(A, ['log', 'Field Recordings']).match(/\b[0-9a-f]{64}\b/g).pop();
      await page.go(`#/p/${fr}`);
      await page.waitFor("document.querySelector('.item[data-path=\"rain.flac\"] .where.is-node')", 'rain.flac marked as only on the node');
      check(true, 'after a miss the file\'s mark is looked up again and says it is only on the node');
      await page.go(`#/p/${fr}?snap=${first}&path=rain.flac`);
      await page.waitFor(`${audioSrc}.then((s) => s.includes('rain.flac') && s.includes('${first}'))`, 'the older rain.flac loaded');
      await new Promise((r) => setTimeout(r, 300));
      check(await page.eval("!document.querySelector('.play-toast')"), 'an older version opened on purpose streams from the node without a toast');
      writeFileSync(join(frReal, 'rain.flac'), kept);
      await page.go('#/folders');
      await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim() === 'look now')", 'the look now button', 30000);
    }

    // The node saves new work; the folder changes too, one file on both sides.
    // It also moves pier.txt into a folder: the plan copies that from the folder, not the node.
    const fieldNode = folder('field2', { 'rain.flac': noise(3_100_000, 14), 'notes.md': '# field recordings\n', 'wind.wav': noise(500_000, 15), 'pier/pier.txt': 'more from the pier\n' });
    mkdirSync(join(fieldNode, 'Takes'));
    cli(A, ['snapshot', 'Field Recordings', '--dir', fieldNode, '-m', 'wind at the pier']);
    writeFileSync(join(frReal, 'rain.flac'), noise(3_100_000, 16));
    writeFileSync(join(frReal, 'idea.txt'), 'only here\n');
    await page.click('button', 'look now');
    await page.waitFor("document.querySelector('.ls-hot')", 'the diverged folder', 30000);
    check(/diverged/.test(await page.text('.sync-table')), 'a folder changed on both sides is marked diverged');
    check(await page.eval("!document.querySelector('.hub-safe') && /reconcile/.test(document.querySelector('.hub-needs-win')?.innerText || '')"), 'a diverged folder waits in "needs you" and is never offered as a safe move');
    check(await page.eval("getComputedStyle(document.querySelector('.hub-table .ls-diverged'), '::before').content.includes('\u25a0')"), 'the table marks a diverged folder with a glyph as well as a colour');

    // Reconcile: files that differ, with both versions playable side by side.
    await page.click('a', 'reconcile');
    await page.waitFor("document.querySelector('.ls-files')", 'the file list');
    check(await page.eval("document.querySelectorAll('.ls-opt').length === 4 && [...document.querySelectorAll('.ls-opt')].every((c) => { const r = c.getBoundingClientRect(); return [...c.querySelectorAll('.button')].every((b) => { const q = b.getBoundingClientRect(); return q.left >= r.left - 0.5 && q.right <= r.right + 0.5; }); })"), 'every choice\'s button stays inside its card');
    check(await page.eval("new Set([...document.querySelectorAll('.ls-opt p')].map((p) => Math.round(p.getBoundingClientRect().top))).size === 1"), 'the choices\' texts start level even when a title wraps');
    t = await page.text();
    check(/rain\.flac/.test(t) && /conflict/.test(t) && /wind\.wav/.test(t) && /idea\.txt/.test(t), 'the reconcile screen lists conflicts, the node\'s files and mine');
    await page.click('.ls-file', 'rain.flac');
    await page.waitFor("document.querySelectorAll('.ls-sides audio').length === 2", 'both versions as players');
    check(true, 'selecting a conflicting audio file shows this folder\'s and the node\'s versions side by side');
    check(await page.eval("document.querySelectorAll('.ls-sides .mini-player').length === 2 && !document.querySelector('.ls-sides audio[controls]')"), 'they play in the app\'s own small player, not the browser\'s controls');
    await page.shot('local-reconcile.png');
    await phoneFits(page, 'local reconcile');
    check(readFileSync(join(frReal, 'idea.txt'), 'utf8') === 'only here\n' && !existsSync(join(frReal, 'wind.wav')), 'looking changed nothing in the folder');

    // Opened while another sync of the folder runs: calm, with its progress, then the fresh plan.
    await planBusy(ctx, frReal);
    await page.eval('history.back()');
    await page.waitFor("document.querySelector('.ls-files')", 'the reconcile screen again');

    // The plan: a conflict needs a choice before it can be applied.
    await page.click('a', 'review plan');
    await page.waitFor("document.querySelector('.ls-conflict')", 'the plan with its conflict');
    check(await page.eval("[...document.querySelectorAll('button')].some((b) => /choose for 1 file first/.test(b.textContent) && b.disabled)"), 'apply stays disabled until every conflict has a choice');
    await page.click('.ls-conflict button', 'keep both');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => /apply this plan/.test(b.textContent) && !b.disabled)", 'apply enabled');
    t = await page.text();
    check(/will be added/.test(t) && /wind\.wav/.test(t), 'the plan lists the node\'s new file as an addition');
    check(/will be added[^]*Takes\//.test(t) && await page.eval("(() => { const w = [...document.querySelectorAll('.win')].find((x) => /will be added/.test(x.innerText)); return parseInt(document.querySelector('.ls-stat strong').textContent, 10) === w.querySelectorAll('li').length; })()"), 'the plan counts and lists the node\'s new empty folder as an addition');
    check(/will be moved within the folder/.test(t) && /pier\.txt → pier\/pier\.txt/.test(t) && !/will be deleted/.test(t), 'a file the node moved is shown as a move, not as a deletion');
    check(/\d.* to download\. 1 file the folder already has is copied from where it is/.test(t), `the plan says how much it downloads and what it copies instead (${t.match(/[^\n]*to download[^\n]*/)?.[0]})`);
    await page.shot('local-plan.png');
    await phoneFits(page, 'local plan');
    await planApplying(ctx, frReal);
    await page.waitFor("document.body.innerText.includes('review and push')", 'the plan applied', 30000);
    check(statSync(join(frReal, 'Takes'), { throwIfNoEntry: false })?.isDirectory() === true, 'applying makes the empty folder the plan listed');
    check(existsSync(join(frReal, 'wind.wav')) && readFileSync(join(frReal, 'idea.txt'), 'utf8') === 'only here\n', 'applying brings in the node\'s file and keeps mine');
    check(readFileSync(join(frReal, 'pier/pier.txt'), 'utf8') === 'more from the pier\n' && !existsSync(join(frReal, 'pier.txt')), 'the moved file is at its new name and gone from the old one');
    check(readdirSync(frReal).some((n) => /^rain \(.+\)\.flac$/.test(n)), 'keep both saves the node\'s version beside mine, named for its author');

    // The plan page opened again once applied (reload, back button): calm, not an error.
    await page.go('#/folders');
    await page.go(`#/folders/plan?dir=${encodeURIComponent(frReal)}`);
    await page.waitFor("document.querySelector('.ls-noplan') || /something went wrong/i.test(document.body.innerText)", 'the plan page after applying');
    t = await page.text();
    check(!/something went wrong/i.test(t) && /nothing to bring in/.test(t), 'the plan page after the changes are in says there is nothing to bring in, not an error');

    // The folder has changes of its own now: pushing them is offered as one safe move, shown as a
    // plan first. Cancelling the plan changes nothing.
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.hub-safe')", 'the safe moves bar', 30000);
    check(/1 folder to push/.test(await page.text('.hub-safe')), 'a folder with changes of its own is offered as a safe move');
    await page.click('.hub-safe button', 'review the plan');
    await page.waitFor("document.querySelector('.hub-plan-slot .win')", 'the plan');
    check(/push \d+ files? of Field Recordings/.test(await page.text('.hub-plan-slot')), 'the plan says what each move would do');
    await page.shot('sync-safe-moves.png', { full: false });
    await phoneFits(page, 'safe moves plan');
    await page.click('.hub-plan-slot button', 'cancel, change nothing');
    check(await page.eval("document.querySelector('.hub-plan-slot').children.length === 0"), 'cancelling the plan closes it');

    // Pushing is a separate, explicit step.
    check(!/Field Recordings/.test(cli(A, ['log', 'Field Recordings']).split('\n').filter((l) => /idea/.test(l)).join('')), 'nothing was pushed by applying');
    await page.go(`#/folders/folder?dir=${encodeURIComponent(frReal)}`);
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => /^push [0-9]+ files?$/.test(b.textContent.trim()))", 'the push button');
    await page.click('button', 'push');
    await page.waitFor("document.body.innerText.includes('in sync')", 'in sync after pushing', 30000);
    check(/idea\.txt/.test(cli(A, ['checkout', 'Field Recordings', 'main', '--to', join(tmp, 'check-fr')]) + readFileSync(join(tmp, 'check-fr', 'idea.txt'), 'utf8') ? 'idea.txt' : ''), 'after the push the node has the merged folder');
    check(await page.eval("document.documentElement.scrollWidth <= innerWidth"), 'no horizontal scroll on the sync screens');

    // Running a plan moves exactly what it listed.
    writeFileSync(join(frReal, 'bonus.txt'), 'one more\n');
    await page.go('#/folders');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim() === 'look now')", 'the look now button', 30000);
    await page.click('button', 'look now');
    await page.waitFor("document.querySelector('.hub-safe')", 'the safe moves bar after a change', 30000);
    await page.click('.hub-safe button', 'review the plan');
    await page.waitFor("[...document.querySelectorAll('.hub-plan-slot button')].some((b) => /^do 1 move$/.test(b.textContent.trim()))", 'the plan to run');
    await page.click('.hub-plan-slot button', 'do 1 move');
    await page.waitFor("/1 move done/.test(document.querySelector('.hub-plan-slot')?.innerText || '')", 'the plan run', 30000);
    cli(A, ['checkout', 'Field Recordings', 'main', '--to', join(tmp, 'check-fr2')]);
    check(readFileSync(join(tmp, 'check-fr2', 'bonus.txt'), 'utf8') === 'one more\n', 'running the plan pushed the folder to the node');

    // The same screens, on a phone.
    await page.size(390, 844, true);
    await page.go('#/folders');
    await page.waitFor("document.querySelector('.sync-table')", 'overview on a phone');
    check((await page.overflow())[0] <= 1, 'the overview fits a phone without sideways scrolling');
    await page.size(1280, 900);

    // A moved folder is found again through the picker; a deleted one can be removed.
    const movedDir = join(dirname(frReal), 'SCOTTY_MUSIC_moved');
    renameSync(frReal, movedDir);
    await page.go('#/folders');
    // The sync page swaps in once all of its sections have loaded.
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim() === 'look now')", 'the look now button', 30000);
    await page.click('button', 'look now');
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
    // The sync page swaps in once all of its sections have loaded.
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim() === 'look now')", 'the look now button', 30000);
    await page.click('button', 'look now');
    await page.waitFor("document.body.innerText.includes('folder not found')", 'the deleted folder reported missing', 30000);
    await page.click('a', 'locate or remove');
    await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.includes('stop following'))", 'the stop following button');
    await page.click('button', 'stop following');
    await page.click('.ls-confirm button', 'yes');
    await page.waitFor("document.body.innerText.includes('no folders yet')", 'the sync removed', 30000);
    check(/Field Recordings/.test(await page.text()), 'after removing the sync the project is offered again as "not following"');

    // Setup opened first, before any folder screen: a choice there is drawn at once.
    const kept = "document.querySelector('.hub-this-computer .ls-card.sel input[name=mode]')?.value";
    await page.go('#/sync/computer');
    await page.waitFor(`${kept} === 'folder'`, 'the setup page');
    await page.eval('window.__old = true');
    await page.send('Page.reload');
    await page.waitFor('!window.__old', 'the setup page opened first');
    await page.waitFor(`${kept} === 'folder'`, 'what this computer keeps');
    await page.click('.hub-this-computer input[name=mode][value=node]');
    await page.waitFor(`${kept} === 'node'`, 'the setup page drawn again with the new choice', 8000);
    check(true, 'choosing what this computer keeps redraws the setup page');
    await page.click('.hub-this-computer input[name=mode][value=folder]');
    await page.waitFor(`${kept} === 'folder'`, 'the first choice again', 8000);

    // The server answers nobody without the token.
    const noCookie = await fetch(`http://127.0.0.1:${LOCAL_PORT}/api/local/overview`);
    check(noCookie.status === 401, 'without the access token the local server refuses everything');
  }

  // Back to the node's own pages (still signed in there) for the rest of the run.
  await page.send('Page.navigate', { url: `${aUrl}/#/nodes` });
  await page.waitFor("document.querySelector('.topbar')", 'the node page again');

}
