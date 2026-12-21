// First run: this computer becomes a node.
import { spawn } from 'node:child_process';
import { readFileSync, mkdirSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { check, sleep, folder, waitHttp, SETUP_PORT, BIN, tmp, procs } from './harness.mjs';
import { phoneFits } from './audit.mjs';

export async function firstrun(ctx) {
  const { page, aUrl } = ctx;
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
    await phoneFits(page, 'welcome');
    await page.click('a', 'set up a node here');
    await page.waitFor("document.querySelector('#s-path') && document.querySelector('#s-pass')", 'the node setup form');
    await phoneFits(page, 'set up a node');
    check(/where will the music live/.test(await page.text()) && /who are you/.test(await page.text()), 'setting up a node asks where the music lives and who the admin is');
    check(/anyone holding the drive can read/.test(await page.text('.setup-lock')), 'setting up a node says how to lock the drive with a password');
    check(await page.eval("!document.querySelector('.setup-previews')"), 'with ffmpeg found, setting up a node does not warn about previews');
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
    // Setting up ends on the last question: who can reach the new node.
    await page.waitFor("document.querySelector('#hub-reach .reach-win')", 'who can reach the new node', 30000);
    check(await page.eval("location.hash") === '#/sync/reach' && /only this computer/.test(await page.text('#hub-reach')), 'setting up a node ends by asking who can reach it');
    check(existsSync(join(drive, 'stemma', 'config.toml')), 'the store was created in a folder called stemma on the chosen drive');
    check(/sam/.test(await page.text('.topbar')), 'the page lands signed in as the admin who was just created');
    check((await (await fetch(`http://127.0.0.1:${SETUP_PORT}/api/instance`, { headers: { host: `localhost:${SETUP_PORT}` } })).json()).kind === 'host', 'the same address now serves the node');
    check(readFileSync(join(clientDir, 'config.toml'), 'utf8').includes('music-drive'), 'the new store is remembered for the next start');
    await page.send('Page.navigate', { url: `${aUrl}/#/` });
    await page.waitFor("document.querySelector('.topbar')", 'the first node again');
  }

}
