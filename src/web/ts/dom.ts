// Tiny DOM helpers. Everything user-controlled goes through textContent /
// createTextNode, never innerHTML, so file names cannot inject markup.

import { errorText } from './util.js';

// `style` goes through the CSSOM: a style attribute would be silently dropped under the CSP
// `style-src 'self'`.
export type AttrValue = string | number | boolean | null | undefined | Partial<CSSStyleDeclaration> | ((event: any) => unknown);
export type Attrs = Record<string, AttrValue>;
export type Kid = Node | string | number | boolean | null | undefined | Kid[];

export function h<K extends keyof HTMLElementTagNameMap>(tag: K, attrs?: Attrs | null, ...kids: Kid[]): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v as string;
    else if (k === 'style') applyStyle(el, v as Partial<CSSStyleDeclaration>);
    else if (k.startsWith('on')) el.addEventListener(k.slice(2).toLowerCase(), v as EventListener);
    else el.setAttribute(k, v === true ? '' : v as string);
  }
  for (const kid of (kids as any[]).flat(Infinity) as Exclude<Kid, Kid[]>[]) {
    if (kid == null || kid === false) continue;
    el.append((kid as Node).nodeType ? kid as Node : document.createTextNode(String(kid)));
  }
  return el;
}

function applyStyle(el: HTMLElement, props: Partial<CSSStyleDeclaration>) {
  if (typeof props !== 'object') throw new TypeError('h(): style must be an object; the CSP drops style attributes');
  Object.assign(el.style, props);
}

// Two masked layers (tools/gen_icons.py), so it takes the theme ink and highlight color.
export function logoMark(cls = '') {
  return h('span', { class: `logo ${cls}`.trim(), 'aria-hidden': 'true' },
    h('span', { class: 'logo-ink' }), h('span', { class: 'logo-sig' }));
}

export function clear(el: Element) {
  while (el.firstChild) el.removeChild(el.firstChild);
}

// Sizes the way drives are sold (1 GB = 1,000,000,000 bytes), matching the limit the server
// enforces and every size the command line and the tray print.
export function fmtBytes(n: number) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n, i = 0;
  while (v >= 1000 && i < units.length - 1) { v /= 1000; i++; }
  if (i === 0) return `${n} B`;
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

// One way of writing dates everywhere, lowercase like the rest of the copy: "20 dec", "20 dec 2025",
// "20 dec, 11:31 am". Pure apart from the clock, so the file list's tests run them under Node.
const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];

/** The day, with the year only when it isn't this one. */
export function fmtDay(ts: number, now = Date.now() / 1000) {
  const d = new Date(ts * 1000);
  const year = d.getFullYear() === new Date(now * 1000).getFullYear() ? '' : ` ${d.getFullYear()}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`;
}

/** The time of day in the reader's 12 or 24 hour habit: "11:31 am" or "11:31". */
export function fmtTime(ts: number, { seconds = false } = {}) {
  return new Date(ts * 1000)
    .toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', ...(seconds ? { second: '2-digit' } : {}) })
    .replace(/\s+/g, ' ').toLowerCase();
}

export function fmtDate(ts: number, now = Date.now() / 1000) {
  return `${fmtDay(ts, now)}, ${fmtTime(ts)}`;
}

export function fmtDuration(sec: number) {
  const s = Math.max(0, Math.round(sec));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

export const shortId = (id: string) => id.slice(0, 8);
/** "1 file", "3 files"; `many` for words that don't just take an s. */
export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
/** The last part of a path, either slash, ignoring a trailing one. */
export const basename = (p: string) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p;
/** Names as a person sorts them: numbers by value, case ignored. */
export const byName = (a: string, b: string) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });

/** Watches the `open` attribute rather than the "close" event: Chrome 156 does not fire it for
  *  `dialog.close()`. Runs `then` once. */
export function whenClosed(dialog: HTMLDialogElement, then: () => unknown = () => {}) {
  let done = false;
  const finish = () => {
    if (done) return;
    done = true;
    watch.disconnect();
    dialog.remove();
    void then();
  };
  // Only once it has been open: a dialog is made closed, then shown.
  let opened = dialog.open;
  const watch = new MutationObserver(() => {
    if (dialog.open) opened = true;
    else if (opened) finish();
  });
  watch.observe(dialog, { attributes: true, attributeFilter: ['open'] });
  dialog.addEventListener('close', finish);
}

