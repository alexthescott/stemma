// What a keyboard or a screen reader is told: page titles, where focus goes, names and values.
import { check, mod } from './harness.mjs';

export async function a11y({ page, aUrl }) {
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.waitFor("document.querySelector('.project-list .card-title')", 'the project list');
  await page.waitFor("document.title === 'projects \\u00b7 stemma'", 'the list names the tab');
  await page.eval("document.querySelector('.project-list a').focus(), document.querySelector('.project-list a').click()");
  await page.waitFor("document.querySelector('.proj-head h1')", 'a project page');
  check(await page.eval("document.title === `${document.querySelector('.proj-head h1').textContent} \\u00b7 stemma`"), 'a project page names the tab after the project');
  check(await page.eval("document.activeElement === document.querySelector('main')"), 'after a navigation the keyboard starts at the new page');

  // Changes that no longer fit the version are named, not dropped without a word.
  await page.send('Page.navigate', { url: `${aUrl}/#/p/Lines%20Test` });
  await page.waitFor("document.title.startsWith('Lines Test')", 'the lines project');
  await page.eval(`(async () => {
    const tree = await fetch('/api/projects/Lines%20Test/tree?ref=main').then((r) => r.json());
    sessionStorage.setItem('stemma.pending:Lines Test\\u0000main\\u0000' + tree.snapshot, JSON.stringify({ ops: [{ op: 'delete', path: 'not-here.txt' }] }));
    location.reload();
  })()`);
  await page.waitFor("/no longer fit this version/.test(document.querySelector('.files-win .error')?.textContent || '')", 'the dropped change is named');
  check(true, 'pending changes that no longer fit are said, not dropped silently');

  await page.eval(`${mod('projectdialogs.js')}.then((m) => m.deleteDialog('Lines Test'))`);
  await page.waitFor("document.querySelector('dialog[open]')", 'a dialog');
  check(await page.eval("(() => { const d = document.querySelector('dialog[open]'); return document.getElementById(d.getAttribute('aria-labelledby'))?.textContent.includes('Lines Test'); })()"), 'a dialog is named by its heading');
  await page.eval("document.querySelector('dialog[open]').close()");
  await page.waitFor("!document.querySelector('dialog')", 'the dialog is gone');

  // A button that fails keeps the keyboard, and its error is announced.
  await page.eval(`${mod('dom.js')}.then(({ h, act }) => {
    const err = h('p', { id: 'a11y-err', class: 'error', role: 'alert' });
    const btn = h('button', { id: 'a11y-btn', type: 'button', onclick: () => act(btn, err, () => new Promise((_, no) => setTimeout(() => no(new Error('nope')), 20))) }, 'try');
    document.querySelector('main').append(btn, err);
    btn.focus();
    btn.click();
  })`);
  await page.waitFor("document.querySelector('#a11y-err').textContent", 'the failure is shown');
  check(await page.eval("document.activeElement?.id === 'a11y-btn'"), 'focus stays on a button that failed');
  await page.eval("document.querySelector('#a11y-btn').remove(), document.querySelector('#a11y-err').remove()");

  // The sync page redraws itself; the keyboard stays where it was.
  await page.send('Page.navigate', { url: `${aUrl}/#/sync` });
  await page.waitFor("[...document.querySelectorAll('.sync-head button')].some((b) => b.textContent === 'look now')", 'the sync page');
  // Held the way a button is while it works, then told that something changed, which draws the page again.
  await page.eval("(() => { const b = [...document.querySelectorAll('.sync-head button')].find((e) => e.textContent === 'look now'); window.__was = b; b.focus(); b.disabled = true; window.dispatchEvent(new Event('stemma:changed')); })()");
  await page.waitFor("!window.__was.isConnected", 'the page drawn again');
  await page.waitFor("document.activeElement?.textContent === 'look now'", 'focus is given back');
  check(true, 'a redraw of the sync page keeps the focused button');
}
