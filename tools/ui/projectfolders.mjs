// Each person's own folders on the project list.
import { check } from './harness.mjs';

const tile = (folder) => `[...document.querySelectorAll('.folder-tile')].find((a) => a.querySelector('.folder-name')?.textContent === ${JSON.stringify(folder)})`;
const listed = (project) => `[...document.querySelectorAll('.library-win .project-card')].some((a) => a.textContent.includes(${JSON.stringify(project)}))`;

export async function projectfolders(ctx) {
  const { page } = ctx;
  const project = 'Night Drive';
  await page.go('#/');
  await page.settled();
  await page.waitFor("document.querySelector('.project-card')", 'the project list');
  check(await page.eval(listed(project)), 'a project starts at the top of the list');

  await page.click('button', 'new folder');
  await page.eval(`document.querySelector('dialog[open] input').value = 'ui folder'`);
  await page.eval(`document.querySelector('dialog[open] form').requestSubmit()`);
  await page.waitFor(tile('ui folder'), 'the new folder on the list');
  check(await page.eval(`!${tile('ui folder')}.closest('.project-list')`), 'a folder is a tile of its own, not a project card');

  // The ⋯ button on a card opens its folder menu; picking the folder files the project there.
  await page.eval(`[...document.querySelectorAll('.project-item')].find((li) => li.textContent.includes(${JSON.stringify(project)})).querySelector('.card-move').click()`);
  await page.waitFor("document.querySelector('.ctx-menu')", 'the folder menu');
  await page.click('.ctx-menu .ctx-item', 'ui folder');
  await page.waitFor(`${tile('ui folder')}?.textContent.includes('1 project')`, 'the folder counting its project');
  check(!(await page.eval(listed(project))), 'a project moved into a folder leaves the top of the list');
  await page.shot('project-folders.png', { full: false });

  // Opening the folder shows only its projects, with the way back.
  await page.eval(`${tile('ui folder')}.click()`);
  await page.waitFor(`document.querySelector('.folder-head') && ${listed(project)}`, 'the open folder with its project');
  check(await page.eval(`document.querySelectorAll('.library-win .project-card').length === 1`), 'an open folder shows only the projects in it');
  await page.shot('project-folder-open.png', { full: false });

  // Only yours: the server keeps it per person (server::folder_tests); here, deleting it keeps the project.
  await page.click('.folder-head button', 'delete folder');
  await page.eval(`document.querySelector('dialog[open] form').requestSubmit()`);
  await page.waitFor(`!document.querySelector('.folder-tile') && !document.querySelector('.folder-head')`, 'the folder gone');
  await page.waitFor(listed(project), 'the project back at the top');
  check(true, 'deleting a folder puts its projects back at the top of the list');
}
