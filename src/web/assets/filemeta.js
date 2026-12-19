// Labels, notes, favorites and play counts belong to the file's content within the project, so they follow it
// across versions and lines. Everything user-written goes in as text.
import { h, fmtDate } from './dom.js';
import { get, post, del } from './api.js';
import { byline } from './avatar.js';
import { errorText } from './util.js';
/** The newest loaded meta per project, so a play counted by the player shows up beside the file. */
const live = new Map();
/** Counts one play of this file's content on the node. Nothing says who played it. */
export async function countListen(project, hash) {
    await post(`${base(project)}/listen`, { hash });
    live.get(project)?.bump(hash);
}
const base = (project) => `/api/projects/${encodeURIComponent(project)}/filemeta`;
/** `null` if it can't be read: the page works without it. */
export async function loadFileMeta(project) {
    let data;
    try {
        data = await get(base(project));
    }
    catch {
        return null;
    }
    const listeners = new Set();
    const changed = (hash) => {
        for (const fn of listeners)
            fn(hash);
    };
    live.set(project, { bump: (hash) => { data.listens[hash] = (data.listens[hash] || 0) + 1; changed(hash); } });
    return {
        data,
        listens: (hash) => data.listens?.[hash] || 0,
        label: (hash) => data.labels[hash]?.color || null,
        /** Ordinary notes; a comment on the waveform is in `comments`. */
        notes: (hash) => (data.notes[hash] || []).filter((n) => n.at_ms == null && !n.parent),
        /** Comments and their replies, oldest first. */
        comments: (hash) => (data.notes[hash] || []).filter((n) => n.at_ms != null || !!n.parent),
        isFavorite: (hash) => data.favorites.includes(hash),
        // A listener whose element has left the page drops itself.
        watch(el, fn) {
            const l = (hash) => { if (!el.isConnected)
                listeners.delete(l);
            else
                fn(hash); };
            listeners.add(l);
        },
        async setLabel(hash, color) {
            await post(`${base(project)}/label`, { hash, color });
            if (color)
                data.labels[hash] = { color };
            else
                delete data.labels[hash];
            changed(hash);
        },
        async setFavorite(hash, on) {
            await post(`${base(project)}/favorite`, { hash, on });
            data.favorites = data.favorites.filter((x) => x !== hash);
            if (on)
                data.favorites.push(hash);
            changed(hash);
        },
        async addNote(hash, text) {
            const r = await post(`${base(project)}/notes`, { hash, text });
            (data.notes[hash] ||= []).push(r.note);
            changed(hash);
        },
        async addComment(hash, text, atMs, parent = null) {
            const r = await post(`${base(project)}/notes`, { hash, text, at_ms: atMs, parent_id: parent });
            (data.notes[hash] ||= []).push(r.note);
            changed(hash);
        },
        async deleteNote(hash, id) {
            await del(`${base(project)}/notes/${encodeURIComponent(id)}`);
            // A comment's replies go with it.
            data.notes[hash] = (data.notes[hash] || []).filter((n) => n.id !== id && n.parent !== id);
            if (!data.notes[hash].length)
                delete data.notes[hash];
            changed(hash);
        },
    };
}
function swatch(color) {
    return h('span', { class: `swatch label-${color}`, 'aria-hidden': 'true' });
}
export function fileMarks(meta, hash) {
    const el = h('span', { class: 'file-marks' });
    if (!meta)
        return el;
    const draw = () => {
        const label = meta.label(hash);
        const notes = meta.notes(hash).length;
        const plays = meta.listens(hash);
        const bits = [];
        if (plays)
            bits.push(h('span', { class: 'listen-mark', title: `played ${plays} time${plays === 1 ? '' : 's'}` }, `▶${plays}`));
        if (label)
            bits.push(h('span', { title: `label: ${label}` }, swatch(label), h('span', { class: 'sr-only' }, `label ${label}`)));
        if (meta.isFavorite(hash))
            bits.push(h('span', { class: 'fav-mark', title: 'favorite' }, '★', h('span', { class: 'sr-only' }, 'favorite')));
        if (notes)
            bits.push(h('span', { class: 'note-mark', title: `${notes} note${notes === 1 ? '' : 's'}` }, `✎${notes}`));
        el.replaceChildren(...bits);
    };
    draw();
    meta.watch(el, (changedHash) => { if (changedHash === hash)
        draw(); });
    return el;
}
export function fileMetaPanel(meta, hash) {
    const panel = h('section', { class: 'file-meta', 'aria-label': 'Label and notes' });
    if (!meta)
        return panel;
    const { colors, can_label: canLabel, is_owner: isOwner, max_note_chars: maxChars } = meta.data;
    const error = h('p', { class: 'error', role: 'alert' });
    const attempt = async (btn, fn) => {
        error.textContent = '';
        if (btn)
            btn.disabled = true;
        try {
            await fn();
        }
        catch (err) {
            error.textContent = errorText(err);
        }
        finally {
            if (btn && btn.isConnected)
                btn.disabled = false;
        }
    };
    const favBtn = h('button', { type: 'button', class: 'button small fav' });
    favBtn.addEventListener('click', () => attempt(favBtn, () => meta.setFavorite(hash, !meta.isFavorite(hash))));
    const labels = h('div', { class: 'swatches', role: 'group', 'aria-label': 'Label' });
    const labelText = h('span', { class: 'muted' });
    const playsText = h('p', { class: 'muted listen-count' });
    if (canLabel) {
        const pick = (color, content, name) => {
            const b = h('button', { type: 'button', class: 'button small swatch-btn', title: name, 'aria-label': `Label: ${name}`, 'data-color': color || '' }, content);
            b.addEventListener('click', () => attempt(null, () => meta.setLabel(hash, color)));
            return b;
        };
        labels.append(pick(null, '∅', 'none'), ...colors.map((c) => pick(c, swatch(c), c)));
    }
    const list = h('ol', { class: 'notes' });
    const text = h('textarea', { rows: 2, placeholder: 'add a note about this file…', 'aria-label': 'New note' });
    const addBtn = h('button', { type: 'submit', class: 'button small primary' }, 'add note');
    const form = h('form', { class: 'note-form' }, text, h('div', { class: 'row end' }, addBtn));
    form.addEventListener('submit', (e) => {
        e.preventDefault();
        const value = text.value.trim();
        if (!value)
            return;
        attempt(addBtn, async () => { await meta.addNote(hash, value); text.value = ''; });
    });
    // The server counts characters (code points); the textarea's maxlength counts UTF-16
    // units, which would make every emoji cost two. Trim by code points instead.
    text.addEventListener('input', () => {
        const chars = Array.from(text.value);
        if (chars.length > maxChars)
            text.value = chars.slice(0, maxChars).join('');
    });
    text.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && (e.metaKey || e.ctrlKey))
            form.requestSubmit();
    });
    const draw = () => {
        const fav = meta.isFavorite(hash);
        favBtn.setAttribute('aria-pressed', String(fav));
        favBtn.textContent = fav ? '★ favorite' : '☆ favorite';
        const current = meta.label(hash);
        for (const b of labels.querySelectorAll('button')) {
            b.setAttribute('aria-pressed', String((b.dataset.color || null) === current));
        }
        labelText.replaceChildren(...(current ? [swatch(current), ` ${current}`] : []));
        const plays = meta.listens(hash);
        playsText.textContent = plays ? `played ${plays} time${plays === 1 ? '' : 's'} on this node` : '';
        playsText.hidden = !plays;
        const notes = meta.notes(hash);
        list.replaceChildren(...notes.map((n) => {
            const actions = (n.mine || isOwner) ? h('button', { type: 'button', class: 'linklike', 'aria-label': `Delete note by ${n.author}` }, 'delete') : null;
            actions?.addEventListener('click', () => attempt(actions, () => meta.deleteNote(hash, n.id)));
            return h('li', null, h('p', { class: 'note-text' }, n.text), h('div', { class: 'muted snap-by' }, byline(n.author, 18), ` · ${fmtDate(n.at)} `, actions));
        }));
        if (!notes.length)
            list.append(h('li', { class: 'muted empty-note' }, 'no notes yet.'));
    };
    draw();
    meta.watch(panel, (changedHash) => { if (changedHash === hash)
        draw(); });
    panel.append(h('div', { class: 'meta-row' }, favBtn, canLabel ? labels : labelText), playsText, h('h3', null, 'notes'), list, form, error, h('p', { class: 'muted hint' }, 'labels and notes stay with this exact file content in this project, in every version that has it. favorites are yours alone. play counts are kept on this node only, with no names.'));
    return panel;
}
