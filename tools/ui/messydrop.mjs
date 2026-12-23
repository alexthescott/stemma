// Drag-and-drop by someone who hosts no node: a member of the mini using only a browser. Files land
// on pages that take no uploads, a second drop lands while the first upload is open, and odd paths
// reach the upload API. Each of these once opened the file in place of the app, stacked a second
// upload dialog, or let a path through that the folder sync refuses.
import { CDP_PORT, Page, check, cli, sleep, tmp } from './harness.mjs';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const MEMBER = 'dropper', MEMBER_PW = 'a member of the mini';

/** A page in a browser context of its own (its own cookies), signed in as the member. */
export async function memberPage(aUrl, invite, password = MEMBER_PW) {
  const v = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/version`)).json();
  const bws = new WebSocket(v.webSocketDebuggerUrl);
  await new Promise((r, j) => { bws.onopen = r; bws.onerror = j; });
  const browser = new Page(bws);
  const { browserContextId } = await browser.send('Target.createBrowserContext');
  const { targetId } = await browser.send('Target.createTarget', { url: 'about:blank', browserContextId });
  const ws = new WebSocket(`ws://127.0.0.1:${CDP_PORT}/devtools/page/${targetId}`);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
  const page = new Page(ws);
  await page.track();
  await page.send('Page.enable'); await page.send('Runtime.enable');
  await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await page.restore();
  await page.send('Page.navigate', { url: `${aUrl}/` });
  await page.waitFor('document.readyState === "complete"', 'the mini to load');
  const token = invite.split('/#/invite/')[1];
  const status = await page.eval(`fetch('/api/invites/${token}', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: ${JSON.stringify(password)} }) }).then((r) => r.status)`);
  check(status === 200, `the member takes the invite (${status})`);
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.waitFor("document.querySelector('.topbar')", 'the member is signed in');
  const close = async () => { try { await browser.send('Target.closeTarget', { targetId }); await browser.send('Target.disposeBrowserContext', { browserContextId }); } catch { /* gone */ } bws.close(); };
  return { page, close };
}

/** A real (trusted) drag of `file` from the desktop onto the middle of the page. */
async function realDrop(page, file) {
  const at = { x: 400, y: 300 };
  const data = { items: [], files: [file], dragOperationsMask: 1 };
  for (const type of ['dragEnter', 'dragOver', 'drop']) await page.send('Input.dispatchDragEvent', { type, ...at, data });
}

const stillTheApp = (page) => page.eval("!!document.querySelector('.topbar') && location.protocol.startsWith('http')");

