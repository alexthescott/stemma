// Every main page at phone, tablet and desktop sizes (and, with --all-sizes, the smallest phone and
// a wide desktop): nothing runs off the side, no control hides under another, and on touch sizes
// every control is a 44x44 target (Apple's guideline) and no text field is small enough that iOS
// zooms the page when it gets focus. One check per page and size; a failure names the elements.
import { VIEWPORTS, allSizes, check, fullHistory, sleep } from './harness.mjs';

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

/** Controls whose size is set by the text they sit in or by a gesture they belong to, not by a
 *  tap: Apple's guideline is about buttons, and WCAG 2.5.8 exempts links inside a sentence. Each
 *  entry says why. Keep this short; a new entry needs a reason. */
const TARGET_EXEMPT = [
];

// Runs in the page. Returns a list of problems, each naming the element.
const AUDIT = (touch, exempt, insets = null) => `(() => {
  const touch = ${touch}, exempt = ${JSON.stringify(exempt)}, insets = ${JSON.stringify(insets)};
  const W = innerWidth, H = innerHeight, out = [];
  const name = (el) => {
    let s = el.tagName.toLowerCase();
    if (el.id) s += '#' + el.id;
    else if (el.classList.length) s += '.' + [...el.classList].slice(0, 2).join('.');
    const t = (el.getAttribute('aria-label') || el.textContent || el.value || '').trim().replace(/\\s+/g, ' ').slice(0, 24);
    return t ? s + ' "' + t + '"' : s;
  };
  const shown = (el) => {
    // checkVisibility also sees through a closed <details>, whose contents keep their boxes.
    if (!el.checkVisibility({ contentVisibilityAuto: true, opacityProperty: true, visibilityProperty: true })) return false;
    const r = el.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return false; // visually hidden (sr-only, a file input behind its label)
    for (let a = el; a; a = a.parentElement) { const c = getComputedStyle(a); if (+c.opacity === 0 || c.clipPath === 'inset(50%)' || c.clip === 'rect(0px, 0px, 0px, 0px)') return false; }
    return true;
  };
  const fixedOf = (el) => { for (let a = el; a && a !== document.body; a = a.parentElement) { const p = getComputedStyle(a).position; if (p === 'fixed' || p === 'sticky') return a; } return null; };
  /** Inside something that scrolls or clips sideways on purpose (a table wrapper, a strip). */
  const clipped = (el) => { for (let a = el.parentElement; a && a !== document.body; a = a.parentElement) { const ox = getComputedStyle(a).overflowX; if (ox !== 'visible') return a; } return null; };

  // 1. Nothing runs off the right edge of the page.
  if (document.documentElement.scrollWidth > W + 1) out.push('the page scrolls sideways (' + document.documentElement.scrollWidth + 'px wide)');
  const wide = [];
  for (const el of document.body.querySelectorAll('*')) {
    if (!shown(el) || clipped(el)) continue;
    const r = el.getBoundingClientRect();
    if (r.right > W + 1 || r.left < -1) wide.push(el);
  }
  // Name the outermost ones: their children overflow because they do.
  for (const el of wide.filter((e) => !wide.some((o) => o !== e && o.contains(e))).slice(0, 4)) out.push('past the edge: ' + name(el) + ' (' + Math.round(el.getBoundingClientRect().left) + '..' + Math.round(el.getBoundingClientRect().right) + 'px of ' + W + ')');

  const controls = [...document.querySelectorAll('button, a[href], [role=button], [role=menuitem], [role=tab], input:not([type=hidden]), select, textarea, summary')]
    .filter((el) => shown(el) && !el.closest('[inert], [aria-hidden=true]'));

  // 2. Every control in view is on top where it is drawn: nothing fixed or overlapping covers it.
  for (const el of controls) {
    const r = el.getBoundingClientRect();
    const x = r.left + r.width / 2, y = r.top + r.height / 2;
    if (x < 0 || y < 0 || x >= W || y >= H) continue;
    const hit = document.elementFromPoint(x, y);
    if (!hit || el.contains(hit) || hit.contains(el) || (el.labels && [...el.labels].some((l) => l.contains(hit)))) continue;
    const lbl = el.closest('label'); if (lbl && lbl.contains(hit)) continue;
    // Under a fixed bar (top bar, now-playing dock) is fine while scrolling moves it out: count it
    // only at the end of the page the bar can't be scrolled away from (the top for a top bar, the
    // bottom for a bottom one).
    const bar = fixedOf(hit);
    if (bar && !fixedOf(el)) {
      const atTop = scrollY <= 0, atEnd = scrollY + H >= document.documentElement.scrollHeight - 1;
      if (!((y < H / 2 && atTop) || (y >= H / 2 && atEnd))) continue;
    }
    out.push('covered: ' + name(el) + ' is under ' + name(bar || hit));
  }

  // 2b. With a notch and home indicator (safe-area insets), no control sits under them: none at the
  // sides, and none in a fixed bar at the top or bottom (the page itself scrolls out from there).
  if (insets) {
    for (const el of controls) {
      const r = el.getBoundingClientRect();
      if (r.left < insets.left - 0.5 || r.right > W - insets.right + 0.5) out.push('under the notch at the side: ' + name(el) + ' (' + Math.round(r.left) + '..' + Math.round(r.right) + 'px)');
      else if (fixedOf(el) && (r.top < insets.top - 0.5 || r.bottom > H - insets.bottom + 0.5)) out.push('under the ' + (r.top < insets.top ? 'status bar' : 'home indicator') + ': ' + name(el));
    }
  }

  if (touch) {
    // 3. 44x44 targets. A checkbox or radio counts its label, the thing a finger actually taps.
    const small = [];
    for (const el of controls) {
      if (exempt.some((s) => el.matches(s))) continue;
      if (el.tagName === 'A' && getComputedStyle(el).display === 'inline' && el.parentElement && el.parentElement.textContent.trim().length > el.textContent.trim().length + 2) continue; // a link in a sentence
      const box = (el.type === 'checkbox' || el.type === 'radio') && el.closest('label') ? el.closest('label') : el;
      const r = box.getBoundingClientRect();
      if (r.width < 43.5 || r.height < 43.5) small.push(name(el) + ' ' + Math.round(r.width) + 'x' + Math.round(r.height));
    }
    if (small.length) out.push(small.length + ' small target(s): ' + small.slice(0, ${process.env.LAYOUT_ALL ? 999 : 6}).join(', ') + (small.length > ${process.env.LAYOUT_ALL ? 999 : 6} ? ', ...' : ''));
    // 4. iOS zooms in on a text field with a font under 16px when it gets focus.
    for (const el of controls) {
      if (!/^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) || /^(checkbox|radio|range|button|submit|file|color)$/.test(el.type)) continue;
      const fs = parseFloat(getComputedStyle(el).fontSize);
      if (fs < 16) out.push('zooms on focus (font ' + fs + 'px): ' + name(el));
    }
  }
  return out;
})()`;

