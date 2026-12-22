// The screens and dialogs the layout sweep does not open, at every phone width, with the names people
// really use: long ones. Same rules as the sweep (audit.mjs): nothing leaves the screen or its frame.
import { PASSWORD, PHONES, check, cli, folder, fullHistory, mod, noise, sleep } from './harness.mjs';
import { phoneFits } from './audit.mjs';
import { memberPage } from './messydrop.mjs';

const LONG = 'the-long-way-home-(live-at-the-old-fire-station)-remix-sessions-2026';
const SONG = 'final-final-master-v12-with-the-louder-vocal-and-the-new-bridge-REAL-FINAL.wav';
const FOLDER = 'everything-from-the-winter-tour-that-still-needs-mixing';
const P = `#/p/${encodeURIComponent(LONG)}`;

export async function phone(ctx) {
  const { page, A, aUrl } = ctx;
  console.log('Every other screen and dialog on a phone');
  const start = await page.eval('location.hash');
  const files = (notes, more = {}) => folder(`phone-${notes}`, { [SONG]: noise(900_000, 21), 'notes.txt': `${notes}\n`, 'cover/art.png': noise(2000, 22), 'stems/drums and percussion, printed/kick.txt': 'kick\n', ...more });
  cli(A, ['project', 'create', LONG]);
  cli(A, ['snapshot', LONG, '--dir', files('base'), '-m', 'the first rough mix, before anyone had slept']);
  cli(A, ['fork', LONG, '--from', 'main', '--line', 'take-2-with-the-new-drum-bus-and-parallel-compression']);
  cli(A, ['snapshot', LONG, '--dir', files('main'), '-m', 'main edit']);
  cli(A, ['snapshot', LONG, '--dir', files('take', { 'new.txt': 'x\n' }), '--line', 'take-2-with-the-new-drum-bus-and-parallel-compression', '-m', 'take edit']);
  const invite = cli(A, ['user', 'add', 'a-collaborator-with-a-long-name', '--base-url', aUrl]).match(/(http\S+#\/invite\/\S+)/)[1];
  cli(A, ['project', 'share', LONG, 'a-collaborator-with-a-long-name', '--access', 'viewer']);

  const fits = (label) => phoneFits(page, label);
  const goto = async (hash, ready, what) => { await page.go(hash); await page.settled(); await page.waitFor(`document.querySelector(${JSON.stringify(ready)})`, what); await sleep(300); };
  /** Opens a dialog, checks it, closes it. */
  const dialog = async (label, open, ready = 'dialog[open]') => {
    await open();
    await page.waitFor(`document.querySelector(${JSON.stringify(ready)})`, label);
    await sleep(400);
    await fits(label);
    await page.eval("document.querySelectorAll('dialog[open]').forEach((d) => d.close())");
    await sleep(100);
  };
  /** A menu closes when the window changes size, so it is opened again at each one. */
  const menu = async (label, open) => {
    for (const size of PHONES) {
      await page.device(size); await sleep(200);
      await page.eval(open);
      await page.waitFor("document.querySelector('.ctx-menu')", label);
      await phoneFits(page, label, [size]);
    }
  };
  const call = (file, expr) => () => page.eval(`${mod(file)}.then((m) => { void ${expr}; })`);
  const q = JSON.stringify(LONG);

  // ---- the project list, its folders and its menus ----
  await goto('#/', '.project-card', 'the project list');
  await dialog('new folder dialog', () => page.click('button', 'new folder'));
  const made = await page.eval(`(async () => { const csrf = (await fetch('/api/me').then((r) => r.json())).csrf; const r = await fetch('/api/project-folders', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify({ name: ${JSON.stringify(FOLDER)} }) }); return [r.status, await r.json()]; })()`);
  check(made[0] === 200, `a folder with a long name is made (${made[0]})`);
  await goto('#/sync', '.win', 'sync'); await goto('#/', '.folder-tile', 'the list with a folder');
  await page.click('button', 'add project');
  await fits('project list with add project open');
  await menu('project card menu', "document.querySelector('.card-move').click()");
  await goto(`#/?folder=${made[1].id}`, '.folder-head', 'the open folder');
  await fits('inside a project folder');
  await dialog('delete folder dialog', () => page.click('.folder-head button', 'delete folder'));

  // ---- a project: drawers, history, viewer, dialogs ----
  await goto(P, '.desktop .item', 'the long-named project');
  await fits('long-named project');
  for (const chip of await page.eval("[...document.querySelectorAll('.ph-chips [aria-controls]')].map((c) => c.getAttribute('aria-controls'))")) {
    await page.eval(`document.querySelector('.ph-chips [aria-controls=${JSON.stringify(chip)}]').click()`);
    await fits(`project header ${chip.replace('ph-drawer-', '')} drawer`);
  }
  await goto(P + '?again', '.desktop .item', 'the project again');
  await dialog('new version upload dialog', call('upload.js', `m.openUploadDialog({ project: ${q}, onDone() {}, items: [] })`));
  await dialog('new project upload dialog', call('upload.js', 'm.openUploadDialog({ onDone() {}, items: [] })'));
  await dialog('share dialog', call('share.js', `m.openShareDialog(${q}, 'admin')`));
  await page.eval(`(async () => { const csrf = (await fetch('/api/me').then((r) => r.json())).csrf; const go = (p, b) => fetch('/api/projects/' + encodeURIComponent(${q}) + p, { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify(b) }); await go('/shares/enable', { on: true }); await go('/shares', { password: 'listen closely', days: 3, allow_download: true, path: ${JSON.stringify(SONG)} }); })()`);
  await dialog('public links dialog', call('sharelinks.js', `m.openPublicLinks(${q})`));
  await dialog('delete project dialog', call('projectdialogs.js', `m.deleteDialog(${q})`));
  await dialog('remove file dialog', call('remove.js', `m.openRemoveDialog({ project: ${q}, line: 'main', path: ${JSON.stringify(SONG)}, isDir: false, canErase: true, onDone() {} })`));
  await dialog('text editor', call('texteditor.js', "m.openTextEditor({ path: 'a-long-name-for-a-plain-text-file-of-session-notes.md', size: 40, load: async () => '# notes', onKeep() {} })"));
  await dialog('move files dialog', call('movepicker.js', `m.pickFolder({ allDirs: () => ['stems', 'stems/drums and percussion, printed'] }, [${JSON.stringify(SONG)}], () => {})`));
  await dialog('push dialog', call('push.js', `m.openPushDialog({ project: ${q}, onDone() {} })`));
  const take = 'take-2-with-the-new-drum-bus-and-parallel-compression';
  await call('merge.js', `m.openMergeDialog({ project: ${q}, into: 'main', lines: ['main', ${JSON.stringify(take)}], from: ${JSON.stringify(take)} })`)();
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-cols')", 'the merge preview');
  await fits('merge preview');
  await dialog('merge decisions', () => page.click('dialog.merge-flow button', 'review the'), 'dialog.merge-flow .merge-decide');
  await dialog('delete line dialog', call('lines.js', `m.openDeleteLineDialog({ project: ${q}, line: { name: ${JSON.stringify(take)}, only_here: 1 }, onDone() {} })`));
  const rightClick = `(() => { const el = document.querySelector('.desktop .item[data-path=${JSON.stringify(SONG)}]'); const r = el.getBoundingClientRect(); el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: r.left + 9, clientY: r.top + 9 })); })()`;
  await menu('file menu', rightClick);
  await page.eval(rightClick);
  await dialog('file info dialog', () => page.click('.ctx-menu .ctx-item', 'get info'), 'dialog.info-dialog[open]');
  await goto(`${P}?path=${encodeURIComponent(SONG)}`, '.viewer', 'the long-named song');
  await fits('long-named song');
  await goto(P + '?line=' + encodeURIComponent(take), '.desktop .item', 'the other line');
  await fullHistory(page); await sleep(300);
  await fits('history of a long-named line');

  // ---- people, sync setup, account dialogs ----
  await goto('#/users', '.user-list', 'people');
  await fits('people');
  for (const s of ['setup', 'computer', 'reach', 'accounts']) { await goto(`#/sync/${s}`, '.win', `sync ${s}`); await fits(`sync ${s}`); }
  await goto('#/settings', '.win', 'settings');
  await dialog('change password dialog', call('accounts.js', 'm.passwordDialog()'));
  await dialog('change name dialog', call('accounts.js', "m.nameDialog('admin')"));
  await dialog('passkeys dialog', call('accounts.js', 'm.passkeysDialog()'));
  await dialog('devices dialog', call('accounts.js', 'm.devicesDialog()'));

  // ---- what someone without an account sees ----
  const visitor = await memberPage(aUrl, invite, PASSWORD);
  try {
    await visitor.page.go('#/'); await visitor.page.settled();
    await phoneFits(visitor.page, 'project list as a member');
    await visitor.page.go(P); await visitor.page.settled(); await sleep(300);
    await phoneFits(visitor.page, 'project as a viewer');
    await visitor.page.send('Network.clearBrowserCookies');
    await visitor.page.eval("location.hash = '#/login'; location.reload()"); await sleep(600);
    await visitor.page.waitFor("document.querySelector('input[name=name]')", 'the sign-in page');
    await phoneFits(visitor.page, 'sign in');
    const fresh = cli(A, ['user', 'add', 'another-friend', '--base-url', aUrl]).match(/#\/invite\/\S+/)[0];
    await visitor.page.go(fresh); await visitor.page.waitFor("document.querySelector('input[type=password]')", 'the invite page'); await sleep(200);
    await phoneFits(visitor.page, 'invite');
  } finally { await visitor.close(); }

  await page.eval(`(async () => { const csrf = (await fetch('/api/me').then((r) => r.json())).csrf; await fetch('/api/project-folders/${made[1].id}', { method: 'DELETE', headers: { 'x-csrf-token': csrf } }); })()`);
  await page.go(start); await page.settled();
}
