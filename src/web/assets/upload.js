import { h, clear, fmtBytes, whenClosed } from './dom.js';
import { get, post, del, uploadUrls, ApiError } from './api.js';
import { uploadQueue, uploadZip } from './uploadtransfer.js';
import { planNames } from './names.js';
import { applyNameChoice, createProjectNamed, failuresView, nameChoiceView, radio, summaryView } from './uploadviews.js';
import { errorText } from './util.js';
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
/** Entries must be grabbed before any await. */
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
let context = null;
let claims = 0;
/** Where a drop goes now (read by the UI check). */
export const uploadContextNow = () => context;
/** Clears the drop target; every navigation starts here, which voids earlier claims. */
export function setUploadContext(ctx) { claims++; context = ctx; }
/** Taken when a page starts loading; setting through it does nothing once the person has moved on,
 *  so a slow page that finishes late can't make drops elsewhere upload into it. */
export function claimUploadContext() {
    const mine = claims;
    return (ctx) => { if (mine === claims)
        context = ctx; };
}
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
            ? 'drop a folder to start a new project'
            : 'drop files, a folder or a .zip to upload a new version';
    }
    overlay.classList.toggle('visible', on);
}
const hasFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
/** The open upload dialog's way to take more files; a drop beside it goes there, not to a second one. */
let openDialogAdd = null;
export function installGlobalDrop() {
    window.addEventListener('dragenter', (e) => { if (context && !openDialogAdd && hasFiles(e)) {
        depth++;
        showOverlay(true);
    } });
    window.addEventListener('dragleave', (e) => { if (context && hasFiles(e) && --depth <= 0) {
        depth = 0;
        showOverlay(false);
    } });
    // Taken on every page, even ones that take no uploads: a file the page leaves alone is opened by
    // the browser in place of the app. A drop zone inside the page has already taken it.
    window.addEventListener('dragover', (e) => {
        if (!hasFiles(e) || e.defaultPrevented)
            return;
        e.preventDefault();
        if (!context && !openDialogAdd)
            e.dataTransfer.dropEffect = 'none';
    });
    window.addEventListener('drop', async (e) => {
        depth = 0;
        showOverlay(false);
        if (!hasFiles(e) || e.defaultPrevented)
            return;
        e.preventDefault();
        const target = openDialogAdd || (context ? (items) => openUploadDialog({ ...context, items }) : null);
        if (!target)
            return;
        target(await collectDropped(e.dataTransfer));
    });
}
function dropZone(onItems) {
    const pick = (e) => onItems(collectPicked(e.target.files));
    const pickFolder = h('input', { type: 'file', webkitdirectory: true, hidden: true, onchange: pick });
    const pickFiles = h('input', { type: 'file', multiple: true, hidden: true, onchange: pick });
    const zone = h('div', { class: 'dropzone' }, h('p', null, h('strong', { class: 'drag-hint' }, 'drop a folder, files or a .zip here')), h('div', { class: 'row' }, h('button', { type: 'button', class: 'button', onclick: () => pickFolder.click() }, 'choose folder'), h('button', { type: 'button', class: 'button', onclick: () => pickFiles.click() }, 'choose files or .zip')), pickFolder, pickFiles);
    zone.addEventListener('dragover', (e) => e.preventDefault());
    zone.addEventListener('drop', async (e) => {
        e.preventDefault();
        e.stopPropagation();
        depth = 0;
        showOverlay(false);
        onItems(await collectDropped(e.dataTransfer));
    });
    return zone;
}
function dialogIntro({ creating, project, line, createFrom }) {
    if (creating)
        return 'drop a folder and it becomes a project, with its first version. nothing is created until you click upload.';
    if (createFrom)
        return `goes onto your own line \u201C${line}\u201D (started from \u201C${createFrom}\u201D the first time). an owner can merge it in later. nothing changes until you save.`;
    return `to ${project}, line ${line}. nothing changes until you save.`;
}
/** Opened on first use. Until committed, closing the dialog or starting over abandons it, so the
  *  node can let go of what was sent. */
