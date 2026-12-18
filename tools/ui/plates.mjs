// Each project's generated Chladni plate, and changing it from the card's menu.
import { check, sleep } from './harness.mjs';

const plateOf = (project) => `[...document.querySelectorAll('.project-card')].find((a) => a.textContent.includes(${JSON.stringify(project)}))?.querySelector('.card-art')?.style.getPropertyValue('--plate') || ''`;

export async function plates(ctx) {
  const { page } = ctx;
  const project = 'Night Drive';
  await page.go('#/');
  await page.settled();
  await page.waitFor("document.querySelector('.project-card')", 'the project list');
  check(await page.eval(`[...document.querySelectorAll('.card-art:not([data-cover])')].every((a) => a.dataset.plate === '1' && a.style.getPropertyValue('--plate').startsWith('url("data:image/png'))`),
    'every project without a cover shows its own generated plate');
  const plates = await page.eval(`[...document.querySelectorAll('.card-art[data-plate]')].map((a) => a.style.getPropertyValue('--plate'))`);
  check(new Set(plates).size === plates.length, 'no two projects share a plate');
  await page.shot('plates-1-list.png', { full: false });

  const before = await page.eval(plateOf(project));
  await page.eval(`[...document.querySelectorAll('.project-item')].find((li) => li.textContent.includes(${JSON.stringify(project)})).querySelector('.card-move').click()`);
  await page.waitFor("document.querySelector('.ctx-menu')", 'the card menu');
  await sleep(100);
  await page.shot('plates-2-menu.png', { full: false });
  await page.click('.ctx-menu .ctx-item', 'new picture');
  await page.waitFor(`(${plateOf(project)}) && (${plateOf(project)}) !== ${JSON.stringify(before)}`, 'a different plate');
  check(true, '"new picture" gives the project a different plate');
  await page.send('Page.reload');
  await page.waitFor("document.querySelector('.project-card')", 'the project list again');
  const after = await page.eval(plateOf(project));
  check(after !== before && after.length > 0, 'the new plate is kept');
}
