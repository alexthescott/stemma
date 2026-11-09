// Edit a text or markdown file in the browser. "Keep changes" doesn't save a version by itself:
// it adds the edit to the pending changes, which are saved together with a message.
import { h, fmtBytes } from './dom.js';
import { renderMarkdown } from './markdown.js';
/** Largest file the browser will open for editing (the server takes up to 8 MiB of text per save). */
export const EDIT_LIMIT = 1024 * 1024;
const isMarkdown = (path) => /\.(md|markdown)$/i.test(path);
/**
 * @param path     where the file is now (what the edit will be written to)
 * @param load     async () => string, the current text
 * @param onKeep   (text) => void, called with the edited text when the person keeps it
 */
export async function openTextEditor({ path, size, load, onKeep }) {
    const name = path.slice(path.lastIndexOf('/') + 1);
    const error = h('p', { class: 'error', role: 'alert' });
    const area = h('textarea', {
        class: 'text-edit', spellcheck: 'false', 'aria-label': `Contents of ${name}`, wrap: 'soft', disabled: true,
    }, 'Loading…');
    const preview = h('div', { class: 'md-preview', hidden: true });
    const keep = h('button', { type: 'button', class: 'button primary', disabled: true }, 'keep changes');
    const toggle = isMarkdown(path)
        ? h('button', { type: 'button', class: 'button', 'aria-pressed': 'false' }, 'preview')
        : null;
    const status = h('span', { class: 'muted' });
    let original = '';
    const dirty = () => area.value !== original;
    const refresh = () => {
        keep.disabled = area.disabled || !dirty();
        const bytes = new TextEncoder().encode(area.value).length;
        status.textContent = `${fmtBytes(bytes)}${dirty() ? ' · changed' : ''}`;
    };
    const close = () => dialog.close();
    const finish = () => {
        if (keep.disabled)
            return;
        onKeep(area.value);
        dialog.close();
    };
    toggle?.addEventListener('click', () => {
        const on = toggle.getAttribute('aria-pressed') !== 'true';
        toggle.setAttribute('aria-pressed', String(on));
        toggle.textContent = on ? 'edit' : 'preview';
        area.hidden = on;
        preview.hidden = !on;
        if (on)
            preview.replaceChildren(renderMarkdown(area.value));
        else
            area.focus();
    });
    area.addEventListener('input', refresh);
    area.addEventListener('keydown', (e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
            e.preventDefault();
            finish();
        }
        // Tab types a tab; Escape (then Tab) leaves the box, so the keyboard isn't trapped.
        else if (e.key === 'Tab' && !e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey) {
            e.preventDefault();
            const { selectionStart: a, selectionEnd: b, value } = area;
            area.value = `${value.slice(0, a)}\t${value.slice(b)}`;
            area.selectionStart = area.selectionEnd = a + 1;
            refresh();
        }
    });
    keep.addEventListener('click', finish);
    const dialog = h('dialog', { class: 'wide editor-dialog', 'aria-label': `Edit ${name}` }, h('div', { class: 'stack' }, h('h2', null, name), area, preview, status, error, h('div', { class: 'row end' }, toggle, h('button', { type: 'button', class: 'button', onclick: close }, 'cancel'), keep)));
    dialog.addEventListener('cancel', (e) => {
        if (dirty() && !confirm('Close without keeping your changes?'))
            e.preventDefault();
    });
    dialog.addEventListener('close', () => dialog.remove());
    document.body.append(dialog);
    dialog.showModal();
    if (size > EDIT_LIMIT) {
        area.value = '';
        error.textContent = `This file is ${fmtBytes(size)}; the editor opens files up to ${fmtBytes(EDIT_LIMIT)}. Upload a new copy instead.`;
        return;
    }
    try {
        original = await load();
        area.value = original;
        area.disabled = false;
        area.focus();
        area.setSelectionRange(0, 0);
    }
    catch {
        area.value = '';
        error.textContent = 'Could not load this file.';
    }
    refresh();
}
