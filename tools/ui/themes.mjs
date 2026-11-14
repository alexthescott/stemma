// Both themes, phone width, uncaught errors.
import { check, sleep } from './harness.mjs';

export async function themes(ctx) {
  const { page, errors } = ctx;
  // ---------- both themes, phone width, errors ----------
  console.log('Themes and phone width');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .remote .fetch-panel, .peer-win .remote .muted')", 'nodes again');
  await sleep(500);
  await page.theme('light');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .remote .fetch-panel, .peer-win .remote .muted')", 'nodes in light');
  await page.go('#/settings/storage');
  await page.waitFor("document.querySelector('table.grid')", 'storage in light');
  await page.theme('dark');
  await page.size(390, 844, true);
  for (const route of ['#/settings/storage', '#/sync/nodes']) {
    await page.go(route);
    await page.waitFor("document.querySelector('.win')", 'page');
    await sleep(500);
    check(await page.eval('document.documentElement.scrollWidth <= innerWidth + 1'), `${route} fits a phone with no horizontal scroll`);
  }
  await page.shot('nodes-phone.png', { full: false });
  check(errors.length === 0, `no uncaught page errors${errors.length ? `: ${errors[0]}` : ''}`);

}
