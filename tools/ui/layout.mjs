// Every main page at phone, tablet and desktop sizes (and, with --all-sizes, the smallest phone and
// a wide desktop): nothing runs off the side or out of its frame, no control hides under another, and on touch sizes
// every control is a 44x44 target (Apple's guideline) and no text field is small enough that iOS
// zooms the page when it gets focus. One check per page and size; a failure names the elements.
import { VIEWPORTS, allSizes, check, fullHistory, sleep } from './harness.mjs';
import { audit, said } from './audit.mjs';

const P = (name, q = '') => `#/p/${encodeURIComponent(name)}${q}`;
/** [address, what to wait for, label, what to do on the page first, phone screenshot]. */
const ROUTES = [
  ['#/', '.project-list', 'project list', null, 'projects-phone.png'],
  [P('Night Drive'), '.desktop .item', 'project page', null, 'project-phone.png'],
  [P('Night Drive'), '.desktop .item', 'full history', fullHistory],
  [P('Night Drive', '?path=song.wav'), '.viewer', 'audio viewer', null, 'audio-phone.png'],
  [P('Night Drive', '?path=cover%2Fart.png'), '.viewer', 'image viewer'],
  [P('Night Drive', '?path=notes.txt'), '.viewer', 'text viewer'],
  ['#/sync', '.win', 'sync overview'],
  ['#/sync/nodes', '.win', 'sync: nodes'],
  ['#/sync/folders', '.win', 'sync: folders'],
  ['#/settings', '.win', 'settings'],
  ['#/settings/storage', 'table.grid', 'settings: storage'],
];

/** Opens a route and waits for it; false (with a failed check) if it never came. */
async function open(page, [route, ready, label, then], where) {
  await page.go(route);
  try { await page.waitFor(`document.querySelector(${JSON.stringify(ready)})`, label); await page.settled(); if (then) await then(page); }
  catch (e) { check(false, `${label} opens ${where}: ${String(e.message).split('\n')[0]}`); return false; }
  await page.quiet();
  return true;
}

/** Touch on the file desktop: a tap opens, a long press is the right-click. */
async function gestures(page) {
  await open(page, ROUTES[1], 'for touch');
  const at = await page.eval("(() => { const el = document.querySelector('.desktop .item[data-path=\"stems\"]'); el.scrollIntoView({ block: 'center' }); const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()");
  const touch = (type, pts) => page.send('Input.dispatchTouchEvent', { type, touchPoints: pts });
  await touch('touchStart', [at]); await sleep(800); await touch('touchEnd', []); // the length of a long press
  await page.waitFor("[...document.querySelectorAll('.ctx-item')].some((e) => e.checkVisibility())", 'the menu after a long press', 3000).catch(() => {});
  check(await page.eval("[...document.querySelectorAll('.ctx-item')].some((e) => e.checkVisibility())"), 'a long press on a file opens its menu, and lifting the finger chooses nothing from it');
  await page.eval("document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
  await page.becomes("![...document.querySelectorAll('.ctx-item')].some((e) => e.checkVisibility())", 'Escape closes the menu a long press opened');
  // The tap's end goes without waiting for the browser to take its start. Headless Edge on Windows
  // sometimes draws a frame a second, and touch input waits for a frame: awaiting the start held the
  // finger down for a second, past the long press, so the menu opened and took the tap.
  await page.eval("window.__held = null; window.addEventListener('pointerdown', (e) => { const t = e.timeStamp; window.addEventListener('pointerup', (u) => { window.__held = Math.round(u.timeStamp - t); }, { once: true, capture: true }); }, { once: true, capture: true }); 0");
  { const down = touch('touchStart', [at]); await sleep(60); await Promise.all([down, touch('touchEnd', [])]); }
  await page.waitFor("location.hash.includes('path=stems')", 'the folder after a tap', 3000).catch(() => {});
  const held = await page.eval('window.__held');
  check(await page.eval("location.hash.includes('path=stems')"), `a tap on a folder opens it (${await page.eval('location.hash')}, the page saw the finger down for ${held} ms)`);
}

export async function layout(ctx) {
  const { page, errors } = ctx;
  console.log('Layout at phone, tablet and desktop sizes');
  // Double-tap zoom is off everywhere: touch-action on the root is intersected with every element's.
  check(await page.eval("getComputedStyle(document.documentElement).touchAction === 'manipulation'"), 'the page turns off double-tap zoom (touch-action: manipulation on the root)');
  check(await page.eval("/viewport-fit=cover/.test(document.querySelector('meta[name=viewport]').content)"), 'the page draws under the notch (viewport-fit=cover) so the safe-area insets apply');
  const sizes = Object.entries(VIEWPORTS).filter(([, v]) => allSizes || !v.edge).map(([n]) => n);
  const errorsBefore = errors.length;
  for (const size of sizes) {
    await page.device(size);
    if (size === sizes[0]) check(await page.eval("matchMedia('(pointer: coarse) and (hover: none)').matches"), `a ${size} reports a coarse pointer and no hover`);
    for (const r of ROUTES) {
      if (!await open(page, r, `at ${size} size`)) continue;
      const problems = await audit(page, VIEWPORTS[size].touch);
      check(problems.length === 0, `${r[2]} at ${size} size${said(problems)}`);
      if (size === 'phone' && r[4]) await page.shot(r[4], { full: false });
    }
    if (size === 'phone') await gestures(page);
  }

  // An iPhone with a notch, upright and on its side: nothing under the status bar, the notch or the
  // home indicator.
  console.log('Safe areas (notch and home indicator)');
  const NOTCH = [['upright', 390, 844, { top: 47, bottom: 34, left: 0, right: 0 }], ['on its side', 844, 390, { top: 0, bottom: 21, left: 47, right: 47 }]];
  await page.device('phone');
  for (const [how, w, h, insets] of NOTCH) {
    await page.size(w, h, true);
    await page.send('Emulation.setSafeAreaInsetsOverride', { insets });
    await page.go(ROUTES[0][0]); await page.waitFor(`document.querySelector(${JSON.stringify(ROUTES[0][1])})`, 'the project list');
    const seen = await page.eval("(() => { const d = document.createElement('div'); d.style.cssText = 'position:fixed;padding:env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)'; document.body.append(d); const c = getComputedStyle(d); const v = [c.paddingTop, c.paddingRight, c.paddingBottom, c.paddingLeft].map(parseFloat); d.remove(); return v; })()");
    check(JSON.stringify(seen) === JSON.stringify([insets.top, insets.right, insets.bottom, insets.left]), `the browser applies the notch's insets ${how} (${seen.join(' ')})`);
    for (const r of [ROUTES[0], ROUTES[1], ROUTES[3]]) {
      if (!await open(page, r, `on a phone ${how}`)) continue;
      const problems = (await audit(page, true, insets)).filter((p) => /under the (notch|status bar|home indicator)/.test(p));
      check(problems.length === 0, `${r[2]} on a notched phone ${how}${said(problems)}`);
    }
  }
  await page.send('Emulation.setSafeAreaInsetsOverride', { insets: {} });
  check(errors.length === errorsBefore, `no uncaught page errors at any size${errors.length > errorsBefore ? `: ${errors[errorsBefore]}` : ''}`);
  await page.restore();
}
