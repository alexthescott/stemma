// Merge dialog: bring another line's work into this one. Changes only one side made
// are taken automatically; files both sides changed differently need a decision.
import { h, clear, fmtBytes } from './dom.js';
import { get, post, mergeUrls, ApiError } from './api.js';
const message = (err) => (err instanceof ApiError ? err.message : 'Something went wrong');
const KIND = { added: 'new', modified: 'changed', deleted: 'deleted' };
export function openMergeDialog({ project, into, lines, from: preselect, onDone }) {
    const sources = lines.filter((l) => l !== into);
    let preview = null;
    const choices = new Map();
    const from = h('select', { 'aria-label': 'Merge from' }, sources.map((l) => h('option', { value: l, selected: l === preselect }, l)));
    const result = h('div', { class: 'stack' });
    const error = h('p', { class: 'error', role: 'alert' });
    const note = h('textarea', { rows: 2, placeholder: 'Message (optional)', 'aria-label': 'Message', hidden: true });
    const go = h('button', { type: 'button', class: 'button primary', disabled: true, onclick: () => submit() }, 'merge');
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, `Merge into “${into}”`), h('label', null, 'Bring in the work from', from), result, note, error, h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), go)));
    dialog.addEventListener('close', () => dialog.remove());
    document.body.append(dialog);
    dialog.showModal();
    from.addEventListener('change', load);
    function updateReady() {
        if (!preview) {
            go.disabled = true;
            return;
        }
        if (preview.state === 'up_to_date') {
            go.disabled = true;
            return;
        }
        go.disabled = preview.conflicts.some((c) => !choices.has(c.path));
    }
    const side = (s) => (s ? fmtBytes(s.size) : 'deleted');
    function conflictRow(c) {
        const name = `res-${c.path}`;
        const radio = (value, label) => h('label', { class: 'radio compact' }, h('input', { type: 'radio', name, value, checked: choices.get(c.path) === value, onchange: () => { choices.set(c.path, value); updateReady(); } }), h('span', null, label));
        return h('li', { class: 'conflict' }, h('div', null, h('strong', null, c.path)), h('div', { class: 'muted' }, `${into}: ${side(c.ours)} · ${from.value}: ${side(c.theirs)}`), h('div', { class: 'row wrap' }, radio('ours', `Keep ${into}’s${c.ours ? '' : ' (deleted)'}`), radio('theirs', `Take ${from.value}’s${c.theirs ? '' : ' (deleted)'}`), c.theirs && c.ours && radio('both', 'Keep both')));
    }
    function render() {
        clear(result);
        note.hidden = true;
        if (!preview)
            return;
        if (preview.state === 'up_to_date') {
            result.append(h('p', null, `“${into}” already has everything from “${from.value}”. Nothing to merge.`));
            go.textContent = 'Merge';
        }
        else if (preview.state === 'fast_forward') {
            result.append(h('p', null, `“${into}” hasn’t changed since “${from.value}” branched off, so it can simply move forward to match it.`), h('p', { class: 'muted' }, 'No new version is created; the history stays a straight line.'));
            go.textContent = 'Move forward';
        }
        else {
            go.textContent = 'Merge';
            note.hidden = false;
            note.value = '';
            note.placeholder = `Merge ${from.value} into ${into}`;
            const auto = preview.auto;
            result.append(...[
                h('p', null, auto.length
                    ? `${auto.length} change${auto.length === 1 ? '' : 's'} from “${from.value}” will be added automatically.`
                    : 'No automatic changes.'),
                auto.length ? h('details', null, h('summary', null, 'See them'), h('ul', { class: 'mini-list' }, auto.slice(0, 50).map((a) => h('li', null, `${a.path} (${KIND[a.kind]})`)), auto.length > 50 && h('li', { class: 'muted' }, `…and ${auto.length - 50} more`))) : null
            ].filter(Boolean));
            if (preview.conflicts.length) {
                result.append(h('div', { class: 'error-box' }, h('strong', null, `${preview.conflicts.length} file${preview.conflicts.length === 1 ? '' : 's'} changed on both sides`), h('p', { class: 'muted' }, 'Decide what to do with each. Nothing is overwritten without your say-so.'), h('ul', { class: 'conflicts' }, preview.conflicts.map(conflictRow))));
            }
            if (!preview.base)
                result.append(h('p', { class: 'muted' }, 'These lines have no shared history, so every file present in both is compared directly.'));
        }
        updateReady();
    }
    async function load() {
        error.textContent = '';
        preview = null;
        choices.clear();
        clear(result);
        result.append(h('p', { class: 'muted' }, 'Comparing…'));
        updateReady();
        if (!from.value) {
            clear(result);
            result.append(h('p', null, 'There are no other lines to merge from.'));
            return;
        }
        try {
            preview = await get(mergeUrls.preview(project, from.value, into));
            render();
        }
        catch (err) {
            clear(result);
            error.textContent = message(err);
        }
    }
    async function submit() {
        go.disabled = true;
        error.textContent = '';
        try {
            await post(mergeUrls.merge(project), {
                from: from.value, into,
                message: note.value,
                resolutions: Object.fromEntries(choices),
            });
            dialog.close();
            onDone?.(into);
        }
        catch (err) {
            error.textContent = message(err);
            updateReady();
        }
    }
    load();
}
