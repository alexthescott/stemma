// The service worker keeps listings, never files.
import { check, dataKeys } from './harness.mjs';

export async function worker(ctx) {
  const { page, aUrl } = ctx;
  // ---------- the service worker, ending with the node gone (so this comes last) ----------
  console.log('Offline (service worker)');
  await page.size(1280, 900, false);
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.waitFor("navigator.serviceWorker && navigator.serviceWorker.controller", 'the service worker to take control', 20000);
  check(true, 'a service worker runs on a node');
  await page.go(`#/p/${encodeURIComponent('Night Drive')}`);
  await page.waitFor("document.body.innerText.includes('song.wav')", 'the project page');
  await page.waitFor(`${dataKeys}.then((k) => k.some((u) => u.includes('/tree?')) && k.some((u) => u.includes('/log?')))`, 'the listings to be kept');
  check(true, 'the worker keeps a project page\'s listings');
  const ranged = await page.eval(`fetch('/api/projects/Night%20Drive/file?ref=main&path=notes.txt', { headers: { range: 'bytes=0-3' } }).then((r) => r.status)`);
  check(ranged === 206, 'a Range request is answered by the node, as a range');
  check(!(await page.eval(`${dataKeys}.then((k) => k.some((u) => u.includes('/file?')))`)), 'original files are never kept by the worker');
}
