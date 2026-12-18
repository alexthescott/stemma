// Fixes from the December 2026 code review: navigation races, polling, the passkey form, reading a
// text preview, and making a line without reloading the app.
import { check, sleep, mod } from './harness.mjs';

export async function reviewfixes(ctx) {
  const { page } = ctx;
  console.log('Review fixes');
  // nodegone, next, reopens whatever page this found, from what the page kept: go back to it after.
  const start = await page.eval('location.hash');
  await page.go('#/');
  await page.settled();

  // A project page that finishes loading after the person moved on must not become the drop target.
  const stale = await page.eval(`${mod('upload.js')}.then((m) => {
    const set = m.claimUploadContext();
    m.setUploadContext(null); // the person went to another page
    set({ project: 'Night Drive', line: 'main', createFrom: null, onDone() {} });
    return m.uploadContextNow();
  })`);
  check(stale === null, 'a page that loads late does not set where dropped files go');

  // A failed "what is this node" is asked again, not kept for the rest of the visit.
  const asked = await page.eval(`(async () => {
    const src = document.querySelector('script[type=module]').src.replace(/app\\.js$/, 'instance.js');
    const fresh = await import(src + '?review=' + Date.now());
    const real = window.fetch;
    window.fetch = () => Promise.reject(new TypeError('offline'));
    let first;
    try { first = (await fresh.loadInstance()).kind; } finally { window.fetch = real; }
    const second = (await fresh.loadInstance()).kind;
    return [first, second];
  })()`);
  check(asked[0] === 'remote' && asked[1] === 'host', `a failed instance lookup is tried again (${asked})`);

  // A tick that outlasts its interval is not run twice at once.
  const overlap = await page.eval(`${mod('util.js')}.then((m) => new Promise((done) => {
    let running = 0, most = 0, ticks = 0;
    m.pollUntil(20, async () => {
      running++; most = Math.max(most, running);
      await new Promise((r) => setTimeout(r, 120));
      running--;
      return ++ticks >= 3;
    });
    setTimeout(() => done({ most, ticks }), 900);
  }))`);
  check(overlap.most === 1 && overlap.ticks === 3, `polling waits for the last tick (${JSON.stringify(overlap)})`);

  // A text preview stops reading at its limit even when the answer is the whole file.
  const cut = await page.eval(`${mod('api.js')}.then(async (m) => {
    const real = window.fetch;
    window.fetch = () => Promise.resolve(new Response('x'.repeat(3_000_000), { status: 200 }));
    try { return (await m.getTextUpTo('/api/whatever', 1000)).length; } finally { window.fetch = real; }
  })`);
  check(cut === 1000, `a text preview reads only what it shows (${cut} characters)`);

  // Adding a passkey asks for the password in a masked field, not prompt().
  await page.eval(`${mod('accounts.js')}.then((m) => { void m.passkeysDialog(); })`);
  await page.waitFor("[...document.querySelectorAll('dialog[open] button')].some((b) => b.textContent.trim() === 'add a passkey')", 'the passkeys dialog');
  await page.eval("window.__prompted = false; window.prompt = () => { window.__prompted = true; return null; }");
  await page.click('dialog[open] button', 'add a passkey');
  await page.waitFor("document.querySelector('dialog[open] input[type=password][autocomplete=current-password]')", 'the passkey form');
  check(await page.eval('!window.__prompted'), 'adding a passkey asks for the password in a form, masked');
  await page.eval("document.querySelectorAll('dialog[open]').forEach((d) => d.close())");

  // Making a line moves to it without reloading the app (which stops playback and uploads).
  await page.go('#/p/Field%20Recordings');
  await page.settled();
  await page.waitFor("document.querySelector('.chip-line')", 'the Field Recordings page');
  await page.eval('window.__sameApp = 1');
  await page.click('.chip-line');
  await page.click('#ph-drawer-line button', 'fork from this version');
  await page.waitFor("document.querySelector('dialog[open] input')", 'the new line form');
  await page.eval("(() => { const d = document.querySelector('dialog[open]'); d.querySelector('input').value = 'review-fork'; d.querySelector('form').requestSubmit(); })()");
  await page.waitFor("decodeURIComponent(location.hash).includes('review-fork')", 'the new line', 10000);
  await sleep(600);
  check(await page.eval('window.__sameApp === 1'), 'making a line does not reload the app');
  await page.go(start);
  await page.settled();
}
