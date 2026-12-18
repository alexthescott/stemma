// The sync overview, the merge flow, uploads that go wrong, deleting a line.
import { check, sleep, keep, fullHistory } from './harness.mjs';

export async function lines(ctx) {
  const { page, A } = ctx;
  // ---------- sync overview ----------
  await page.go('#/sync');
  await page.waitFor("document.querySelector('.info-pane')", 'the sync overview');
  check(await page.eval("!document.querySelector('.info-pane').open && !document.querySelector('.win .sync-legend')"), 'the explanation of the sync states is an info pane, closed until asked for');
  await page.click('.info-pane summary');
  check(await page.eval("document.querySelector('.info-pane').open && document.querySelectorAll('.info-pane dt').length >= 5"), 'opening the info pane lists what each state means');
  // The "projects" jump tab used to write `#/sync/`, which the router sent to the project list.
  await page.go('#/sync/');
  await page.waitFor("document.querySelector('.info-pane')", 'the sync overview from a trailing slash');
  check(await page.eval("document.querySelector('.hub-map') !== null"), 'the sync address with a trailing slash is still the sync page');

  // ---------- merge flow and deleting a line ----------
  console.log('Lines');
  await page.go('#/p/Lines%20Test');
  await page.waitFor("document.querySelector('.proj-head select')", 'the Lines Test page');
  const opts = await page.eval("[...document.querySelectorAll('.proj-head select option')].map((o) => o.textContent).join('|')");
  check(/take-2 \u00b7 1 ahead/.test(opts), 'the line picker says a line is ahead of the others');
  check(opts.split('|').includes('main'), `main is what lines are measured against, so it has no "ahead" note (${opts})`);
  // The header is one bar: the name, a few chips to glance at, and upload. The picker is in the line chip's drawer.
  check(await page.eval("!!document.querySelector('.proj-head .ph-bar .ph-chips .chip-line') && document.querySelector('#ph-drawer-line').hidden && !!document.querySelector('#ph-drawer-line select')"), 'the line picker is in the line chip\'s drawer, closed until asked for');
  await page.click('.chip-line');
  check(await page.eval("!document.querySelector('#ph-drawer-line').hidden && document.querySelector('.chip-line').getAttribute('aria-expanded') === 'true'"), 'the line chip opens its drawer');
  await page.click('.chip-access');
  check(await page.eval("document.querySelector('#ph-drawer-line').hidden && !document.querySelector('#ph-drawer-access').hidden"), 'one drawer at a time: opening another chip closes the first');
  await page.eval("document.querySelector('#ph-drawer-access').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
  check(await page.eval("document.querySelector('#ph-drawer-access').hidden && document.activeElement === document.querySelector('.chip-access')"), 'Escape closes a drawer and returns to its chip');
  check(/\d/.test(await page.text('.chip-size')), 'the size chip shows what this version takes up');
  // History starts as a narrow graph of every line; each version has a card, and a click opens the full graph at it.
  await page.eval("document.querySelector('.win.history .rail-close')?.click()"); // an earlier section may have widened it
  await page.waitFor("document.querySelectorAll('.history-rail .rail-row').length >= 3", 'the history rail');
  check(await page.eval("document.querySelector('.history-rail').getBoundingClientRect().width <= 120"), 'the history rail is narrow');
  // "main edit" and "take edit" are saved in the same second, so either may come first; "base" is the oldest.
  const railMsgs = await page.eval("[...document.querySelectorAll('.history-rail .rail-tip-msg')].map((m) => m.textContent).join('|')");
  check(['take edit|main edit|base', 'main edit|take edit|base'].includes(railMsgs), `the rail draws both lines, newest first, with a card for each version (${railMsgs})`);
  check(await page.eval("document.querySelectorAll('.history-rail .r-dot.cur.head').length === 1 && document.querySelectorAll('.history-rail .r-edge.cur').length >= 1"), 'the line being viewed is drawn in the highlight, its newest version filled');
  await page.eval("[...document.querySelectorAll('.history-rail .rail-row')].find((b) => /take edit/.test(b.getAttribute('aria-label'))).click()");
  await page.waitFor("document.querySelector('.win.history .graph-row.picked')", 'the full graph with the picked version');
  check(/take edit/.test(await page.text('.win.history .graph-row.picked')), 'clicking a version on the rail opens the full history with that version picked');
  await page.click('.win.history .view-toggle button', 'list');
  await page.click('.win.history .rail-close');
  await page.waitFor("document.querySelector('.history-rail .rail-row')", 'the rail again');
  check(true, 'the full history closes back to the rail');
  // On a phone the history is under the files: the rail takes the full width and says what each version is.
  await page.size(390, 844, true);
  await page.waitFor("document.querySelector('.history-rail .rail-item')?.getBoundingClientRect().height >= 44", 'the rail redrawn for a phone');
  check(await page.eval("document.querySelector('.history-rail').getBoundingClientRect().width >= 300"), 'on a phone the history rail takes the full width');
  const phoneMsgs = await page.eval("[...document.querySelectorAll('.history-rail .rail-line-msg')].filter((m) => m.getBoundingClientRect().width > 0).map((m) => m.textContent).sort().join('|')");
  check(phoneMsgs === 'base|main edit|take edit', `on a phone each rail row shows its message, with no hover needed (${phoneMsgs})`);
  check(await page.eval("document.documentElement.scrollWidth <= innerWidth + 1"), 'the project page with its rail fits a phone with no horizontal scroll');
  await page.click('.history-rail .rail-open');
  await page.waitFor("document.querySelector('.win.history')", 'the full history on a phone');
  check(await page.eval("document.querySelector('.history-col').getBoundingClientRect().width >= 300"), 'on a phone the full history takes the full width (it was squeezed to 42vw)');
  await page.click('.win.history .rail-close');
  await page.size(1280, 900);
  await page.waitFor("document.querySelector('.history-rail .rail-item')?.getBoundingClientRect().height === 30", 'the rail redrawn for a wide screen');
  check(await page.eval("document.querySelector('.history-rail').getBoundingClientRect().width <= 120 && [...document.querySelectorAll('.history-rail .rail-line')].every((l) => l.getBoundingClientRect().width === 0)"), 'back on a wide screen the rail is narrow again, with no row text');
  // A file's history lists only the versions that changed it: kick.txt is the same in "main edit".
  await page.go('#/p/Lines%20Test?line=main&path=kick.txt');
  await fullHistory(page);
  await page.waitFor("document.querySelector('.history-scope')", 'the file history scope buttons');
  await page.eval("[...document.querySelectorAll('[aria-label=\"History view\"] button')].find((b) => b.textContent === 'list').click()");
  const msgs = () => page.eval("[...document.querySelectorAll('.history-list .snap-msg')].map((m) => m.textContent).join('|')");
  check(await msgs() === 'base', `a file's history shows only the versions that changed it (${await msgs()})`);
  await page.eval("[...document.querySelectorAll('.history-scope button')].find((b) => b.textContent === 'every version').click()");
  check(await msgs() === 'main edit|base', `"every version" shows the whole line again (${await msgs()})`);
  // A filtered list hides the parent of "take edit", but it is still on the line: not "forked here".
  await page.go('#/p/Lines%20Test?line=take-2&path=new.txt');
  await page.settled(); // the history of kick.txt is on screen until this page is ready
  await page.waitFor("document.querySelector('.history-scope') && document.querySelector('.history-list .snap-msg')", 'the history of new.txt on take-2');
  check(await msgs() === 'take edit', `new.txt's history is the version that added it (${await msgs()})`);
  check(!/forked here/.test(await page.text('.history-list')), 'a version whose parent is filtered out of the list is not called "forked here"');
  check(await page.eval("(() => { const w = document.querySelector('.history-scope').getBoundingClientRect(); return [...document.querySelectorAll('.history-scope button')].every((b) => b.getBoundingClientRect().right <= w.right + 1); })()"), 'the history scope buttons stay inside the history window');
  // Deleting a line that holds versions nobody else has asks for its name; it can be restored.
  await page.go('#/p/Lines%20Test?line=take-2');
  await page.waitFor("document.querySelector('.menu summary')", 'menu');
  await page.eval("document.querySelector('.menu summary').click()");
  await page.click('.menu-item', 'delete this line');
  await page.waitFor("document.querySelector('dialog.line-dialog input[type=text]')", 'the delete dialog');
  check(/in no other line/.test(await page.text('dialog.line-dialog')) && await page.eval("document.querySelector('dialog.line-dialog button[type=submit]').disabled"), 'deleting a line that holds versions nobody else has asks for its name first');
  await page.eval("(() => { const i = document.querySelector('dialog.line-dialog input[type=text]'); i.value = 'take-2'; i.dispatchEvent(new Event('input')); })()");
  await page.eval("document.querySelector('dialog.line-dialog form').requestSubmit()");
  await page.waitFor("!document.querySelector('dialog.line-dialog') && !/take-2/.test([...document.querySelectorAll('.proj-head select option')].map((o) => o.textContent).join())", 'the line disappears from the picker');
  check(true, 'a deleted line leaves the picker');
  await page.eval("document.querySelector('.menu summary').click()");
  await page.click('.menu-item', 'deleted lines');
  await page.waitFor("document.querySelector('dialog.line-dialog .deleted-line')", 'the deleted lines list');
  check(/14 days|days left|day left/.test(await page.text('dialog.line-dialog')), 'a deleted line is listed with the time left to restore it');
  await page.click('dialog.line-dialog button', 'restore');
  await page.waitFor("!document.querySelector('dialog.line-dialog .deleted-line')", 'restore');
  await page.click('dialog.line-dialog button', 'close');

  await page.go('#/p/Lines%20Test');
  await page.waitFor("document.querySelector('.proj-head select')", 'the Lines Test page again');
  check(await page.eval("document.querySelectorAll('.proj-head .ph-bar').length === 1 && !!document.querySelector('.proj-head .ph-bar .ph-actions .button.primary')"), 'the project header is one bar: the name, the glance chips, and upload');
  // Waits: the hash did not change, so the page shown may still be the one from before the restore
  // (one line, nothing to merge) until the restore's redraw lands.
  check(await page.waitFor("[...document.querySelectorAll('#ph-drawer-line button')].some((b) => /^merge/.test(b.textContent))", 'the merge button', 5000).catch(() => false), 'merge is a button in the line chip\'s drawer, with fork, not buried in the ⋯ menu');
  await page.click('.ph-actions button', 'upload');
  await page.waitFor("document.querySelector('dialog.wide .dropzone')", 'the upload dialog');
  check(await page.eval("[...document.querySelectorAll('dialog.wide label')].every((l) => !/project name/i.test(l.textContent) || l.offsetParent === null)"), 'the upload dialog for an existing project has no visible "Project name" field');
  // Uploads that go wrong. The page's XHR is wrapped: a.txt's first send drops the connection,
  // b.txt is refused while window.__failB is set, and every file goes to an upload the node
  // doesn't know while window.__lose is set (as after a restart).
  await page.eval(`(() => {
    const P = XMLHttpRequest.prototype;
    window.__xhr = { open: P.open, send: P.send };
    P.open = function (method, url, ...rest) {
      this.__url = url;
      if (/\\/file\\?path=b\\.txt/.test(url) && window.__failB) method = 'POST';
      if (/\\/file\\?/.test(url) && window.__lose) url = url.replace(/uploads\\/[^/]+\\//, 'uploads/nosuchupload/');
      return window.__xhr.open.call(this, method, url, ...rest);
    };
    P.send = function (body) {
      if (/\\/file\\?path=a\\.txt/.test(this.__url) && !window.__droppedA) { window.__droppedA = true; setTimeout(() => this.onerror()); return; }
      return window.__xhr.send.call(this, body);
    };
  })()`);
  const pickTxt = "(() => { const dt = new DataTransfer(); for (const n of ['a', 'b', 'c']) dt.items.add(new File([n], n + '.txt')); const i = document.querySelectorAll('dialog.wide input[type=file]')[1]; i.files = dt.files; i.dispatchEvent(new Event('change')); })()";
  await page.eval('window.__failB = true');
  await page.eval(pickTxt);
  await page.waitFor("!document.querySelector('dialog.wide .upload-failed').hidden", 'the failed-files box', 20000);
  const failText = await page.text('dialog.wide .upload-failed');
  check(/1 file didn’t upload/.test(failText) && /b\.txt/.test(failText) && !/a\.txt/.test(failText), `a dropped connection is retried by itself; a refused file is listed on its own (${failText})`);
  check(!/rename these/.test(await page.text('dialog.wide')), 'a file that failed to arrive is not called a name to fix');
  check(await page.eval("[...document.querySelectorAll('dialog.wide button')].find((b) => b.textContent === 'save version').disabled"), 'save stays off while a file is missing');
  await page.eval('window.__failB = false');
  await page.click('dialog.wide .upload-failed button', 'retry 1 file');
  await page.waitFor("document.querySelector('dialog.wide .upload-failed').hidden && /3 new/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", 'the retry');
  check(/3 new/.test(await page.text('dialog.wide .summary-line')), `retrying sends the missing file and the upload is whole (${await page.text('dialog.wide .summary-line')})`);
  check(!await page.eval("[...document.querySelectorAll('dialog.wide button')].find((b) => b.textContent === 'save version').disabled"), 'after the retry the version can be saved');
  await page.eval("document.querySelector('dialog.wide').close()");
  await page.waitFor("!document.querySelector('dialog.wide')", 'the upload dialog closing');
  // The node lost the upload: everything goes again into a fresh one.
  await page.click('.ph-actions button', 'upload');
  await page.waitFor("document.querySelector('dialog.wide .dropzone')", 'the upload dialog again');
  await page.eval('window.__lose = true');
  await page.eval(pickTxt);
  await page.waitFor("!document.querySelector('dialog.wide .upload-failed').hidden", 'the lost-upload box', 20000);
  check(/lost this upload/.test(await page.text('dialog.wide .upload-failed')), 'when the node forgets an upload, the dialog says so');
  await page.eval('window.__lose = false');
  await page.click('dialog.wide .upload-failed button', 'upload again');
  await page.waitFor("document.querySelector('dialog.wide .upload-failed').hidden && /3 new/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", 'a lost upload sent again from the start');
  await page.click('dialog.wide button', 'cancel');
  await page.waitFor("!document.querySelector('dialog.wide')", 'the upload dialog closing');
  await page.eval("(() => { XMLHttpRequest.prototype.open = window.__xhr.open; XMLHttpRequest.prototype.send = window.__xhr.send; })()");
  // Names Windows can't have: the dialog waits for a choice, and each choice does what it says.
  const pickNames = (names) => `(() => { const dt = new DataTransfer(); for (const n of ${JSON.stringify(names)}) dt.items.add(new File([n], n)); const i = document.querySelectorAll('dialog.wide input[type=file]')[1]; i.files = dt.files; i.dispatchEvent(new Event('change')); })()`;
  for (const choice of ['rename', 'skip']) {
    await page.click('.ph-actions button', 'upload');
    await page.waitFor("document.querySelector('dialog.wide .dropzone')", 'the upload dialog for odd names');
    await page.eval(pickNames(['fine.txt', 'what?.txt']));
    await page.waitFor("!document.querySelector('dialog.wide fieldset.modes').hidden || [...document.querySelectorAll('dialog.wide legend')].some((l) => /can.t exist on Windows/.test(l.textContent))", 'the name choice');
    check(/1 name can.t exist on Windows/.test(await page.text('dialog.wide')) && await page.eval("![...document.querySelectorAll('dialog.wide button')].find((b) => b.textContent === 'upload').disabled"), `a name Windows can't have waits for a choice (${choice})`);
    check(await page.eval("document.querySelector('dialog.wide .upload-summary').children.length === 0"), 'nothing is uploaded before the choice is made');
    if (choice === 'skip') await page.eval("document.querySelector('dialog.wide input[name=names][value=skip]').click()");
    await page.click('dialog.wide button', 'upload');
    await page.waitFor("/new/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", `the summary after ${choice}`);
    const noteText = await page.text('dialog.wide');
    check(choice === 'rename' ? /2 new/.test(noteText) && /1 name renamed to work on Windows/.test(noteText) : /1 new/.test(noteText) && /1 file left out/.test(noteText), `choosing "${choice}" is applied to what is uploaded (${noteText.slice(0, 200).replace(/\s+/g, ' ')})`);
    if (choice === 'rename') {
      // Replacing the whole version leaves out what was not uploaded, and the summary says so.
      await page.eval("document.querySelector('dialog.wide input[name=mode][value=replace]').click()");
      await page.waitFor("/removed/.test(document.querySelector('dialog.wide .summary-line')?.textContent || '')", 'the replace summary');
      check(/removed/.test(await page.text('dialog.wide .summary-line')), 'replace mode recounts the summary with the files it would leave out');
    }
    await page.click('dialog.wide button', 'cancel');
    await page.waitFor("!document.querySelector('dialog.wide')", 'the upload dialog closing');
  }
  await page.click('#ph-drawer-line button', 'merge');
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-headline')", 'the merge preview');
  await page.eval("(() => { const s = document.querySelector('dialog.merge-flow select'); s.value = 'take-2'; s.dispatchEvent(new Event('change')); })()");
  await page.waitFor("/need/.test(document.querySelector('dialog.merge-flow .merge-headline')?.textContent || '')", 'the preview names what needs a decision');
  check(/1 file needs you/.test(await page.text('dialog.merge-flow .merge-headline')), 'the merge preview says how many files need a decision, before anything changes');
  await page.click('dialog.merge-flow button', 'review the 1 file');
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-pair')", 'the side-by-side step');
  check(await page.eval("document.querySelector('dialog.merge-flow .merge-text')?.textContent !== undefined && [...document.querySelectorAll('dialog.merge-flow button')].find((b) => /^merge/.test(b.textContent)).disabled"), 'merge stays off until every file has a choice');
  check(await page.eval("!!document.querySelector('dialog.merge-flow input[value=both]') && /0 of 1 decided/.test(document.querySelector('dialog.merge-flow .badge')?.textContent || '') && document.querySelectorAll('dialog.merge-flow .merge-nav-item').length === 1"), 'a file changed on both sides offers keep ours, take theirs and keep both, and counts what is decided');
  await page.eval("document.querySelector('dialog.merge-flow input[value=theirs]').click()");
  await page.waitFor("/1 of 1 decided/.test(document.querySelector('dialog.merge-flow .badge')?.textContent || '')", 'the decision counted');
  await page.waitFor("![...document.querySelectorAll('dialog.merge-flow button')].find((b) => /^merge/.test(b.textContent)).disabled", 'merge enabled after choosing');
  await page.click('dialog.merge-flow button', 'merge \u2192');
  await page.waitFor("document.querySelector('dialog.merge-flow .merge-headline.done')", 'the done step');
  check(/take-2 is now in main/.test(await page.text('dialog.merge-flow .merge-headline')), 'after merging the dialog says what is now in what');
  check(await page.eval("!!document.querySelector('#merge-tidy')"), 'the done step offers to delete the merged line, unticked');
  await page.click('dialog.merge-flow button', 'move main back');
  await page.waitFor("/is back at/.test(document.querySelector('dialog.merge-flow .merge-headline')?.textContent || '')", 'undo');
  check(/undo-main-/.test(await page.text('dialog.merge-flow')), 'undoing a merge keeps the result on a line of its own');
  await page.click('dialog.merge-flow button', 'close');
  // After the undo, take-2 is contained in the kept result, so it counts as merged and can be tidied.
  await page.waitFor("!document.querySelector('dialog.merge-flow')", 'the merge dialog closing');
  await sleep(500); // closing sends the page to the merged line; let that settle before going elsewhere
  await page.go('#/p/Lines%20Test?line=take-2');
  await page.waitFor("document.querySelector('#ph-drawer-line .line-note')", 'the merged note on the line');
  check(/merged into undo-main-/.test(await page.eval("document.querySelector('#ph-drawer-line').textContent")), 'a merged line says where it went, beside the picker');
  check(await page.eval("document.querySelector('.chip-line').classList.contains('attention') && /merged/.test(document.querySelector('.chip-line').textContent)"), 'the line chip says the line is merged without opening it');
  await page.click('.ph-which button', 'delete line');
  await page.waitFor("document.querySelector('dialog.line-dialog')", 'delete dialog for a merged line');
  check(!await page.eval("!!document.querySelector('dialog.line-dialog input[type=text]')") && /nothing is lost/i.test(await page.text('dialog.line-dialog')), 'deleting a merged line needs no typing and says nothing is lost');
  await page.eval("document.querySelector('.undo-toast')?.remove()"); // the earlier delete's toast must not satisfy the wait
  await page.eval("document.querySelector('dialog.line-dialog form').requestSubmit()");
  await page.waitFor("document.querySelector('.undo-toast')", 'the undo toast');
  check(/restorable for 14 days/.test(await page.text('.undo-toast')), 'after a delete a toast offers undo');
  await page.click('.undo-toast button', 'undo');
  await page.waitFor("!document.querySelector('.undo-toast')", 'toast gone after undo');
}