class UploadSession {
    id = null;
    committed = false;
    line;
    createFrom;
    constructor(line, createFrom) {
        this.line = line;
        this.createFrom = createFrom;
    }
    get started() { return this.id !== null; }
    async open(project) {
        if (!this.id)
            this.id = (await post(uploadUrls.create(project), { line: this.line, create_from: this.createFrom })).id;
        return this.id;
    }
    summary(mode) { return get(uploadUrls.summary(this.id, mode)); }
    async commit(message, mode) {
        await post(uploadUrls.commit(this.id), { message, mode });
        this.committed = true;
    }
    async abandon() {
        if (this.id && !this.committed) {
            try {
                await del(uploadUrls.abort(this.id));
            }
            catch { /* expired or already gone */ }
        }
        this.id = null;
    }
}
function modeChoices(onChange) {
    return [h('legend', null, 'how should this upload apply?'),
        radio('mode', 'merge', 'add or overwrite only these files', 'everything else in the current version is kept.', true, onChange),
        radio('mode', 'replace', 'replace the whole version', 'the new version contains exactly what you uploaded; files you did not upload are left out of it (older versions keep them).', false, onChange)];
}
function zipChoices(onChange) {
    return [h('legend', null, 'this is a .zip file'),
        radio('zip', 'unpack', 'unpack it', 'use the files inside the zip.', true, onChange),
        radio('zip', 'keep', 'keep it as a file', 'store the .zip itself in the project.', false, onChange)];
}
/** The dialog's status and choice elements, empty and (where they wait for a step) hidden. */
function dialogParts() {
    return {
        note: h('p', { class: 'muted' }),
        progress: h('progress', { max: 1, value: 0, hidden: true }),
        progressText: h('p', { class: 'muted', hidden: true }),
        summary: h('div', { class: 'upload-summary', 'aria-live': 'polite' }),
        failBox: h('div', { class: 'upload-failed', 'aria-live': 'polite', hidden: true }),
        error: h('p', { class: 'error', role: 'alert' }),
        message: h('textarea', { rows: 2, placeholder: 'what changed? (optional)', 'aria-label': 'Version message' }),
        modeBox: h('fieldset', { class: 'modes', hidden: true }),
        zipBox: h('fieldset', { class: 'modes', hidden: true }),
        namesBox: h('fieldset', { class: 'modes', hidden: true }),
    };
}
/** One .zip dropped on its own (not inside a folder): offered to unpack. */
function isLoneZip(items) {
    return items.length === 1 && /\.zip$/i.test(items[0].file.name) && !items[0].path.includes('/');
}
function queueNote(files, bytes, root, into) {
    return `${files} file${files === 1 ? '' : 's'} · ${fmtBytes(bytes)}` +
        (root ? ` · using the contents of “${root}”` : '') + (into ? ` · into “${into}”` : '');
}
function doneNote(failed) {
    return failed ? `${failed} file${failed === 1 ? '' : 's'} didn\u2019t upload` : 'upload complete';
}
export function openUploadDialog({ project = null, line = 'main', createFrom = null, onDone, items = [], newProject = false, into = '' }) {
    // With no project yet, the dialog creates one (named after the folder) when the upload starts.
    const creating = !project;
    let nameTouched = false;
    const session = new UploadSession(line, createFrom);
    let aborted = false;
    let busy = false;
    let mode = 'merge'; // the non-destructive default: replacing removes files you didn't upload
    let zipChoice = 'unpack';
    let nameChoice = 'rename'; // what to do with names Windows can't have: keep every file, or leave them out
    const totalBytes = () => state.queue.reduce((n, q) => n + q.file.size, 0);
    const state = { queue: [], rootNote: null, done: 0, doneBytes: 0, failures: [], lost: false };
    const { note, progress, progressText, summary, failBox, error, message, modeBox, zipBox, namesBox } = dialogParts();
    // 'upload': waiting for the go-ahead (a lone .zip, a new project's name, or names to settle).
    let phase = 'save';
    const saveBtn = h('button', { type: 'button', class: 'button primary', disabled: true, onclick: () => (phase === 'upload' ? startUpload() : save()) }, 'save version');
    const cancelBtn = h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel');
    const nameInput = h('input', { type: 'text', autocomplete: 'off', maxlength: 120, oninput: () => { nameTouched = true; } });
    const nameBox = h('label', { hidden: !creating }, 'project name', nameInput);
    const zone = dropZone((picked) => add(picked));
    modeBox.append(...modeChoices((v) => { mode = v; refresh(); }));
    zipBox.append(...zipChoices((v) => { zipChoice = v; }));
    function askToUpload(enabled) {
        phase = 'upload';
        saveBtn.textContent = creating ? 'create project and upload' : 'upload';
        saveBtn.disabled = !enabled;
    }
    function askToSave() {
        phase = 'save';
        saveBtn.textContent = creating ? 'save first version' : 'save version';
        saveBtn.disabled = true;
    }
    function showNameChoice(plan) {
        clear(namesBox);
        namesBox.append(...nameChoiceView(plan, nameChoice, (v) => { nameChoice = v; }));
        namesBox.hidden = false;
    }
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, creating ? 'start a new project' : 'upload a new version'), h('p', { class: 'muted' }, dialogIntro({ creating, project, line, createFrom })), zone, nameBox, note, namesBox, progress, progressText, zipBox, modeBox, failBox, summary, message, error, h('div', { class: 'row end' }, cancelBtn, saveBtn)));
    whenClosed(dialog, async () => {
        if (openDialogAdd === addMore)
            openDialogAdd = null;
        aborted = true;
        await session.abandon();
    });
    document.body.append(dialog);
    dialog.showModal();
    const addMore = (more) => { void add(more); };
    openDialogAdd = addMore;
    if (items.length)
        add(items);
    /** Creates the project first when this dialog starts one. */
    async function ensureSession() {
        if (!session.started && !project) {
            project = await createProjectNamed(nameInput.value.trim());
            nameInput.value = project;
        }
        return session.open(project);
    }
    function showError(err) {
        error.textContent = errorText(err);
    }
    async function add(newItems) {
        if (busy && newItems.length) {
            error.textContent = 'this upload is still going: drop the rest once it is saved';
            return;
        }
        if (!newItems.length)
            return;
        error.textContent = '';
        if (creating && !nameTouched)
            nameInput.value = suggestProjectName(newItems);
        if (isLoneZip(newItems)) {
            zipBox.hidden = false;
            state.queue = newItems.map((i) => ({ ...i, zip: true }));
            note.textContent = `${newItems[0].file.name} · ${fmtBytes(newItems[0].file.size)}` + (into ? ` · a .zip is unpacked at the top level, not inside “${into}”` : '');
            askToUpload(true);
            return;
        }
        const { items: unplaced, root } = stripCommonRoot(newItems);
        const stripped = into ? unplaced.map((i) => ({ ...i, path: `${into}/${i.path}` })) : unplaced;
        state.queue = stripped;
        state.rootNote = root;
        note.textContent = queueNote(stripped.length, totalBytes(), root, into);
        state.namePlan = planNames(stripped);
        if (state.namePlan.bad.length)
            showNameChoice(state.namePlan);
        else
            namesBox.hidden = true;
        if (creating || state.namePlan.bad.length) {
            askToUpload(true);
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
        askToSave();
        zipBox.hidden = true;
        namesBox.hidden = true;
        applyNameChoice(state, nameChoice);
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
            nameInput.disabled = session.started;
            if (!session.started) {
                // Nothing was sent yet: let the person fix the problem and try again (or drop something else).
                zone.classList.remove('disabled');
                askToUpload(state.queue.length > 0);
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
        progressText.textContent = doneNote(state.failures.length);
        modeBox.hidden = false;
        await refresh();
    }
    function noteFailure(item, err) {
        if (err instanceof ApiError && err.status === 404)
            state.lost = true;
        state.failures.push({ item, message: err instanceof Error ? err.message : String(err) });
    }
    function markLost() {
        state.lost = true;
        if (!state.failures.length)
            state.failures = state.queue.map((item) => ({ item, message: 'the node no longer has this upload' }));
    }
    async function refresh() {
        if (!session.started || aborted)
            return;
        renderFailures();
        if (state.lost) {
            clear(summary);
            saveBtn.disabled = true;
            return;
        }
        try {
            renderSummary(await session.summary(mode));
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
    function renderFailures() {
        clear(failBox);
        failBox.hidden = !state.failures.length;
        if (state.failures.length)
            failBox.append(failuresView(state, () => retryFailed(), () => dialog.close()));
    }
    async function retryFailed() {
        if (busy || !state.failures.length)
            return;
        busy = true;
        saveBtn.disabled = true;
        error.textContent = '';
        let items = state.failures.map((f) => f.item);
        if (state.lost) {
            await session.abandon();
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
    function renderSummary(s) {
        clear(summary);
        summary.append(...summaryView(s));
        saveBtn.disabled = !(s.can_commit && !state.failures.length);
    }
    async function save() {
        if (busy || !session.started)
            return;
        busy = true;
        saveBtn.disabled = true;
        error.textContent = '';
        try {
            await session.commit(message.value, mode);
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
