// What a page must not do at a given size: run off the side or out of its frame, hide a control under
// another, or (on touch sizes) have a control too small to tap. layout.mjs runs it on the main pages;
// phoneFits() runs it on whatever a scenario has on screen.
import { args, PHONES, check, sleep } from './harness.mjs';

/** Controls whose size is set by the text they sit in or by a gesture they belong to, not by a
 *  tap: Apple's guideline is about buttons, and WCAG 2.5.8 exempts links inside a sentence. Each
 *  entry says why. Keep this short; a new entry needs a reason. */
const TARGET_EXEMPT = [
];

// Runs in the page. Returns a list of problems, each naming the element.
const AUDIT = (width, touch, exempt, insets = null) => `(() => {
  const touch = ${touch}, exempt = ${JSON.stringify(exempt)}, insets = ${JSON.stringify(insets)};
  // The width the page was given, not innerWidth: a phone browser zooms out to fit a page that is too
  // wide, innerWidth grows with it, and the page then looks as if it fits.
  const W = ${width}, H = innerHeight, out = [];
  // Behind an open dialog the page can't be used, so only the dialog is looked at.
  const root = [...document.querySelectorAll('dialog[open]')].filter((d) => d.matches(':modal')).pop() || document.body;
  const within = (sel) => [...(root === document.body ? [] : [root]), ...root.querySelectorAll(sel)];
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
  const fixedOf = (el) => { for (let a = el; a && a !== root && a !== document.body; a = a.parentElement) { const p = getComputedStyle(a).position; if (p === 'fixed' || p === 'sticky') return a; } return null; };
  /** Inside something that scrolls or clips sideways on purpose (a table wrapper, a strip). */
  const clipped = (el) => { for (let a = el.parentElement; a && a !== document.body; a = a.parentElement) { const ox = getComputedStyle(a).overflowX; if (ox !== 'visible') return a; } return null; };

  // 1. Nothing runs off the right edge of the page.
  if (root === document.body && document.documentElement.scrollWidth > W + 1) out.push('the page scrolls sideways (' + document.documentElement.scrollWidth + 'px wide)');
  const wide = [];
  for (const el of within('*')) {
    if (!shown(el) || clipped(el)) continue;
    const r = el.getBoundingClientRect();
    if (r.right > W + 1 || r.left < -1) wide.push(el);
  }
  // Name the outermost ones: their children overflow because they do.
  for (const el of wide.filter((e) => !wide.some((o) => o !== e && o.contains(e))).slice(0, 4)) out.push('past the edge: ' + name(el) + ' (' + Math.round(el.getBoundingClientRect().left) + '..' + Math.round(el.getBoundingClientRect().right) + 'px of ' + W + ')');

  // 1b. Nothing crosses the side of the box drawn around it (a window, a dialog, any bordered box).
  // Something placed over the page on purpose (a menu, a badge: absolute or fixed) may.
  const crossing = [];
  for (const el of within('*')) {
    if (!shown(el)) continue;
    const r = el.getBoundingClientRect();
    for (let a = el, placed = false; !placed && a.parentElement && a.parentElement !== document.body; a = a.parentElement) {
      const p = a.parentElement, c = getComputedStyle(p);
      placed = /absolute|fixed/.test(getComputedStyle(a).position);
      if (placed || (c.overflowX !== 'visible' && c.display !== 'inline')) break;
      if (c.display === 'inline' || parseFloat(c.borderRightWidth) === 0 || c.borderRightStyle === 'none') continue;
      const b = p.getBoundingClientRect();
      if (r.right > b.right + 1 || r.left < b.left - 1) { crossing.push([el, p, Math.round(Math.max(r.right - b.right, b.left - r.left))]); break; }
    }
  }
  for (const [el, box, by] of crossing.filter(([e]) => !crossing.some(([o]) => o !== e && o.contains(e))).slice(0, 4)) out.push('out of its frame by ' + by + 'px: ' + name(el) + ' in ' + name(box));
  // A dialog scrolls by itself, so what is too wide for it hides instead of sticking out.
  for (const d of document.querySelectorAll('dialog[open]')) if (d.scrollWidth > d.clientWidth + 1) out.push('scrolls sideways by ' + (d.scrollWidth - d.clientWidth) + 'px: ' + name(d));

  const controls = [...root.querySelectorAll('button, a[href], [role=button], [role=menuitem], [role=tab], input:not([type=hidden]), select, textarea, summary')]
    .filter((el) => shown(el) && !el.closest('[inert], [aria-hidden=true]'));

  // 1c. No control is cut off by a box that hides what does not fit.
  for (const el of controls) {
    const box = clipped(el);
    if (!box) continue;
    const r = el.getBoundingClientRect(), b = box.getBoundingClientRect();
    // A box that scrolls can still be scrolled right, but never to what hangs out on its left.
    const right = /hidden|clip/.test(getComputedStyle(box).overflowX) && r.right > b.right + 1;
    if (right || (r.left < b.left - 1 && box.scrollLeft === 0)) out.push('cut off: ' + name(el) + ' by ' + name(box));
  }

  // 1d. A bar drawn in characters shows its whole line, percentage included.
  for (const el of root.querySelectorAll('.ascii-bar')) if (shown(el) && el.scrollWidth > el.clientWidth + 1) out.push('cut off by ' + (el.scrollWidth - el.clientWidth) + 'px: ' + name(el));

  // 2. Every control in view is on top where it is drawn: nothing fixed or overlapping covers it.
  for (const el of controls) {
    const r = el.getBoundingClientRect();
    const x = r.left + r.width / 2, y = r.top + r.height / 2;
    if (x < 0 || y < 0 || x >= innerWidth || y >= H) continue;
    const hit = document.elementFromPoint(x, y);
    if (hit && hit.closest('.ctx-menu') && !el.closest('.ctx-menu')) continue; // an open menu covers what it was opened from
    if (!hit || el.contains(hit) || hit.contains(el) || (el.labels && [...el.labels].some((l) => l.contains(hit)))) continue;
    const lbl = el.closest('label'); if (lbl && lbl.contains(hit)) continue;
    // Under a fixed bar (top bar, now-playing dock) is fine while scrolling moves it out: count it
    // only at the end of the page the bar can't be scrolled away from (the top for a top bar, the
    // bottom for a bottom one).
    const bar = fixedOf(hit);
    if (bar && !fixedOf(el)) {
      const sc = root === document.body ? document.documentElement : root;
      const atTop = sc.scrollTop <= 0, atEnd = sc.scrollTop + sc.clientHeight >= sc.scrollHeight - 1;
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

/** Audits the page at the top, then scrolled to the end (an open dialog too): fixed bars cover different things at each. */
export async function audit(page, touch, insets) {
  const top = await page.eval(AUDIT(page.width, touch, TARGET_EXEMPT, insets));
  if (await page.eval("!!document.querySelector('.ctx-menu')")) return top; // scrolling would close the menu
  const scroll = (y) => page.eval(`[document.documentElement, ...document.querySelectorAll('dialog[open]')].forEach((e) => { e.scrollTop = ${y}; })`);
  await scroll(1e6); await sleep(150);
  const end = (await page.eval(AUDIT(page.width, touch, TARGET_EXEMPT, insets))).filter((p) => !top.includes(p));
  await scroll(0);
  return [...top, ...end.map((p) => `(scrolled down) ${p}`)];
}
export const said = (problems) => problems.length ? ':\n       ' + problems.join('\n       ') : '';


/** `--look <dir>`: a picture of every screen phoneFits() checks, to look through by eye. */
const lookDir = args.includes('--look') ? args[args.indexOf('--look') + 1] : null;

/** Audits what is on screen now, a page or an open dialog, at each phone width. Leaves desktop size. */
export async function phoneFits(page, label, widths = PHONES) {
  for (const size of widths) {
    await page.device(size);
    await sleep(200);
    const open = await page.eval("!!document.querySelector('.ctx-menu')");
    const problems = await audit(page, true);
    if (open && !await page.eval("!!document.querySelector('.ctx-menu')")) problems.push('the menu closed before it was checked');
    check(problems.length === 0, `${label} on a ${page.width}px phone${said(problems)}`);
    if (lookDir) await page.shot(`${label.replace(/[^a-z0-9]+/gi, '-')}-${page.width}.png`, { full: !await page.eval("!!document.querySelector('dialog[open], .ctx-menu')"), dir: lookDir });
  }
  await page.restore();
}
