// Profile pictures: a round avatar (the picture, or the person's initials when they have none),
// and the settings control to change or remove your own. The server stores one small square PNG
// per person and never the original photo.
import { h } from './dom.js';
import { sendFile, del, ApiError } from './api.js';
// Names already known to have no picture, so a long history by someone without one asks once.
const missing = new Set();
// Raised when your own picture changes, so this page fetches the new one instead of reusing the old.
let bust = 0;
/** A round avatar for the account `name`: its picture, or initials when there is none. */
export function avatar(name, size = 32) {
    const initials = h('span', { class: 'avatar-initials', 'aria-hidden': 'true' }, initialsOf(name));
    const wrap = h('span', { class: 'avatar', title: name, 'data-name': name, 'data-size': size, style: { width: `${size}px`, height: `${size}px`, fontSize: `${Math.max(9, Math.round(size * 0.4))}px` } }, initials);
    if (!name || missing.has(name))
        return wrap;
    const src = `/api/people/${encodeURIComponent(name)}/avatar${bust ? `?v=${bust}` : ''}`;
    const img = h('img', { alt: '', src, loading: 'lazy', decoding: 'async', width: size, height: size });
    // In the page from the start, over the initials: a lazy image outside the document never loads.
    img.addEventListener('load', () => { initials.remove(); });
    img.addEventListener('error', () => { missing.add(name); img.remove(); });
    wrap.append(img);
    return wrap;
}
/** `name` with their avatar in front, for lists and bylines. */
export function byline(name, size = 20) {
    return h('span', { class: 'byline' }, avatar(name, size), h('span', null, name));
}
export function initialsOf(name) {
    const parts = String(name || '?').trim().split(/[\s._-]+/).filter(Boolean);
    const letters = parts.length > 1 ? parts[0][0] + parts[parts.length - 1][0] : (parts[0] || '?').slice(0, 2);
    return letters.toUpperCase();
}
/** The settings control: preview, change picture, remove. `onChange` runs after a save or removal. */
export function avatarEditor(name, onChange) {
    // Every avatar of yours already on the page (the top bar included) is redrawn with the new one.
    const changed = () => {
        bust++;
        missing.delete(name);
        for (const old of document.querySelectorAll('.avatar[data-name]')) {
            if (old.dataset.name === name)
                old.replaceWith(avatar(name, Number(old.dataset.size) || 32));
        }
        onChange?.();
    };
    const preview = avatar(name, 96);
    const error = h('p', { class: 'muted error', role: 'status' });
    const file = h('input', { type: 'file', accept: 'image/*', hidden: true, onchange: async () => {
            const f = file.files?.[0];
            file.value = '';
            if (!f)
                return;
            error.textContent = '';
            try {
                await sendFile('PUT', '/api/me/avatar', f);
                changed();
            }
            catch (err) {
                error.textContent = err instanceof ApiError ? err.message : 'could not save that picture.';
            }
        } });
    const remove = h('button', { type: 'button', class: 'button small', onclick: async () => {
            error.textContent = '';
            try {
                await del('/api/me/avatar');
                changed();
            }
            catch (err) {
                error.textContent = err instanceof ApiError ? err.message : 'could not remove the picture.';
            }
        } }, 'remove picture');
    return h('div', { class: 'avatar-editor' }, preview, h('div', null, h('button', { type: 'button', class: 'button', onclick: () => file.click() }, 'change picture'), ' ', remove, file, error, h('p', { class: 'muted' }, 'shown next to your name on this node. any photo works; it is cropped to a square.')));
}
