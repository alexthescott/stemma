// The node goes away: the offline screen, a kept page behind it, and signing out empties what was kept.
import { check, dataKeys } from './harness.mjs';

export async function nodegone(ctx) {
  const { page, nodeA } = ctx;
  await page.eval('window.fetch = window.__realFetch');
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.body.innerText.includes('song.wav')", 'the project page after a reload', 20000);
  await page.waitFor("performance.getEntriesByType('resource').some((r) => r.name.includes('/v/'))", 'the assets of the reloaded page');
  const fetched = await page.eval("performance.getEntriesByType('resource').filter((r) => r.name.includes('/v/') && r.transferSize > 0).map((r) => r.name)");
  check(fetched.length === 0, `a reload asks the node for no versioned assets (asked for: ${fetched.slice(0, 3).join(', ')})`);
  const gone = new Promise((done) => nodeA.once('exit', done));
  nodeA.kill();
  await gone;
  await page.send('Page.reload', { ignoreCache: false });
  // The waiting is the check: the page is built twice (kept copy, then the failed refresh), so the
  // banner can be swapped out between a wait and a separate look at it.
  await page.waitFor("document.querySelector('.node-banner:not([hidden])') && document.body.innerText.includes('song.wav')", 'the project page with the node gone', 20000);
  check(true, 'with the node gone a kept project page opens and the banner says so');
  // A visitor who has seen the site gets the offline screen from the service worker's copy of the app.
  await page.waitFor("document.querySelector('.offline-screen:not([hidden])') && document.querySelector('.offline-when')?.textContent.includes('trying again in')", 'the fullscreen offline screen', 10000);
  check(await page.eval("(() => { const c = document.querySelector('.offline-sketch'); return c.width > 0 && c.height > 0; })()"), 'the offline screen draws mouse study 02 at full size');
  check(await page.eval("document.activeElement?.classList.contains('offline-retry')"), 'the offline screen puts focus on "retry now"');
  await page.shot('offline-screen.png', { full: false });
  await page.click('.offline-browse');
  check(await page.eval("document.querySelector('.offline-screen').hidden && !document.querySelector('.node-banner').hidden"), '"browse what\u2019s kept" leaves the kept page under the banner');
  await page.waitFor("document.querySelector('.node-banner-when')?.textContent.includes('trying again in')", 'the banner to count down to the next try', 10000);
  check(await page.eval("!document.querySelector('.node-banner-retry').hidden"), 'the banner offers "retry now" while the node is gone');
  await page.eval('scrollTo(0, 0)');
  await page.shot('offline-banner.png', { height: 290 });
  await page.click('.node-banner-retry');
  await page.waitFor("document.querySelector('.node-banner-when')?.textContent.includes('trying again in')", 'the banner to wait again after a try that failed', 10000);
  check(await page.eval("!document.querySelector('.node-banner').hidden"), 'a failed try leaves the banner up');
  check(await page.eval("document.querySelector('.offline-screen').hidden"), 'a dismissed offline screen stays away for the rest of the outage');
  check(await page.eval("location.hash.startsWith('#/p/')"), 'with the node gone the app stays on the page asked for');
  await page.click('.logout-btn');
  await page.waitFor("document.querySelector('input[name=name]')", 'the login form after signing out');
  await page.waitFor(`${dataKeys}.then((k) => k.length === 0)`, 'the kept data to be cleared');
  check(true, 'signing out empties the kept data');
}
