// Small helpers shared by the file desktop and its menus and dialogs.
import { h, clear } from './dom.js';
import { loadThumbnail } from './previews.js';
const MAC = /Mac|iPhone|iPad/.test(navigator.platform || '');
const MOD = MAC ? '⌘' : 'Ctrl+';
/** Shortcut labels shown in menus and tooltips. */
export const KEYS = { open: '↵', rename: 'F2', del: MAC ? '⌫' : 'Del', copy: `${MOD}C`, cut: `${MOD}X`, paste: `${MOD}V`, dup: `${MOD}D`, info: `${MOD}I`, all: `${MOD}A`, undo: `${MOD}Z` };
/** Natural, case-insensitive name order ("track 2" before "track 10"). */
export const byName = (a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });
const extOf = (name) => (name.includes('.') ? name.split('.').pop().toLowerCase() : '');
const KIND_NAMES = { image: 'image', audio: 'audio', video: 'video', text: 'text', pdf: 'pdf' };
/** "folder", "audio", "pdf file", ... for an item `{ name, isDir, kind }`. */
export const kindLabel = (it) => (it.isDir ? 'folder' : (KIND_NAMES[it.kind] || (extOf(it.name) ? `${extOf(it.name)} file` : 'file')));
export const plural = (n, w) => `${n} ${w}${n === 1 ? '' : 's'}`;
/** A one-line status message that hides itself: after 3.5 s, or 7 s when it reports a problem. */
export function flashMessage() {
    const el = h('p', { class: 'flash', role: 'status', 'aria-live': 'polite', hidden: true });
    let timer = 0;
    const flash = (text, bad = false) => {
        el.textContent = text;
        el.classList.toggle('bad', bad);
        el.hidden = !text;
        clearTimeout(timer);
        if (text)
            timer = setTimeout(() => { el.hidden = true; }, bad ? 7000 : 3500);
    };
    return { el, flash };
}
// How each thumbnail this page has already asked for ended. Opening a file redraws the whole page,
// and these go straight back as they were (the image from the browser's cache) instead of each
// loading again behind the dither. A preview URL names one version's file, and the server keeps a
// failure (424, e.g. an mp3 with no cover art), so asking again would give the same answer. A missed
// connection or a timeout is not kept: the next redraw asks again.
const known = new Map();
/** Loads an image thumbnail into `thumb` once it scrolls into view. `quiet`: a failure is normal (no embedded art), so keep the icon as is. */
export function lazyThumbnail(thumb, url, { quiet = false } = {}) {
    const ended = known.get(url);
    if (ended === 'ready') {
        clear(thumb);
        thumb.append(h('img', { alt: '', class: 'thumb-img', draggable: 'false', src: url }));
    }
    else if (ended === 'failed' && !quiet)
        thumb.classList.add('failed');
    if (ended)
        return;
    const observer = new IntersectionObserver((seen) => {
        if (!seen.some((i) => i.isIntersecting))
            return;
        observer.disconnect();
        const img = h('img', { alt: '', class: 'thumb-img', draggable: 'false' });
        loadThumbnail(img, url, (state, final) => {
            if (final)
                known.set(url, state);
            if (state === 'ready') {
                clear(thumb);
                thumb.classList.remove('pending');
                img.classList.add('arrive');
                thumb.append(img);
            }
            else if (state === 'pending')
                thumb.classList.add('pending');
            else {
                thumb.classList.remove('pending');
                if (state === 'failed' && !quiet)
                    thumb.classList.add('failed');
            }
        });
    });
    observer.observe(thumb);
}
