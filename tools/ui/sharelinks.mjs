// A public share link: turned on by an owner, opened by someone with no account, ended by revoking.
import { check, mod, sleep } from './harness.mjs';

export async function sharelinks(ctx) {
  const { page, aUrl } = ctx;
  console.log('Share links');
  const PW = 'a listening password';
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.querySelector('.topbar')", 'the app');
  await page.eval(`${mod('sharelinks.js')}.then((m) => { m.openPublicLinks('Night Drive'); })`);
  await page.waitFor("document.querySelector('.public-links')?.innerText.includes('turn on public links')", 'the dialog, links off');
  check(true, 'public links are off until an owner turns them on');
  await page.click('.public-links button', 'turn on public links');
  await page.waitFor("document.querySelector('.public-links input[type=password]')", 'the form');
  await page.eval(`(() => { const d = document.querySelector('.public-links'); d.querySelector('input[type=password]').value = ${JSON.stringify(PW)}; d.querySelector('form').requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.link-url')?.value.includes('/s/')", 'the new link', 20000);
  const url = await page.eval("new URL(document.querySelector('.link-url').value).pathname");
  check(/^\/s\/[0-9a-f]{64}$/.test(url), 'making a link shows its address once');

  // Someone with no account opens it.
  await page.send('Page.navigate', { url: `${aUrl}${url}` });
  await page.waitFor("document.querySelector('input[type=password]')", 'the password page');
  check(!(await page.eval("!!document.querySelector('.topbar')")), 'the link opens a plain page, not the app');
  await page.eval(`(() => { const f = document.querySelector('form'); f.querySelector('input').value = 'wrong password'; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.error')?.textContent.includes('not valid')", 'a refusal');
  check(true, 'a wrong password is refused');
  await page.eval(`(() => { const f = document.querySelector('form'); f.querySelector('input').value = ${JSON.stringify(PW)}; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('audio')", 'the shared track', 20000);
  check(await page.eval("document.querySelector('audio').src.includes('/file?u=')"), 'the right password shows a player');
  check(!(await page.eval("!!document.querySelector('a[href*=download]')")), 'no download button unless the link allows it');
  const bytes = await page.eval(`fetch(document.querySelector('audio').src, { headers: { range: 'bytes=0-9' } }).then((r) => r.status)`);
  check(bytes === 206, `the audio is served as a range (${bytes})`);
  check(!(await page.eval("caches.keys().then((k) => k.length > 0 && caches.open(k[0]).then((c) => c.keys()).then((r) => r.some((x) => x.url.includes('/s/'))))")), 'the service worker keeps nothing of a share');

  // Revoked: the same page refuses.
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.waitFor("document.querySelector('.topbar')", 'the app again');
  await page.eval(`${mod('sharelinks.js')}.then((m) => { m.openPublicLinks('Night Drive'); })`);
  await page.waitFor(`document.querySelector('.public-links button[aria-label^="Revoke"]')`, 'the live link');
  await page.click('.public-links button[aria-label^="Revoke"]');
  await page.waitFor(`!document.querySelector('.public-links button[aria-label^="Revoke"]')`, 'the link to be gone');
  await page.send('Page.navigate', { url: `${aUrl}${url}` });
  await page.waitFor("document.querySelector('input[type=password]')", 'the password page again');
  await page.eval(`(() => { const f = document.querySelector('form'); f.querySelector('input').value = ${JSON.stringify(PW)}; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.error')?.textContent.includes('not valid')", 'a refusal after revoking');
  check(!(await page.eval("!!document.querySelector('audio')")), 'a revoked link refuses the right password');

  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await sleep(300);
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.querySelector('.topbar')", 'the app after the share scenario');
}