export async function messydrop(ctx) {
  const { A, aUrl } = ctx;
  console.log('Messy drag-and-drop walk (a member with no node of their own)');
  const out = cli(A, ['user', 'add', MEMBER, '--base-url', aUrl]);
  const invite = out.match(/(http\S+#\/invite\/\S+)/)[1];
  cli(A, ['project', 'share', 'Night Drive', MEMBER, '--access', 'viewer']);
  cli(A, ['project', 'share', 'Field Recordings', MEMBER, '--access', 'editor']);
  const dropped = join(tmp, 'dropped'); mkdirSync(dropped, { recursive: true });
  const song = join(dropped, 'take 3.wav'); writeFileSync(song, Buffer.alloc(4096, 7));

  const { page, close } = await memberPage(aUrl, invite);
  try {
    // A file dropped where nothing takes uploads. Unless the page takes the drag, Chrome opens the
    // file in the tab and the app is gone (headless Chrome doesn't, so the check is whether the page
    // took it).
    const claimed = `(() => { const dt = new DataTransfer(); dt.items.add(new File(['x'], 'take 3.wav')); const over = new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: dt }); document.querySelector('main').dispatchEvent(over); const drop = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }); document.querySelector('main').dispatchEvent(drop); return [over.defaultPrevented, drop.defaultPrevented, dt.dropEffect]; })()`;
    for (const [where, hash] of [['a project the member only views', `#/p/${encodeURIComponent('Night Drive')}`], ['the settings', '#/settings'], ['a file the member only views', `#/p/${encodeURIComponent('Night Drive')}?path=song.wav`]]) {
      await page.go(hash); await page.settled();
      const [over, drop] = await page.eval(claimed);
      check(over && drop, `a file dropped on ${where} is caught, not opened by the browser in place of the app (dragover ${over}, drop ${drop})`);
      await realDrop(page, song);
      await sleep(900); // the check is that nothing opens
      check(await stillTheApp(page) && !(await page.eval("!!document.querySelector('dialog[open]')")), `nothing opens for a drop on ${where}`);
    }

    // The member can edit Field Recordings: a drop opens one dialog, and a second drop on its
    // backdrop while it is open stacks no second upload on top.
    await page.go(`#/p/${encodeURIComponent('Field Recordings')}`); await page.settled();
    await realDrop(page, song);
    await page.waitFor("document.querySelector('dialog[open] h2')?.textContent === 'upload a new version'", 'the upload dialog for this project');
    const second = join(dropped, 'take 4.wav'); writeFileSync(second, Buffer.alloc(2048, 9));
    for (const type of ['dragEnter', 'dragOver', 'drop']) await page.send('Input.dispatchDragEvent', { type, x: 4, y: 4, data: { items: [], files: [second], dragOperationsMask: 1 } });
    await sleep(900); // the check is that nothing more opens
    const open = await page.eval("document.querySelectorAll('dialog[open]').length");
    check(open === 1, `a second drop beside the open upload dialog opens no second one (${open} open)`);
    await page.eval("document.querySelectorAll('dialog[open]').forEach((d) => d.close())");
    await page.waitFor("!document.querySelector('dialog[open]')", 'the upload dialog closed');

    // Paths straight to the upload API, as a careless client or a hand-made request would send them.
    const csrf = await page.eval("fetch('/api/me').then((r) => r.json()).then((j) => j.csrf)");
    const api = (method, path, body) => page.eval(`fetch(${JSON.stringify(path)}, { method: ${JSON.stringify(method)}, headers: { 'content-type': ${JSON.stringify(typeof body === 'string' ? 'application/octet-stream' : 'application/json')}, 'x-csrf-token': ${JSON.stringify(csrf)} }, body: ${typeof body === 'string' ? JSON.stringify(body) : JSON.stringify(JSON.stringify(body ?? {}))} }).then(async (r) => [r.status, await r.text()])`);
    const [cs, cb] = await api('POST', `/api/projects/${encodeURIComponent('Field Recordings')}/uploads`, { line: MEMBER, create_from: 'main' });
    check(cs === 200, `the member opens an upload on a line of their own (${cs} ${cb.slice(0, 80)})`);
    const id = JSON.parse(cb).id;
    for (const bad of ['../escape.txt', 'a/../../escape.txt', '/abs.txt', '', '.', 'a//b.txt', 'x\u0000y.txt', 'CON.wav', 'trailing.', 'a\\b.txt']) {
      const [st] = await api('PUT', `/api/uploads/${id}/file?path=${encodeURIComponent(bad)}`, 'x');
      check(st >= 400 && st < 500, `the upload refuses the path ${JSON.stringify(bad)} (${st})`);
    }
    // A synced folder dropped whole carries `.stemma-trash`, the copies its syncs set aside.
    const [ts, tb] = await api('PUT', `/api/uploads/${id}/file?path=${encodeURIComponent('.stemma-trash/20261201/song.wav')}`, 'x');
    check(ts === 200 && JSON.parse(tb).skipped === true, `a synced folder's .stemma-trash is left out of a web upload (${ts} ${tb.slice(0, 60)})`);
    await api('DELETE', `/api/uploads/${id}`);
  } finally {
    await close();
    cli(A, ['user', 'remove', MEMBER]);
  }
}
