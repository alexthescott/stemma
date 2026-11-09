// Small helpers shared by the file desktop and its menus and dialogs.
import { h, clear } from './dom.js';
import { loadThumbnail } from './previews.js';
const MAC = /Mac|iPhone|iPad/.test(navigator.platform || '');
const MOD = MAC ? '⌘' : 'Ctrl+';
/** Shortcut labels shown in menus and tooltips. */
export const KEYS = { open: '↵', rename: 'F2', del: MAC ? '⌫' : 'Del', copy: `${MOD}C`, cut: `${MOD}X`, paste: `${MOD}V`, dup: `${MOD}D`, info: `${MOD}I`, all: `${MOD}A`, undo: `${MOD}Z` };
/** A remembered choice, if it is one of `allowed`; storage may be blocked. */
export const pref = (key, fallback, allowed) => {
    try {
        const v = localStorage.getItem(key);
        return allowed.includes(v) ? v : fallback;
    }
    catch {
        return fallback;
    }
};
export const setPref = (key, v) => { try {
    localStorage.setItem(key, v);
}
catch { /* blocked */ } };
/** Natural, case-insensitive name order ("track 2" before "track 10"). */
export const byName = (a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });
const extOf = (name) => (name.includes('.') ? name.split('.').pop().toLowerCase() : '');
const KIND_NAMES = { image: 'image', audio: 'audio', video: 'video', text: 'text', pdf: 'pdf' };
/** "folder", "audio", "pdf file", ... for an item `{ name, isDir, kind }`. */
export const kindLabel = (it) => (it.isDir ? 'folder' : (KIND_NAMES[it.kind] || (extOf(it.name) ? `${extOf(it.name)} file` : 'file')));
export const plural = (n, w) => `${n} ${w}${n === 1 ? '' : 's'}`;
/** Loads an image thumbnail into `thumb` once it scrolls into view. `quiet`: a failure is normal (no embedded art), so keep the icon as is. */
export function lazyThumbnail(thumb, url, { quiet = false } = {}) {
    const observer = new IntersectionObserver((seen) => {
        if (!seen.some((i) => i.isIntersecting))
            return;
        observer.disconnect();
        const img = h('img', { alt: '', class: 'thumb-img', draggable: 'false' });
        loadThumbnail(img, url, (state) => {
            if (state === 'ready') {
                clear(thumb);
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