// The box-drawing ticks around the title are decoration, hidden from screen readers.
export function windowBox(title: Kid, body: Kid, cls = '') {
  return h('section', { class: `win ${cls}`.trim() },
    h('div', { class: 'titlebar' },
      h('span', { class: 'title' },
        h('span', { class: 'tick', 'aria-hidden': 'true' }, '┤ '),
        title,
        h('span', { class: 'tick', 'aria-hidden': 'true' }, ' ├'))),
    h('div', { class: 'win-body' }, body));
}

export function tabStrip(label: string, tabs: { href: string; label: string; current: boolean }[]) {
  return h('nav', { class: 'tabs', 'aria-label': label },
    tabs.map((t) => h('a', { href: t.href, class: 'tab', 'aria-current': t.current ? 'page' : null }, t.label)));
}

// A strip of ordered dither, for edges and empty space. `density` is one of 6 12 25 50 75 88.
export function ditherBand(density = 25, cls = '') {
  return h('div', { class: `dz d${density} dither-band ${cls}`.trim(), 'aria-hidden': 'true' });
}

// A stable look per name (FNV-1a), so cards are recognisable at a glance.
export function nameHash(name: string) {
  let n = 0x811c9dc5;
  for (const ch of name) n = Math.imul(n ^ ch.codePointAt(0)!, 0x01000193) >>> 0;
  return n;
}

/** Shows `dialog` over the page, named by its heading, and takes it out of the page once closed. */
export function openDialog(dialog: HTMLDialogElement, then?: () => unknown) {
  const title = dialog.querySelector('h2');
  if (title && !dialog.hasAttribute('aria-label')) {
    title.id ||= `dialog-title-${++dialogs}`;
    dialog.setAttribute('aria-labelledby', title.id);
  }
  whenClosed(dialog, then);
  document.body.append(dialog);
  dialog.showModal();
}
let dialogs = 0;

/** Keeps Tab inside a layer that is not a `<dialog>` (those do it themselves). */
export function keepFocusIn(layer: HTMLElement) {
  layer.addEventListener('keydown', (e) => {
    if (e.key !== 'Tab') return;
    const stops = [...layer.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, [tabindex="0"]')]
      .filter((el) => !(el as HTMLButtonElement).disabled && el.getClientRects().length > 0);
    if (!stops.length) return;
    const last = stops[stops.length - 1];
    const at = document.activeElement;
    if (e.shiftKey ? at === stops[0] : at === last) { e.preventDefault(); (e.shiftKey ? last : stops[0]).focus(); }
  });
}

/** Disables a control while its work runs. The function returned enables it again and gives it back
 *  the focus that disabling dropped to the page, unless the person has moved on. */
export function hold(el: HTMLButtonElement | HTMLInputElement) {
  const held = document.activeElement === el;
  el.disabled = true;
  return () => {
    el.disabled = false;
    if (held && document.activeElement === document.body) el.focus();
  };
}

/** Runs `work` for a button: held while it runs, the old error cleared, a new one shown. */
export async function act(btn: HTMLButtonElement, errBox: HTMLElement, work: () => Promise<unknown>) {
  const release = hold(btn);
  errBox.textContent = '';
  try { await work(); } catch (e) { errBox.textContent = errorText(e); } finally { release(); }
}

/** For a page that redraws itself: notes which control in `old` has the keyboard, and returns a
 *  function that gives it to the same control in the new page. False when there is no such control. */
export function keepFocus(old: HTMLElement, el: Element | null) {
  if (!el || !old.contains(el)) return () => false;
  const name = (e: Element) => e.getAttribute('aria-label') || e.textContent?.trim() || '';
  const project = (e: Element) => e.closest<HTMLElement>('[data-project]')?.dataset.project;
  const same = (root: HTMLElement) => [...root.querySelectorAll<HTMLElement>(el.tagName)]
    .filter((e) => name(e) === name(el) && project(e) === project(el));
  const nth = same(old).indexOf(el as HTMLElement);
  return (next: HTMLElement) => {
    const to = same(next)[nth];
    to?.focus({ preventScroll: true });
    return !!to && document.activeElement === to;
  };
}
