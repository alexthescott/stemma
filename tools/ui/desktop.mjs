// The file desktop: keyboard, rename, delete, copy, drag.
import { check, folder, keep } from './harness.mjs';

export async function desktop(ctx) {
  const { page, A } = ctx;
  let t;
  // ---------- the file desktop: keyboard, rename, delete, copy, drag (pins behaviour before refactors) ----------
  console.log('File desktop');
  {
    await page.go('#/p/Night%20Drive');
    await page.eval('window.confirm = () => true');
    await page.waitFor("document.querySelector('.desktop .item')", 'the file desktop');
    const names = () => page.eval("[...document.querySelectorAll('.desktop .item')].map((i) => i.dataset.path)");
    const selected = () => page.eval("[...document.querySelectorAll('.desktop .item[aria-selected=\"true\"]')].map((i) => i.dataset.path)");
    const key = (k, mods = {}) => page.eval(`(() => { const s = document.querySelector('.desktop .surface'); s.focus(); s.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true, ...${JSON.stringify(mods)} })); })()`);
    const clickItem = (path) => page.eval(`document.querySelector('.desktop .item[data-path=${JSON.stringify(path)}]').click()`);
    const pendingText = () => page.eval("document.querySelector('.pending-bar')?.innerText ?? ''");
    const discard = async () => { if (await page.eval("!!document.querySelector('.pending-bar')")) { await page.click('.pending-bar button', 'discard all'); await page.waitFor("!document.querySelector('.pending-bar')", 'the changes discarded'); } };
    const flash = () => page.eval("(() => { const f = document.querySelector('.desktop .flash'); return f && !f.hidden ? f.textContent : ''; })()");

    let n = await names();
    check(['song.wav', 'notes.txt', 'stems', 'cover'].every((x) => n.includes(x)), `the desktop lists the version's files and folders (${n.join(', ')})`);
    // A slow page shows the loading bar (the old page stays up); it goes away once the page lands.
    await page.eval("(() => { const f = window.fetch; window.__f = f; window.fetch = (...a) => new Promise((r) => setTimeout(r, 700)).then(() => f(...a)); })()");
    await page.go('#/', { settle: false });
    await page.waitFor("document.getElementById('nav-busy')", 'the loading bar on a slow navigation');
    check(await page.eval("document.body.getAttribute('aria-busy') === 'true'"), 'the page is marked busy while it loads');
    await page.eval('window.fetch = window.__f');
    await page.waitFor("!document.getElementById('nav-busy') && !document.body.hasAttribute('aria-busy')", 'the loading bar to clear');
    await page.go('#/p/Night%20Drive');
    await page.waitFor("document.querySelector('.desktop .item')", 'the file desktop again');
    await key('Escape');
    check((await selected()).length === 0, 'nothing is selected at first');
    await key('ArrowRight');
    check((await selected()).length === 1, 'an arrow key selects one item');
    await key('a', { ctrlKey: true });
    check((await selected()).length === n.length, 'Ctrl+A selects every item');
    await key('Escape');
    check((await selected()).length === 0, 'Escape clears the selection');
    await key('s');
    check(JSON.stringify(await selected()) === JSON.stringify(['stems']), 'typing a letter jumps to the first name (in display order) that starts with it');
    await page.eval('document.querySelector(".desktop .item[data-path=\\"notes.txt\\"]").dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }))');
    await clickItem('notes.txt');
    check(JSON.stringify(await selected()) === JSON.stringify(['notes.txt']), 'clicking an item selects just it');
    // Selecting must not move the list: the count's text changes, the toolbar's height must not.
    const surfaceTop = () => page.eval("document.querySelector('.desktop .surface').getBoundingClientRect().top");
    for (const [w, h] of [[700, 1000], [1280, 800]]) {
      await page.size(w, h);
      await page.eval("document.querySelector('.desktop .surface').focus()");
      await key('Escape');
      const before = await surfaceTop();
      await clickItem('notes.txt');
      check(await surfaceTop() === before, `selecting an item does not move the list (${w}x${h})`);
    }
    await page.size(1280, 800);

    // Icons and the list's columns (docs/decisions/2026-12-20-file-dates.md).
    check(await page.eval("!!document.querySelector('.desktop .item[data-path=\"song.wav\"] svg.file-icon.fi-audio .fi-mark')"), 'a file shows its 1-bit icon, its glyph a shape of its own');
    await page.click('.desktop .view-toggle button', 'list');
    await page.waitFor("document.querySelector('.desktop .item-head .colhead')", 'the list view');
    const heads = () => page.eval("[...document.querySelectorAll('.desktop .item-head .colhead')].map((b) => b.textContent.replace(' ▾', ''))");
    check(JSON.stringify(await heads()) === JSON.stringify(['name', 'kind', 'items', 'size', 'changed']), `the list shows the default columns (${await heads()})`);
    await page.waitFor("[...document.querySelectorAll('.desktop .item .col-changed')].some((c) => c.textContent !== '–')", 'the changed column to fill from history');
    check(await page.eval("document.querySelector('.desktop .item[data-path=\"stems\"] .col-items').textContent === '1' && /B$/.test(document.querySelector('.desktop .item[data-path=\"stems\"] .col-size').textContent)"), 'a folder\'s item count and size are columns of their own');
    const tick = (label) => page.eval(`[...document.querySelectorAll('.columns-menu label')].find((l) => l.textContent.trim() === ${JSON.stringify(label)}).querySelector('input').click()`);
    await page.eval("document.querySelector('.columns-menu').open = true");
    const savedColumns = (value) => page.waitFor(`fetch('/api/me/prefs').then((r) => r.json()).then((p) => p.ui.fileColumns === '${value}')`, 'the columns saved');
    await tick('changed by');
    await page.becomes("[...document.querySelectorAll('.desktop .item-head .colhead')].some((b) => b.textContent.startsWith('changed by'))", 'ticking a column adds it to the list');
    await savedColumns('kind,items,size,changed,by');
    await page.shot('files-list.png', { full: false });
    check(await page.eval("document.querySelector('.columns-menu')?.open === true"), 'the column picker stays open to tick another');
    check(await page.eval("fetch('/api/me/prefs').then((r) => r.json()).then((p) => p.ui.fileColumns)") === 'kind,items,size,changed,by', 'the columns are saved for the account');
    await tick('changed by');
    await savedColumns('kind,items,size,changed');
    await page.click('.desktop .view-toggle button', 'icons');

    // Rename in place (F2): a clash is refused, a free name is staged and shows as moved.
    await key('F2');
    check(await page.eval("!!document.querySelector('.desktop .rename-input')"), 'F2 opens an in-place rename box');
    const rename = (name) => page.eval(`(() => { const i = document.querySelector('.desktop .rename-input'); i.value = ${JSON.stringify(name)}; i.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); })()`);
    await rename('song.wav');
    check(/already here/.test(await flash()), 'renaming onto an existing name is refused, and says why');
    await rename('liner-notes.txt');
    n = await names();
    check(n.includes('liner-notes.txt') && !n.includes('notes.txt'), 'a rename shows the new name at once');
    check(await page.eval("document.querySelector('.desktop .item[data-path=\"liner-notes.txt\"]')?.classList.contains('is-moved')"), 'a renamed item is marked as not saved yet');
    // Motion: the row that just changed flashes once; rows that did not change, and the first paint, do not.
    check(await page.eval("document.querySelector('.desktop .item[data-path=\"liner-notes.txt\"]')?.classList.contains('changed')"), 'a row that just changed flashes');
    check(await page.eval("!document.querySelector('.desktop .item:not(.is-moved):not(.is-new):not(.is-edited).changed')"), 'rows that did not change do not flash');
    check(/1 change|1 pending|change/i.test(await pendingText()), `the pending changes bar says something changed (${(await pendingText()).slice(0, 40).replace(/\n/g, ' ')})`);
    await key('z', { ctrlKey: true });
    n = await names();
    check(n.includes('notes.txt') && !n.includes('liner-notes.txt'), 'Ctrl+Z takes the last change back');

    // Delete, then duplicate and copy/paste.
    await clickItem('notes.txt'); await key('Delete');
    n = await names();
    check(!n.includes('notes.txt'), 'Delete removes the item from the next version');
    check(/only removed from the next version/.test(await flash()), 'and says older versions keep it');
    await key('z', { ctrlKey: true });
    check((await names()).includes('notes.txt'), 'the deletion can be undone');
    await clickItem('notes.txt'); await key('d', { ctrlKey: true });
    n = await names();
    check(n.filter((x) => x.startsWith('notes')).length === 2, `Ctrl+D makes a copy beside the original (${n.filter((x) => x.startsWith('notes')).join(', ')})`);
    await discard();
    await clickItem('song.wav'); await key('c', { ctrlKey: true }); await key('v', { ctrlKey: true });
    n = await names();
    check(n.filter((x) => x.startsWith('song')).length === 2, 'Ctrl+C then Ctrl+V pastes a copy into the same folder');
    await discard();

    // Drag a file onto a folder tile moves it there.
    const drag = (from, to, extra = {}) => page.eval(`(() => {
      const dt = new DataTransfer();
      const a = document.querySelector('.desktop .item[data-path=${JSON.stringify(from)}]');
      const b = document.querySelector('.desktop .item[data-path=${JSON.stringify(to)}]');
      const fire = (el, type) => el.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt, ...${JSON.stringify(extra)} }));
      fire(a, 'dragstart'); fire(b, 'dragover'); fire(b, 'drop'); fire(a, 'dragend');
    })()`);
    await drag('notes.txt', 'stems');
    n = await names();
    check(!n.includes('notes.txt'), 'dropping a file on a folder moves it out of this folder');
    check(/change|moved/i.test(await pendingText()), 'and it is a pending change, not saved yet');
    await discard();
    await drag('notes.txt', 'stems', { altKey: true });
    n = await names();
    check(n.includes('notes.txt'), 'dropping with Alt copies instead: the original stays');
    await discard();

    // The right-click menu and the keyboard route to it.
    await page.eval('document.querySelector(".desktop .item[data-path=\\"notes.txt\\"]").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 100, clientY: 100 }))');
    await page.waitFor("document.querySelector('.ctx-menu')", 'the file menu');
    t = await page.text('.ctx-menu');
    check(/rename/i.test(t) && /delete/i.test(t) && /download/i.test(t), 'right-click offers rename, delete and download');
    await page.eval("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
    await page.eval("document.querySelectorAll('.ctx-menu').forEach((m) => m.remove())");

    // The list view shows the same files in a table with sortable columns.
    await discard();
    await page.go('#/p/Night%20Drive');
    await page.waitFor("document.querySelector('.desktop .item')", 'the desktop again');
    check(await page.eval("document.querySelectorAll('.desktop .item').length") === n.length, 'reloading the page shows the same items; nothing was saved by accident');
  }

}