/** Opens a route and waits for it; false (with a failed check) if it never came. */
async function open(page, [route, ready, label, then], where) {
  await page.go(route);
  try { await page.waitFor(`document.querySelector(${JSON.stringify(ready)})`, label); await page.settled(); if (then) await then(page); }
  catch (e) { check(false, `${label} opens ${where}: ${String(e.message).split('\n')[0]}`); return false; }
  await sleep(250);
  return true;
}

/** Audits the page at the top, then scrolled to the end: fixed bars cover different things at each. */
async function audit(page, touch, insets) {
  const top = await page.eval(AUDIT(touch, TARGET_EXEMPT, insets));
  await page.eval('window.scrollTo(0, document.documentElement.scrollHeight)'); await sleep(150);
  const end = (await page.eval(AUDIT(touch, TARGET_EXEMPT, insets))).filter((p) => !top.includes(p));
  await page.eval('window.scrollTo(0, 0)');
  return [...top, ...end.map((p) => `(scrolled down) ${p}`)];
}
const said = (problems) => problems.length ? ':\n       ' + problems.join('\n       ') : '';

/** Touch on the file desktop: a tap opens, a long press is the right-click. */
async function gestures(page) {
  await open(page, ROUTES[1], 'for touch');
  const at = await page.eval("(() => { const el = document.querySelector('.desktop .item[data-path=\"stems\"]'); el.scrollIntoView({ block: 'center' }); const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()");
  const touch = (type, pts) => page.send('Input.dispatchTouchEvent', { type, touchPoints: pts });
  await touch('touchStart', [at]); await sleep(800); await touch('touchEnd', []);
  await page.waitFor("[...document.querySelectorAll('.ctx-item')].some((e) => e.checkVisibility())", 'the menu after a long press', 3000).catch(() => {});
  check(await page.eval("[...document.querySelectorAll('.ctx-item')].some((e) => e.checkVisibility())"), 'a long press on a file opens its menu, and lifting the finger chooses nothing from it');
  await page.eval("document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))"); await sleep(200);
  check(await page.eval("![...document.querySelectorAll('.ctx-item')].some((e) => e.checkVisibility())"), 'Escape closes the menu a long press opened');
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
