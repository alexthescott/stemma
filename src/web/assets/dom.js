import { errorText } from './util.js';
export function h(tag, attrs, ...kids) {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
        if (v == null || v === false)
            continue;
        if (k === 'class')
            el.className = v;
        else if (k === 'style')
            applyStyle(el, v);
        else if (k.startsWith('on'))
            el.addEventListener(k.slice(2).toLowerCase(), v);
        else
            el.setAttribute(k, v === true ? '' : v);
    }
    for (const kid of kids.flat(Infinity)) {
        if (kid == null || kid === false)
            continue;
        el.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
    }
    return el;
}
function applyStyle(el, props) {
    if (typeof props !== 'object')
        throw new TypeError('h(): style must be an object; the CSP drops style attributes');
    Object.assign(el.style, props);
}
export function logoMark(cls = '') {
    return h('span', { class: `logo ${cls}`.trim(), 'aria-hidden': 'true' }, h('span', { class: 'logo-ink' }), h('span', { class: 'logo-sig' }));
}
export function clear(el) {
    while (el.firstChild)
        el.removeChild(el.firstChild);
}
export function fmtBytes(n) {
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    let v = n, i = 0;
    while (v >= 1000 && i < units.length - 1) {
        v /= 1000;
        i++;
    }
    if (i === 0)
        return `${n} B`;
    return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}
const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];
export function fmtDay(ts, now = Date.now() / 1000) {
    const d = new Date(ts * 1000);
    const year = d.getFullYear() === new Date(now * 1000).getFullYear() ? '' : ` ${d.getFullYear()}`;
    return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`;
}
export function fmtTime(ts, { seconds = false } = {}) {
    return new Date(ts * 1000)
        .toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', ...(seconds ? { second: '2-digit' } : {}) })
        .replace(/\s+/g, ' ').toLowerCase();
}
export function fmtDate(ts, now = Date.now() / 1000) {
    return `${fmtDay(ts, now)}, ${fmtTime(ts)}`;
}
export function fmtDuration(sec) {
    const s = Math.max(0, Math.round(sec));
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}
export const shortId = (id) => id.slice(0, 8);
export const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
export const basename = (p) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p;
export const byName = (a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });
export function whenClosed(dialog, then = () => { }) {
    let done = false;
    const finish = () => {
        if (done)
            return;
        done = true;
        watch.disconnect();
        dialog.remove();
        void then();
    };
    let opened = dialog.open;
    const watch = new MutationObserver(() => {
        if (dialog.open)
            opened = true;
        else if (opened)
            finish();
    });
    watch.observe(dialog, { attributes: true, attributeFilter: ['open'] });
    dialog.addEventListener('close', finish);
}
export function windowBox(title, body, cls = '') {
    return h('section', { class: `win ${cls}`.trim() }, h('div', { class: 'titlebar' }, h('span', { class: 'title' }, h('span', { class: 'tick', 'aria-hidden': 'true' }, '┤ '), title, h('span', { class: 'tick', 'aria-hidden': 'true' }, ' ├'))), h('div', { class: 'win-body' }, body));
}
export function tabStrip(label, tabs) {
    return h('nav', { class: 'tabs', 'aria-label': label }, tabs.map((t) => h('a', { href: t.href, class: 'tab', 'aria-current': t.current ? 'page' : null }, t.label)));
}
export function ditherBand(density = 25, cls = '') {
    return h('div', { class: `dz d${density} dither-band ${cls}`.trim(), 'aria-hidden': 'true' });
}
export function nameHash(name) {
    let n = 0x811c9dc5;
    for (const ch of name)
        n = Math.imul(n ^ ch.codePointAt(0), 0x01000193) >>> 0;
    return n;
}
export function openDialog(dialog, then) {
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
export function keepFocusIn(layer) {
    layer.addEventListener('keydown', (e) => {
        if (e.key !== 'Tab')
            return;
        const stops = [...layer.querySelectorAll('a[href], button, input, select, textarea, [tabindex="0"]')]
            .filter((el) => !el.disabled && el.getClientRects().length > 0);
        if (!stops.length)
            return;
        const last = stops[stops.length - 1];
        const at = document.activeElement;
        if (e.shiftKey ? at === stops[0] : at === last) {
            e.preventDefault();
            (e.shiftKey ? last : stops[0]).focus();
        }
    });
}
export function hold(el) {
    const held = document.activeElement === el;
    el.disabled = true;
    return () => {
        el.disabled = false;
        if (held && document.activeElement === document.body)
            el.focus();
    };
}
export async function act(btn, errBox, work) {
    const release = hold(btn);
    errBox.textContent = '';
    try {
        await work();
    }
    catch (e) {
        errBox.textContent = errorText(e);
    }
    finally {
        release();
    }
}
export function keepFocus(old, el) {
    if (!el || !old.contains(el))
        return () => false;
    const name = (e) => e.getAttribute('aria-label') || e.textContent?.trim() || '';
    const project = (e) => e.closest('[data-project]')?.dataset.project;
    const same = (root) => [...root.querySelectorAll(el.tagName)]
        .filter((e) => name(e) === name(el) && project(e) === project(el));
    const nth = same(old).indexOf(el);
    return (next) => {
        const to = same(next)[nth];
        to?.focus({ preventScroll: true });
        return !!to && document.activeElement === to;
    };
}
