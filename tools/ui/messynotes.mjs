// Comments, file names and public links as a careless or unlucky person leaves them: a comment
// pasted as one long word, a file name longer than a phone is wide, a link's days typed by hand.
import { check, cli, folder, sleep } from './harness.mjs';
import { memberPage } from './messydrop.mjs';

/** 40 s of 8 kHz 8-bit silence, named .mp3 so the node keeps the original (browsers sniff the bytes). */
function silence(seconds) {
  const n = 8000 * seconds, b = Buffer.alloc(44 + n, 128);
  b.write('RIFF', 0); b.writeUInt32LE(36 + n, 4); b.write('WAVEfmt ', 8); b.writeUInt32LE(16, 16);
  b.writeUInt16LE(1, 20); b.writeUInt16LE(1, 22); b.writeUInt32LE(8000, 24); b.writeUInt32LE(8000, 28);
  b.writeUInt16LE(1, 32); b.writeUInt16LE(8, 34); b.write('data', 36); b.writeUInt32LE(n, 40);
  return b;
}

const overflow = (page) => page.eval(`(() => { const over = document.documentElement.scrollWidth - innerWidth; const who = over > 0 ? [...document.querySelectorAll('body *')].filter((e) => e.getBoundingClientRect().right > innerWidth + 1).slice(0, 3).map((e) => e.tagName.toLowerCase() + '.' + e.className).join(', ') : ''; return [over, who]; })()`);

export async function messynotes(ctx) {
  const { page, A, aUrl } = ctx;
  console.log('Messy comments, names and links');
  const start = await page.eval('location.hash');
  const project = 'Messy Notes';
  const longName = 'final-final-master-v12-with-the-louder-vocal-and-the-new-bridge-REAL-FINAL-use-this-one.mp3';
  cli(A, ['project', 'create', project]);
  cli(A, ['snapshot', project, '--dir', folder('messy-notes', { 'take.mp3': silence(40), [longName]: silence(5) }), '-m', 'takes']);
  await page.go('#/'); await page.settled();
  const csrf = await page.eval("fetch('/api/me').then((r) => r.json()).then((j) => j.csrf)");
  const post = (path, body) => page.eval(`fetch(${JSON.stringify(path)}, { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': ${JSON.stringify(csrf)} }, body: ${JSON.stringify(JSON.stringify(body))} }).then(async (r) => [r.status, await r.text()])`);
  const P = `/api/projects/${encodeURIComponent(project)}`;
  const tree = JSON.parse(await page.eval(`fetch(${JSON.stringify(P + '/tree')}).then((r) => r.text())`));
  const hash = Object.fromEntries(tree.entries.map((e) => [e.path, e.file_hash]));

  // Comments pasted as one long word (a link, a row of emoji), and one that flips the text direction.
  for (const text of ['https://example.com/' + 'a-very-long-reference-mix-link-'.repeat(12), '\u{1F3B8}'.repeat(300), '\u202Eevery word after this runs backwards', 'x'.repeat(2000)]) {
    const [st] = await post(`${P}/filemeta/notes`, { hash: hash['take.mp3'], text, at_ms: 1000 });
    check(st === 200, `a messy comment is saved (${st})`);
  }
  for (const dev of ['phone', 'desktop']) {
    await page.device(dev);
    for (const path of ['take.mp3', longName]) {
      await page.go(`#/p/${encodeURIComponent(project)}?path=${encodeURIComponent(path)}`); await page.settled();
      await sleep(600);
      const [over, who] = await overflow(page);
      check(over <= 0, `${path === longName ? 'a long file name' : 'long comments'} stay inside the screen at ${dev} size (${over}px past the edge: ${who})`);
    }
    await page.go(`#/p/${encodeURIComponent(project)}`); await page.settled();
    await sleep(400);
    const [over, who] = await overflow(page);
    check(over <= 0, `the file list with a long name stays inside the screen at ${dev} size (${over}px past the edge: ${who})`);
  }
  await page.restore();

  // A public link to the long-named file, opened by a visitor on a phone.
  await post(`${P}/shares/enable`, { on: true });
  const [ls, lb] = await post(`${P}/shares`, { password: 'listen closely', days: 3, allow_download: true, path: longName });
  check(ls === 200, `a link to the long-named file is made (${ls})`);
  const url = JSON.parse(lb).url;
  await page.device('phone');
  await page.send('Page.navigate', { url: `${aUrl}${url}` });
  await page.waitFor("document.querySelector('input[type=password]')", 'the link page');
  await page.eval("(() => { document.querySelector('input[type=password]').value = 'listen closely'; document.querySelector('form').requestSubmit(); })()");
  await page.waitFor("document.querySelector('.share-list')", 'the shared file');
  await sleep(500);
  const [lo, lwho] = await overflow(page);
  check(lo <= 0, `the visitor's page keeps a long file name inside a phone screen (${lo}px past the edge: ${lwho})`);
  // The owner erases the file from history. Its link ends (the old bytes wait for gc, but no link
  // reaches them), and the visitor's page says so.
  const [ps] = await post(`${P}/purge`, { paths: [longName], confirm: project });
  check(ps === 200, `the long-named file is purged (${ps})`);
  await page.send('Page.reload', {});
  await page.waitFor("document.querySelector('input[type=password]')", 'the link page again');
  await page.eval("(() => { document.querySelector('input[type=password]').value = 'listen closely'; document.querySelector('form').requestSubmit(); })()");
  await page.waitFor("/ended/.test(document.body.innerText)", 'the page to say the link has ended');
  check(!(await page.eval("!!document.querySelector('.share-list audio')")), 'a link to a purged file plays nothing and says it has ended');
  await page.restore();
  // The link page replaced the document; nodegone expects the page it was handed, with
  // `window.__realFetch` (as messyuser leaves it).
  await page.send('Page.navigate', { url: `${aUrl}/${start}` });
  await page.waitFor("document.querySelector('.topbar')", 'the app again');
  await page.eval('window.__realFetch = window.fetch');
  await page.settled();

  // A member is looking at the project when the owner takes their access away, and then at a
  // track when they are signed out everywhere.
  const out = cli(A, ['user', 'add', 'leaving', '--base-url', aUrl]);
  cli(A, ['project', 'share', project, 'leaving', '--access', 'editor']);
  const m = await memberPage(aUrl, out.match(/(http\S+#\/invite\/\S+)/)[1], 'a member on the way out');
  try {
    await m.page.go(`#/p/${encodeURIComponent(project)}`); await m.page.settled();
    cli(A, ['project', 'unshare', project, 'leaving']);
    await m.page.go(`#/p/${encodeURIComponent(project)}?path=take.mp3`); await sleep(1500);
    check(await m.page.eval("!!document.querySelector('.topbar')") && /not found/.test(await m.page.text()), 'a track in a project the member just lost says not found, inside the app');
    await m.page.go('#/'); await sleep(1200);
    check(!(await m.page.text()).includes(project), 'the project is gone from their list');
    cli(A, ['project', 'share', project, 'leaving', '--access', 'viewer']);
    await m.page.go(`#/p/${encodeURIComponent(project)}?path=take.mp3`); await m.page.settled();
    cli(A, ['user', 'remove', 'leaving']);
    await m.page.go(`#/p/${encodeURIComponent(project)}`); await sleep(1500);
    check(await m.page.eval("location.hash") === '#/login', 'a removed account lands on the sign-in page');
  } finally { await m.close(); }
}
