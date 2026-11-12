// Profile pictures: a round avatar (the picture, or the person's initials when they have none),
// and the settings control to change or remove your own. The server stores one small square PNG
// per person and never the original photo.
import { h } from './dom.js';
import { sendFile, del, ApiError } from './api.js';
/** A round avatar for user `id` named `name`. Falls back to initials when there is no picture. */
export function avatar(id, name, size = 32) {
    const initials = h('span', { class: 'avatar-initials', 'aria-hidden': 'true' }, initialsOf(name));
    const wrap = h('span', { class: 'avatar', title: name, style: { width: `${size}px`, height: `${size}px` } }, initials);
    if (id == null)
        return wrap;
    const img = h('img', { alt: '', src: `/api/users/${id}/avatar`, loading: 'lazy', width: size, height: size });
    img.addEventListener('load', () => { wrap.replaceChildren(img); });
    img.addEventListener('error', () => { });
    return wrap;
}
export function initialsOf(name) {
    const parts = String(name || '?').trim().split(/[\s._-]+/).filter(Boolean);
    const letters = parts.length > 1 ? parts[0][0] + parts[parts.length - 1][0] : (parts[0] || '?').slice(0, 2);
    return letters.toUpperCase();
}
/** The settings control: preview, change picture, remove. `onChange` runs after a save or removal. */
export function avatarEditor(me, onChange) {
    const preview = avatar(me.id, me.user, 96);
    const error = h('p', { class: 'muted error', role: 'status' });
    const file = h('input', { type: 'file', accept: 'image/*', hidden: true, onchange: async () => {
            const f = file.files?.[0];
            file.value = '';
            if (!f)
                return;
            error.textContent = '';
            try {
                await sendFile('PUT', '/api/me/avatar', f);
                onChange?.();
            }
            catch (err) {
                error.textContent = err instanceof ApiError ? err.message : 'could not save that picture.';
            }
        } });
    const remove = h('button', { type: 'button', class: 'button small', onclick: async () => {
            error.textContent = '';
            try {
                await del('/api/me/avatar');
                onChange?.();
            }
            catch (err) {
                error.textContent = err instanceof ApiError ? err.message : 'could not remove the picture.';
            }
        } }, 'remove picture');
    return h('div', { class: 'avatar-editor' }, preview, h('div', null, h('button', { type: 'button', class: 'button', onclick: () => file.click() }, 'change picture'), ' ', remove, file, error, h('p', { class: 'muted' }, 'shown next to your name on this node. any photo works; it is cropped to a square.')));
}
