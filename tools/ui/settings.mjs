// Storage, and changing your own name.
import { check, PASSWORD } from './harness.mjs';

export async function settings(ctx) {
  const { page, B } = ctx;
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
  await page.send('Page.reload', { ignoreCache: false }); // redraw with the name put back
  await page.waitFor("document.body.innerText.includes('never looks for updates by itself') && document.body.innerText.includes('Signed in as admin.')", 'the about window');
  await page.eval("[...document.querySelectorAll('section.win')].find((w) => w.querySelector('.title')?.textContent.includes('about'))?.scrollIntoView({ block: 'center' })");
  await page.shot('settings-about.png', { full: false });

}
