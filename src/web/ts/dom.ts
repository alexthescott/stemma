// Tiny DOM helpers. Everything user-controlled goes through textContent /
// createTextNode, never innerHTML, so file names cannot inject markup.

// `style` takes an object of CSS properties, applied through the CSSOM. A style *attribute*
// would be silently dropped: the page's CSP is `style-src 'self'`.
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

// The stemma mark (tools/gen_icons.py): two masked layers, so it takes the theme ink and the
// user's highlight color like the rest of the UI.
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

export function fmtDate(ts: number) {
  return new Date(ts * 1000).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

export function fmtDuration(sec: number) {
  const s = Math.max(0, Math.round(sec));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

export const shortId = (id: string) => id.slice(0, 8);

// A "window": a ruled box with its title set into the top border, ┤ like this ├.
// The box-drawing ticks are decoration, hidden from screen readers.
/**
 * Takes a dialog out of the page once it closes, however it was closed (a button, Escape, a form),
 * then runs `then` once. Watches the `open` attribute rather than waiting for the "close" event:
 * Chrome 156 does not fire it for `dialog.close()`, which left closed dialogs in the page and
 * skipped what was meant to run then (aborting an unfinished upload, refreshing after a merge).
 */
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

export function windowBox(title: Kid, body: Kid, cls = '') {
  return h('section', { class: `win ${cls}`.trim() },
    h('div', { class: 'titlebar' },
      h('span', { class: 'title' },
        h('span', { class: 'tick', 'aria-hidden': 'true' }, '┤ '),
        title,
        h('span', { class: 'tick', 'aria-hidden': 'true' }, ' ├'))),
    h('div', { class: 'win-body' }, body));
}

// A strip of ordered dither, for edges and empty space. `density` is one of 6 12 25 50 75 88.
/** A row of links that switch between the sections of one page; the current one is marked. */
export function tabStrip(label: string, tabs: { href: string; label: string; current: boolean }[]) {
  return h('nav', { class: 'tabs', 'aria-label': label },
    tabs.map((t) => h('a', { href: t.href, class: 'tab', 'aria-current': t.current ? 'page' : null }, t.label)));
}

export function ditherBand(density = 25, cls = '') {
  return h('div', { class: `dz d${density} dither-band ${cls}`.trim(), 'aria-hidden': 'true' });
}

// A stable look per name (FNV-1a), so cards are recognisable at a glance.
export function nameHash(name: string) {
  let n = 0x811c9dc5;
  for (const ch of name) n = Math.imul(n ^ ch.codePointAt(0)!, 0x01000193) >>> 0;
  return n;
}
