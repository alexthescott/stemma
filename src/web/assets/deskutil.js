import { h, clear } from './dom.js';
import { loadThumbnail } from './previews.js';
import { fileIconName } from './fileicons.js';
const MAC = /Mac|iPhone|iPad/.test(navigator.platform || '');
const MOD = MAC ? '⌘' : 'ctrl+';
export const KEYS = { open: '↵', rename: 'F2', del: MAC ? '⌫' : 'Del', copy: `${MOD}C`, cut: `${MOD}X`, paste: `${MOD}V`, dup: `${MOD}D`, info: `${MOD}I`, all: `${MOD}A`, undo: `${MOD}Z` };
/** Natural, case-insensitive name order ("track 2" before "track 10"). */
const extOf = (name) => (name.includes('.') ? name.split('.').pop().toLowerCase() : '');
const KIND_NAMES = { image: 'image', audio: 'audio', video: 'video', text: 'text', pdf: 'pdf' };
export function kindLabel(it) {
    if (it.isDir)
        return 'folder';
    if (KIND_NAMES[it.kind])
        return KIND_NAMES[it.kind];
    const ext = extOf(it.name);
    const glyph = fileIconName(it.kind, it.name);
    if (glyph === 'midi')
        return 'midi';
    if (glyph === 'session' || glyph === 'archive')
        return `${ext} ${glyph}`;
    return ext ? `${ext} file` : 'file';
}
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
// Thumbnails come back as they ended on a redraw. The server keeps a failure (424, e.g. an mp3 with
// no cover), so it is not asked again; a missed connection or a timeout is.
const known = new Map();
/** `quiet`: a failure is normal (no embedded art), so keep the icon as is. */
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
