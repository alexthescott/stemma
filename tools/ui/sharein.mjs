// Files shared from the OS share sheet reach the service worker as a POST and wait for a project.
import { check } from './harness.mjs';

export async function sharein(ctx) {
  const { page, aUrl } = ctx;
  console.log('Share into Stemma');
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("navigator.serviceWorker && navigator.serviceWorker.controller", 'the service worker to take control', 20000);
  await page.waitFor("document.querySelector('.topbar')", 'the app');
  check(await page.eval("fetch('/site.webmanifest').then((r) => r.json()).then((m) => m.share_target?.action === '/share-in' && m.share_target.method === 'POST')"), 'the web app manifest names a share target');
  const sent = await page.eval(`(() => { const f = new FormData(); f.append('files', new File([new Uint8Array(2048)], 'voice memo.m4a', { type: 'audio/mp4' })); return fetch('/share-in', { method: 'POST', body: f, redirect: 'manual' }).then((r) => r.type); })()`);
  check(sent === 'opaqueredirect', `the worker answers the share with a redirect (${sent})`);
  await page.go('#/share-in');
  await page.waitFor("document.querySelector('.share-waiting')?.innerText.includes('voice memo.m4a')", 'the waiting file');
  check(true, 'the shared file waits on the share page, kept by the browser');
  check(await page.eval("[...document.querySelectorAll('select option')].some((o) => o.value === 'Night Drive')"), 'the page asks which project, and offers a new one');
  await page.eval("(() => { const s = document.querySelector('select'); s.value = 'Night Drive'; s.dispatchEvent(new Event('change')); })()");
  await page.click('.share-waiting ~ div button', 'upload');
  await page.waitFor("document.querySelector('dialog[open]')?.innerText.includes('to Night Drive') && document.querySelector('dialog[open]').innerText.includes('1 file \u00b7 2.0 KB')", 'the upload dialog with the file', 10000);
  check(true, 'choosing a project hands the file to the ordinary upload dialog');
  await page.eval("document.querySelector('dialog[open] button')?.parentElement; [...document.querySelectorAll('dialog[open] button')].find((b) => b.textContent.trim() === 'cancel')?.click()");
  await page.click('.share-waiting ~ div button', 'discard');
  await page.waitFor("location.hash === '#/'", 'the project list after discarding');
  await page.go('#/share-in');
  await page.waitFor("document.querySelector('.share-empty')", 'the empty share page');
  check(true, 'a discarded share leaves nothing waiting');
  await page.go('#/');
}
