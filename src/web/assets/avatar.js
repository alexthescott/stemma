import { h } from './dom.js';
import { sendFile, del } from './api.js';
import { errorText } from './util.js';
const missing = new Set();
let bust = 0;
export function avatar(name, size = 32) {
    const initials = h('span', { class: 'avatar-initials', 'aria-hidden': 'true' }, initialsOf(name));
    const wrap = h('span', { class: 'avatar', title: name, 'data-name': name, 'data-size': size, style: { width: `${size}px`, height: `${size}px`, fontSize: `${Math.max(9, Math.round(size * 0.4))}px` } }, initials);
    if (!name || missing.has(name))
        return wrap;
    const src = `/api/people/${encodeURIComponent(name)}/avatar${bust ? `?v=${bust}` : ''}`;
    const img = h('img', { alt: '', src, loading: 'lazy', decoding: 'async', width: size, height: size });
    img.addEventListener('load', () => { initials.remove(); });
    img.addEventListener('error', () => { missing.add(name); img.remove(); });
    wrap.append(img);
    return wrap;
}
export function byline(name, size = 20) {
    return h('span', { class: 'byline' }, avatar(name, size), h('span', null, name));
}
export function initialsOf(name) {
    const parts = String(name || '?').trim().split(/[\s._-]+/).filter(Boolean);
    const letters = parts.length > 1 ? parts[0][0] + parts[parts.length - 1][0] : (parts[0] || '?').slice(0, 2);
    return letters.toUpperCase();
}
export function avatarEditor(name, onChange) {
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
                error.textContent = errorText(err, 'could not save that picture.');
            }
        } });
    const remove = h('button', { type: 'button', class: 'button small', onclick: async () => {
            error.textContent = '';
            try {
                await del('/api/me/avatar');
                changed();
            }
            catch (err) {
                error.textContent = errorText(err, 'could not remove the picture.');
            }
        } }, 'remove picture');
    return h('div', { class: 'avatar-editor' }, preview, h('div', null, h('button', { type: 'button', class: 'button', onclick: () => file.click() }, 'change picture'), ' ', remove, file, error, h('p', { class: 'muted' }, 'shown next to your name on this node. any photo works; it is cropped to a square.')));
}
