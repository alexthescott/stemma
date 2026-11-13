// Upload dialog: drop a folder, files or a .zip, review what changed, save a new version.
import { h, clear, fmtBytes } from './dom.js';
import { get, post, del, uploadUrls, ApiError } from './api.js';
import { uploadQueue, uploadZip } from './uploadtransfer.js';
import { planNames } from './names.js';
// ---- collecting what the user dropped or picked ----
const readBatch = (reader) => new Promise((res, rej) => reader.readEntries(res, rej));
const fileOf = (entry) => new Promise((res, rej) => entry.file(res, rej));
async function walk(entry, prefix, out) {
    if (entry.isFile) {
        out.push({ file: await fileOf(entry), path: prefix + entry.name });
    }
    else if (entry.isDirectory) {
        const reader = entry.createReader();
        for (;;) {
            const batch = await readBatch(reader); // readEntries returns chunks until empty
            if (!batch.length)
                break;
            for (const child of batch)
                await walk(child, `${prefix}${entry.name}/`, out);
        }
    }
}
/** Items of a drop event -> [{file, path}]. Entries must be grabbed before any await. */
export async function collectDropped(dataTransfer) {
    const entries = [...dataTransfer.items]
        .filter((i) => i.kind === 'file')
        .map((i) => (i.webkitGetAsEntry ? i.webkitGetAsEntry() : null));
    const out = [];
    if (entries.every((e) => e == null)) {
        for (const f of dataTransfer.files)
            out.push({ file: f, path: f.name });
        return out;
    }
    for (const entry of entries)
        if (entry)
            await walk(entry, '', out);
    return out;
}
export function collectPicked(fileList) {
    return [...fileList].map((f) => ({ file: f, path: f.webkitRelativePath || f.name }));
}
/** Like the CLI, the folder you dropped isn't part of the paths: strip a lone top-level folder. */
export function stripCommonRoot(items) {
    if (!items.length || !items.every((i) => i.path.includes('/')))
        return { items, root: null };
    const root = items[0].path.split('/')[0];
    if (!items.every((i) => i.path.startsWith(`${root}/`)))
        return { items, root: null };
    return { items: items.map((i) => ({ ...i, path: i.path.slice(root.length + 1) })), root };
}
// ---- drop anywhere on a project page ----
let context = null; // {project, line, onDone} set by the project view
export function setUploadContext(ctx) { context = ctx; }
/** A project name from what was dropped: the folder, else the .zip, else a placeholder. */
export function suggestProjectName(items) {
    let name = '';
    if (items.length === 1 && /\.zip$/i.test(items[0].file.name) && !items[0].path.includes('/')) {
        name = items[0].file.name.replace(/\.zip$/i, '');
    }
    else {
        name = stripCommonRoot(items).root || '';
        if (!name && items.length === 1)
            name = items[0].file.name.replace(/\.[^.]+$/, '');
    }
    // Server rule: no control characters, no leading/trailing spaces.
    // eslint-disable-next-line no-control-regex
    name = name.replace(/[\u0000-\u001f\u007f]/g, ' ').replace(/\s+/g, ' ').trim();
    return name.slice(0, 120) || 'new project';
}
let overlay = null;
let depth = 0;
function showOverlay(on) {
    if (!overlay) {
        overlay = h('div', { class: 'drop-overlay', 'aria-hidden': 'true' }, h('div', null));
        document.body.append(overlay);
    }
    if (on) {
        overlay.firstChild.textContent = context?.newProject
            ? 'Drop a folder to start a new project'
            : 'Drop files, a folder or a .zip to upload a new version';
    }
    overlay.classList.toggle('visible', on);
}
const hasFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
export function installGlobalDrop() {
    window.addEventListener('dragenter', (e) => { if (context && hasFiles(e)) {
        depth++;
        showOverlay(true);
    } });
    window.addEventListener('dragleave', (e) => { if (context && hasFiles(e) && --depth <= 0) {
        depth = 0;
        showOverlay(false);
    } });
    window.addEventListener('dragover', (e) => { if (context && hasFiles(e))
        e.preventDefault(); });
    window.addEventListener('drop', async (e) => {
        depth = 0;
        showOverlay(false);
        if (!context || !hasFiles(e) || e.defaultPrevented)
            return;
        e.preventDefault();
        const items = await collectDropped(e.dataTransfer);
        openUploadDialog({ ...context, items });
    });
}
// ---- the dialog ----
export function openUploadDialog({ project = null, line = 'main', createFrom = null, onDone, items = [], newProject = false, into = '' }) {
    // With no project yet, the dialog creates one (named after the folder) when the upload starts.
    const creating = !project;
    let nameTouched = false;
    let sessionId = null;
    let aborted = false;
    let busy = false;
    let committed = false;
    let mode = 'merge'; // the non-destructive default: replacing removes files you didn't upload
    let zipChoice = 'unpack';
    let nameChoice = 'rename'; // what to do with names Windows can't have: keep every file, or leave them out
    const totalBytes = () => state.queue.reduce((n, q) => n + q.file.size, 0);
    const state = { queue: [], rootNote: null, done: 0, doneBytes: 0, failures: [], lost: false };
    const note = h('p', { class: 'muted' });
    const progress = h('progress', { max: 1, value: 0, hidden: true });
    const progressText = h('p', { class: 'muted', hidden: true });
    const summary = h('div', { class: 'upload-summary', 'aria-live': 'polite' });
    const failBox = h('div', { class: 'upload-failed', 'aria-live': 'polite', hidden: true });
    const error = h('p', { class: 'error', role: 'alert' });
    const message = h('textarea', { rows: 2, placeholder: 'What changed? (optional)', 'aria-label': 'Version message' });
    const modeBox = h('fieldset', { class: 'modes', hidden: true });
    const zipBox = h('fieldset', { class: 'modes', hidden: true });
    const namesBox = h('fieldset', { class: 'modes', hidden: true });
    let phase = 'save'; // 'upload' = a lone .zip waiting for the go-ahead
    const saveBtn = h('button', { type: 'button', class: 'button primary', disabled: true, onclick: () => (phase === 'upload' ? startUpload() : save()) }, 'save version');
    const cancelBtn = h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel');
    const nameInput = h('input', { type: 'text', autocomplete: 'off', maxlength: 120, oninput: () => { nameTouched = true; } });
    const nameBox = h('label', { hidden: !creating }, 'Project name', nameInput);
    const pickFolder = h('input', { type: 'file', webkitdirectory: true, hidden: true, onchange: (e) => add(collectPicked(e.target.files)) });
    const pickFiles = h('input', { type: 'file', multiple: true, hidden: true, onchange: (e) => add(collectPicked(e.target.files)) });
    const zone = h('div', { class: 'dropzone' }, h('p', null, h('strong', { class: 'drag-hint' }, 'drop a folder, files or a .zip here')), h('div', { class: 'row' }, h('button', { type: 'button', class: 'button', onclick: () => pickFolder.click() }, 'choose folder'), h('button', { type: 'button', class: 'button', onclick: () => pickFiles.click() }, 'choose files or .zip')), pickFolder, pickFiles);
    zone.addEventListener('dragover', (e) => e.preventDefault());
    zone.addEventListener('drop', async (e) => {
        e.preventDefault();
        e.stopPropagation();
        depth = 0;
        showOverlay(false);
        add(await collectDropped(e.dataTransfer));
    });
    const radio = (name, value, label, hint, checked, onchange) => h('label', { class: 'radio' }, h('input', { type: 'radio', name, value, checked, onchange: () => onchange(value) }), h('span', null, h('strong', null, label), h('br'), h('span', { class: 'muted' }, hint)));
    modeBox.append(h('legend', null, 'How should this upload apply?'), radio('mode', 'merge', 'Add or overwrite only these files', 'Everything else in the current version is kept.', true, (v) => { mode = v; refresh(); }), radio('mode', 'replace', 'Replace the whole version', 'The new version contains exactly what you uploaded; files you did not upload are left out of it (older versions keep them).', false, (v) => { mode = v; refresh(); }));
    zipBox.append(h('legend', null, 'This is a .zip file'), radio('zip', 'unpack', 'Unpack it', 'Use the files inside the zip.', true, (v) => { zipChoice = v; }), radio('zip', 'keep', 'Keep it as a file', 'Store the .zip itself in the project.', false, (v) => { zipChoice = v; }));
    /** Offers rename-or-skip for names that can't exist on every platform. Nothing is renamed unless this is accepted. */
    function showNameChoice(plan) {
        clear(namesBox);
        const n = plan.bad.length;
        const folders = plan.renames.slice(0, 12).map((r) => h('li', null, `${r.from}`, h('br'), h('span', { class: 'muted' }, `\u2192 ${r.to}`), r.files > 1 && h('span', { class: 'muted' }, ` (${r.files} files)`)));
        namesBox.append(h('legend', null, `${plan.renames.length} name${plan.renames.length === 1 ? '' : 's'} can\u2019t exist on Windows`), h('p', { class: 'muted' }, `${n} file${n === 1 ? '' : 's'} affected. Projects must stay usable on every platform, so these need to change or be left out.`), radio('names', 'rename', 'Rename them', 'Keeps every file. Bad characters become \u201C_\u201D and trailing dots or spaces are dropped (listed below).', nameChoice === 'rename', (v) => { nameChoice = v; }), radio('names', 'skip', `Leave out these ${n} file${n === 1 ? '' : 's'}`, 'They are not uploaded. Everything else is.', nameChoice === 'skip', (v) => { nameChoice = v; }), h('details', null, h('summary', null, 'Show the names'), h('ul', { class: 'mini-list' }, folders, plan.renames.length > 12 && h('li', { class: 'muted' }, `\u2026and ${plan.renames.length - 12} more`))));
        namesBox.hidden = false;
    }
    /** Applies the choice to the queue just before uploading. */
    function applyNameChoice() {
        const plan = state.namePlan;
        if (!plan || !plan.bad.length)
            return;
        if (nameChoice === 'skip') {
            const drop = new Set(plan.bad.map((i) => i.path));
            state.queue = state.queue.filter((q) => !drop.has(q.path));
            state.nameNote = `${drop.size} file${drop.size === 1 ? '' : 's'} left out (names Windows can\u2019t have)`;
        }
        else {
            state.queue = state.queue.map((q) => (plan.fixed.has(q.path) ? { ...q, path: plan.fixed.get(q.path) } : q));
            state.nameNote = `${plan.renames.length} name${plan.renames.length === 1 ? '' : 's'} renamed to work on Windows`;
        }
        state.namePlan = null;
    }
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, creating ? 'Start a new project' : 'Upload a new version'), h('p', { class: 'muted' }, creating
        ? 'Drop a folder and it becomes a project, with its first version. Nothing is created until you click Upload.'
        : createFrom
            ? `Goes onto your own line \u201C${line}\u201D (started from \u201C${createFrom}\u201D the first time). An owner can merge it in later. Nothing changes until you save.`
            : `To ${project}, line ${line}. Nothing changes until you save.`), zone, nameBox, note, namesBox, progress, progressText, zipBox, modeBox, failBox, summary, message, error, h('div', { class: 'row end' }, cancelBtn, saveBtn)));
    dialog.addEventListener('close', async () => {
        aborted = true;
        if (sessionId && !committed) {
            try {
                await del(uploadUrls.abort(sessionId));
            }
            catch { /* expired */ }
        }
        dialog.remove();
    });
    document.body.append(dialog);
    dialog.showModal();
    if (items.length)
        add(items);
    async function ensureSession() {
        if (sessionId)
            return sessionId;
        if (!project)
            project = await createProject(nameInput.value.trim());
        const r = await post(uploadUrls.create(project), { line, create_from: createFrom });
        sessionId = r.id;
        return sessionId;
    }
    /** Creates the project, adding " 2", " 3"... when the name is taken. */
    async function createProject(base) {
        if (!base)
            throw new ApiError(400, 'give the project a name');
        for (let n = 1; n <= 50; n++) {
            const name = n === 1 ? base : `${base} ${n}`;
            try {
                await post('/api/projects', { name });
                nameInput.value = name;
                return name;
            }
            catch (err) {
                if (!(err instanceof ApiError && err.status === 409))
                    throw err;
            }
        }
        throw new ApiError(409, 'too many projects with that name; pick another');
    }
    function showError(err) {
        error.textContent = err instanceof ApiError ? err.message : 'something went wrong';
    }
    async function add(newItems) {
        if (busy || !newItems.length)
            return;
        error.textContent = '';
        if (creating && !nameTouched)
            nameInput.value = suggestProjectName(newItems);
        const single = newItems.length === 1 && /\.zip$/i.test(newItems[0].file.name) && !newItems[0].path.includes('/');
        if (single) {
            zipBox.hidden = false;
            state.queue = newItems.map((i) => ({ ...i, zip: true }));
            note.textContent = `${newItems[0].file.name} · ${fmtBytes(newItems[0].file.size)}` + (into ? ` · a .zip is unpacked at the top level, not inside “${into}”` : '');
            phase = 'upload';
            saveBtn.textContent = creating ? 'create project and upload' : 'upload';
            saveBtn.disabled = false;
            return;
        }
        const { items: unplaced, root } = stripCommonRoot(newItems);
        // "Upload into a folder": what you picked lands inside it.
        const stripped = into ? unplaced.map((i) => ({ ...i, path: `${into}/${i.path}` })) : unplaced;
        state.queue = stripped;
        state.rootNote = root;
        note.textContent = `${stripped.length} file${stripped.length === 1 ? '' : 's'} · ${fmtBytes(totalBytes())}` +
            (root ? ` · using the contents of “${root}”` : '') + (into ? ` · into “${into}”` : '');
        state.namePlan = planNames(stripped);
        if (state.namePlan.bad.length)
            showNameChoice(state.namePlan);
        else
            namesBox.hidden = true;
        if (creating || state.namePlan.bad.length) {
            // Wait for the person: confirm the project name and/or choose what happens to bad names.
            phase = 'upload';
            saveBtn.textContent = creating ? 'create project and upload' : 'upload';
            saveBtn.disabled = false;
            if (creating) {
                nameInput.focus();
                nameInput.select();
            }
            return;
        }
        await startUpload();
    }
    async function startUpload() {
        if (busy)
            return;
        busy = true;
        zone.classList.add('disabled');
        saveBtn.disabled = true;
        phase = 'save';
        saveBtn.textContent = creating ? 'save first version' : 'save version';
        zipBox.hidden = true;
        namesBox.hidden = true;
        applyNameChoice();
        if (state.nameNote && !note.textContent.includes(state.nameNote))
            note.textContent = `${note.textContent} \u00b7 ${state.nameNote}`;
        try {
            if (!state.queue.length)
                throw new ApiError(400, 'nothing left to upload');
            const id = await ensureSession();
            nameInput.disabled = true;
            progress.hidden = false;
            progressText.hidden = false;
            await transfer(id, state.queue);
        }
        catch (err) {
            showError(err);
            nameInput.disabled = !!sessionId;
            if (!sessionId) {
                // Nothing was sent yet: let the person fix the problem and try again (or drop something else).
                zone.classList.remove('disabled');
                saveBtn.textContent = creating ? 'create project and upload' : 'upload';
                phase = 'upload';
                saveBtn.disabled = !state.queue.length;
            }
        }
        finally {
            busy = false;
        }
    }
    function tick(loaded, size) {
        const total = totalBytes() || size;
        const sofar = state.doneBytes + loaded;
        progress.value = Math.min(1, sofar / total);
        progressText.textContent = `${fmtBytes(sofar)} of ${fmtBytes(total)}`;
    }
    /** Sends `items` into upload `id`, then shows what arrived and anything that didn't. */
    async function transfer(id, items) {
        const zipItem = items.find((q) => q.zip);
        if (zipItem && zipChoice === 'unpack') {
            try {
                await uploadZip(id, zipItem.file, (loaded) => tick(loaded, zipItem.file.size), {
                    isAborted: () => aborted,
                    onRetry: (text) => { progressText.textContent = text; },
                });
            }
            catch (err) {
                noteFailure(zipItem, err);
            }
            state.doneBytes += zipItem.file.size;
        }
        else {
            await uploadQueue(id, items, {
                isAborted: () => aborted,
                onProgress: tick,
                onRetry: (text) => { progressText.textContent = text; },
                onItemDone: (item, err) => {
                    // Names the node refused are listed in the summary; anything else didn't arrive.
                    if (err && !(err instanceof ApiError && err.status === 422))
                        noteFailure(item, err);
                    state.doneBytes += item.file.size;
                    state.done++;
                },
            });
        }
        if (aborted)
            return;
        progressText.textContent = state.failures.length ? `${state.failures.length} file${state.failures.length === 1 ? '' : 's'} didn\u2019t upload` : 'upload complete';
        modeBox.hidden = false;
        await refresh();
    }
    function noteFailure(item, err) {
        if (err instanceof ApiError && err.status === 404)
            state.lost = true;
        state.failures.push({ item, message: err instanceof Error ? err.message : String(err) });
    }
    /** The node forgot this upload: everything has to go again. */
    function markLost() {
        state.lost = true;
        if (!state.failures.length)
            state.failures = state.queue.map((item) => ({ item, message: 'the node no longer has this upload' }));
    }
    async function refresh() {
        if (!sessionId || aborted)
            return;
        renderFailures();
        if (state.lost) {
            clear(summary);
            saveBtn.disabled = true;
            return;
        }
        try {
            const s = await get(uploadUrls.summary(sessionId, mode));
            renderSummary(s);
        }
        catch (err) {
            if (err instanceof ApiError && err.status === 404) {
                markLost();
                await refresh();
                return;
            }
            showError(err);
        }
    }
    // Files that didn't arrive get their own box, apart from names to fix, with a way to send just
    // those again or to drop the whole upload. Nothing that did arrive is sent twice, unless the node
    // lost the upload (a restart), when a retry starts a fresh one.
    function renderFailures() {
        clear(failBox);
        failBox.hidden = !state.failures.length;
        if (!state.failures.length)
            return;
        const n = state.failures.length;
        const retryBtn = h('button', { type: 'button', class: 'button primary', onclick: () => retryFailed() }, state.lost ? 'upload again' : `retry ${n} file${n === 1 ? '' : 's'}`);
        const discardBtn = h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'discard this upload');
        failBox.append(h('div', { class: 'error-box' }, h('strong', null, state.lost ? 'The node lost this upload' : `${n} file${n === 1 ? '' : 's'} didn\u2019t upload`), h('p', { class: 'muted' }, state.lost
            ? 'it probably restarted part way through. nothing was saved. uploading again sends everything from the start.'
            : 'the connection dropped or the node had a problem. everything else arrived; retrying sends only these.'), !state.lost && h('ul', { class: 'mini-list' }, state.failures.slice(0, 30).map((f) => h('li', null, `${f.item.path}: ${f.message}`)), n > 30 && h('li', null, `\u2026and ${n - 30} more`)), h('div', { class: 'row' }, discardBtn, retryBtn)));
    }
    async function retryFailed() {
        if (busy || !state.failures.length)
            return;
        busy = true;
        saveBtn.disabled = true;
        error.textContent = '';
        let items = state.failures.map((f) => f.item);
        if (state.lost) {
            if (sessionId) {
                try {
                    await del(uploadUrls.abort(sessionId));
                }
                catch { /* already gone */ }
            }
            sessionId = null;
            items = state.queue;
        }
        state.failures = [];
        state.lost = false;
        state.doneBytes = totalBytes() - items.reduce((n, q) => n + q.file.size, 0);
        renderFailures();
        try {
            await transfer(await ensureSession(), items);
        }
        catch (err) {
            showError(err);
        }
        finally {
            busy = false;
        }
    }
    function list(title, names, total) {
        if (!total)
            return null;
        return h('details', null, h('summary', null, `${title} (${total})`), h('ul', { class: 'mini-list' }, names.map((n) => h('li', null, n)), total > names.length && h('li', { class: 'muted' }, `…and ${total - names.length} more`)));
    }
    function renderSummary(s) {
        clear(summary);
        const parts = [];
        if (s.added)
            parts.push(`${s.added} new`);
        if (s.modified)
            parts.push(`${s.modified} changed`);
        if (s.removed)
            parts.push(`${s.removed} removed`);
        if (s.unchanged)
            parts.push(`${s.unchanged} unchanged`);
        // Build through h(): Element.append(null) would add the literal text "null".
        summary.append(h('div', null, h('p', { class: 'summary-line' }, parts.length ? parts.join(' · ') : 'Nothing to upload yet'), s.stripped_root && h('p', { class: 'muted' }, `using the contents of “${s.stripped_root}”.`), s.skipped ? h('p', { class: 'muted' }, `${s.skipped} junk file${s.skipped === 1 ? '' : 's'} skipped (.DS_Store, Backup folders, …).`) : null, list('New files', s.examples.added, s.added), list('Changed files', s.examples.modified, s.modified), list('Removed files', s.examples.removed, s.removed), s.warnings.map((w) => h('p', { class: 'muted' }, w))));
        const issues = s.problems;
        if (issues.length) {
            summary.append(h('div', { class: 'error-box' }, h('strong', null, 'This can’t be saved yet'), h('p', { class: 'muted' }, 'rename these on your computer (they can’t exist on every platform) and upload again.'), h('ul', { class: 'mini-list' }, issues.slice(0, 30).map((p) => h('li', null, p)), issues.length > 30 && h('li', null, `…and ${issues.length - 30} more`))));
        }
        else if (!s.can_commit && s.files) {
            summary.append(h('p', { class: 'muted' }, 'this matches the current version exactly, so there is nothing to save.'));
        }
        saveBtn.disabled = !(s.can_commit && !state.failures.length);
    }
    async function save() {
        if (busy || !sessionId)
            return;
        busy = true;
        saveBtn.disabled = true;
        error.textContent = '';
        try {
            await post(uploadUrls.commit(sessionId), { message: message.value, mode });
            committed = true;
            dialog.close();
            onDone?.(line, project);
        }
        catch (err) {
            if (err instanceof ApiError && err.status === 404)
                markLost();
            else
                showError(err);
            await refresh();
        }
        finally {
            busy = false;
        }
    }
}
