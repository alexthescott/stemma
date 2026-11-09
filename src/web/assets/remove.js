// "Remove from this version": a new version without a file or folder, with an optional
// permanent erase from every earlier version.
import { h, clear, fmtBytes } from './dom.js';
import { post, urls, ApiError } from './api.js';
const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
export function openRemoveDialog({ project, line, path, isDir, canErase, onDone }) {
    const what = isDir ? 'folder' : 'file';
    const error = h('p', { class: 'error', role: 'alert' });
    const eraseBox = h('input', { type: 'checkbox', id: 'erase-box' });
    const preview = h('div', { class: 'stack', hidden: true });
    const nameInput = h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Project name', placeholder: project });
    const nameRow = h('label', { hidden: true }, `Type \u201C${project}\u201D to confirm`, nameInput);
    const submit = h('button', { type: 'submit', class: 'button primary' }, 'remove');
    let planned = false; // the erase preview has loaded
    const refresh = () => {
        const erase = eraseBox.checked;
        nameRow.hidden = !erase;
        submit.textContent = erase ? 'Erase permanently' : 'Remove';
        submit.className = erase ? 'button danger solid' : 'button primary';
        submit.disabled = erase && (!planned || nameInput.value !== project);
    };
    const loadPreview = async () => {
        clear(preview);
        preview.hidden = false;
        preview.append(h('p', { class: 'muted' }, 'Checking the history\u2026'));
        planned = false;
        refresh();
        try {
            const { plan } = await post(urls.purge(project), { paths: [path], dry_run: true });
            clear(preview);
            if (!plan.files_matched) {
                preview.append(h('p', null, 'Nothing in the history matches this path.'));
                return;
            }
            const otherLines = plan.live_in_lines.filter((l) => l !== line);
            preview.append(...[
                h('p', null, `Found ${plural(plan.files_matched, 'file')} (${fmtBytes(plan.bytes_matched)}) in ${plural(plan.versions_containing, 'version')}. `, `${plural(plan.versions_rewritten, 'version')} will get new ids, and about ${fmtBytes(plan.bytes_freed)} is freed on the server.`),
                otherLines.length > 0 && h('p', { class: 'badge warn' }, `Also in the latest version of: ${otherLines.join(', ')}. Those lines lose it too.`),
                plan.held_by_other_projects > 0 && h('p', { class: 'muted' }, 'Other projects (forks) still hold copies; they are not touched and the files stay on disk for them.'),
                plan.held_by_mirror_lines.length > 0 && h('p', { class: 'muted' }, `Lines copied from other nodes keep it: ${plan.held_by_mirror_lines.join(', ')}.`),
                h('p', { class: 'muted' }, 'Computers or nodes that already copied these files keep their copies. This can\u2019t be undone.')
            ].filter(Boolean));
            planned = true;
        }
        catch (err) {
            clear(preview);
            preview.append(h('p', { class: 'error' }, err instanceof ApiError ? err.message : 'Something went wrong'));
        }
        refresh();
    };
    eraseBox.addEventListener('change', () => {
        if (eraseBox.checked)
            loadPreview();
        else {
            preview.hidden = true;
            planned = false;
            refresh();
        }
    });
    nameInput.addEventListener('input', refresh);
    const dialog = h('dialog', null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
            e.preventDefault();
            submit.disabled = true;
            error.textContent = '';
            try {
                if (eraseBox.checked)
                    await post(urls.purge(project), { paths: [path], confirm: project });
                else
                    await post(urls.remove(project), { line, paths: [path] });
                dialog.close();
                onDone();
            }
            catch (err) {
                error.textContent = err instanceof ApiError ? err.message : 'Something went wrong';
                refresh();
            }
        } }, h('h2', null, `Remove \u201C${path}\u201D?`), h('p', null, `This saves a new version of \u201C${line}\u201D without this ${what}. Earlier versions keep it, so you can still go back.`), canErase && h('label', { class: 'radio', for: 'erase-box' }, eraseBox, h('span', null, h('strong', null, 'Also erase it from every earlier version, permanently'), h('br'), h('span', { class: 'muted' }, 'Rewrites this project\u2019s history so the files are gone from the node.'))), preview, nameRow, error, h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), submit)));
    dialog.addEventListener('close', () => dialog.remove());
    document.body.append(dialog);
    dialog.showModal();
}
