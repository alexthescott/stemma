// Upload dialog: drop a folder, files or a .zip, review what changed, save a new version.
import { h, clear, fmtBytes } from './dom.js';
import { get, post, del, sendFile, uploadUrls, ApiError } from './api.js';

const CONCURRENCY = 3;
// Big files go up in pieces so a dropped connection resumes instead of starting over.
const PIECE_SIZE = 8 * 1024 * 1024;
const PIECE_THRESHOLD = 32 * 1024 * 1024;
const MAX_RETRIES = 6;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- collecting what the user dropped or picked ----

const readBatch = (reader) => new Promise((res, rej) => reader.readEntries(res, rej));
const fileOf = (entry) => new Promise((res, rej) => entry.file(res, rej));

async function walk(entry, prefix, out) {
  if (entry.isFile) {
    out.push({ file: await fileOf(entry), path: prefix + entry.name });
  } else if (entry.isDirectory) {
    const reader = entry.createReader();
    for (;;) {
      const batch = await readBatch(reader); // readEntries returns chunks until empty
      if (!batch.length) break;
      for (const child of batch) await walk(child, `${prefix}${entry.name}/`, out);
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
    for (const f of dataTransfer.files) out.push({ file: f, path: f.name });
    return out;
  }
  for (const entry of entries) if (entry) await walk(entry, '', out);
  return out;
}

export function collectPicked(fileList) {
  return [...fileList].map((f) => ({ file: f, path: f.webkitRelativePath || f.name }));
}

/** Like the CLI, the folder you dropped isn't part of the paths: strip a lone top-level folder. */
export function stripCommonRoot(items) {
  if (!items.length || !items.every((i) => i.path.includes('/'))) return { items, root: null };
  const root = items[0].path.split('/')[0];
  if (!items.every((i) => i.path.startsWith(`${root}/`))) return { items, root: null };
  return { items: items.map((i) => ({ ...i, path: i.path.slice(root.length + 1) })), root };
}

// ---- drop anywhere on a project page ----

let context = null; // {project, line, onDone} set by the project view
export function setUploadContext(ctx) { context = ctx; }

let overlay = null;
let depth = 0;
function showOverlay(on) {
  if (!overlay) {
    overlay = h('div', { class: 'drop-overlay', 'aria-hidden': 'true' }, h('div', null, 'Drop files, a folder or a .zip to upload a new version'));
    document.body.append(overlay);
  }
  overlay.classList.toggle('visible', on);
}
const hasFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');

export function installGlobalDrop() {
  window.addEventListener('dragenter', (e) => { if (context && hasFiles(e)) { depth++; showOverlay(true); } });
  window.addEventListener('dragleave', (e) => { if (context && hasFiles(e) && --depth <= 0) { depth = 0; showOverlay(false); } });
  window.addEventListener('dragover', (e) => { if (context && hasFiles(e)) e.preventDefault(); });
  window.addEventListener('drop', async (e) => {
    depth = 0;
    showOverlay(false);
    if (!context || !hasFiles(e) || e.defaultPrevented) return;
    e.preventDefault();
    const items = await collectDropped(e.dataTransfer);
    openUploadDialog({ ...context, items });
  });
}

// ---- the dialog ----

export function openUploadDialog({ project, line, createFrom = null, onDone, items = [] }) {
  let sessionId = null;
  let aborted = false;
  let busy = false;
  let committed = false;
  let mode = 'merge'; // the non-destructive default: replacing removes files you didn't upload
  let zipChoice = 'unpack';
  const totalBytes = () => state.queue.reduce((n, q) => n + q.file.size, 0);
  const state = { queue: [], rootNote: null, done: 0, doneBytes: 0, failures: [] };

  const note = h('p', { class: 'muted' });
  const progress = h('progress', { max: 1, value: 0, hidden: true });
  const progressText = h('p', { class: 'muted', hidden: true });
  const summary = h('div', { class: 'upload-summary', 'aria-live': 'polite' });
  const error = h('p', { class: 'error', role: 'alert' });
  const message = h('textarea', { rows: 2, placeholder: 'What changed? (optional)', 'aria-label': 'Version message' });
  const modeBox = h('fieldset', { class: 'modes', hidden: true });
  const zipBox = h('fieldset', { class: 'modes', hidden: true });
  let phase = 'save'; // 'upload' = a lone .zip waiting for the go-ahead
  const saveBtn = h('button', { type: 'button', class: 'button primary', disabled: true, onclick: () => (phase === 'upload' ? startUpload() : save()) }, 'Save version');
  const cancelBtn = h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'Cancel');

  const pickFolder = h('input', { type: 'file', webkitdirectory: true, hidden: true, onchange: (e) => add(collectPicked(e.target.files)) });
  const pickFiles = h('input', { type: 'file', multiple: true, hidden: true, onchange: (e) => add(collectPicked(e.target.files)) });
  const zone = h('div', { class: 'dropzone' },
    h('p', null, h('strong', null, 'Drop a folder, files or a .zip here')),
    h('div', { class: 'row' },
      h('button', { type: 'button', class: 'button', onclick: () => pickFolder.click() }, 'Choose folder'),
      h('button', { type: 'button', class: 'button', onclick: () => pickFiles.click() }, 'Choose files or .zip')),
    pickFolder, pickFiles);
  zone.addEventListener('dragover', (e) => e.preventDefault());
  zone.addEventListener('drop', async (e) => {
    e.preventDefault(); e.stopPropagation();
    depth = 0; showOverlay(false);
    add(await collectDropped(e.dataTransfer));
  });

  const radio = (name, value, label, hint, checked, onchange) => h('label', { class: 'radio' },
    h('input', { type: 'radio', name, value, checked, onchange: () => onchange(value) }),
    h('span', null, h('strong', null, label), h('br'), h('span', { class: 'muted' }, hint)));

  modeBox.append(h('legend', null, 'How should this upload apply?'),
    radio('mode', 'merge', 'Add or overwrite only these files', 'Everything else in the current version is kept.', true, (v) => { mode = v; refresh(); }),
    radio('mode', 'replace', 'Replace the whole version', 'The new version contains exactly what you uploaded; files you did not upload are left out of it (older versions keep them).', false, (v) => { mode = v; refresh(); }));
  zipBox.append(h('legend', null, 'This is a .zip file'),
    radio('zip', 'unpack', 'Unpack it', 'Use the files inside the zip.', true, (v) => { zipChoice = v; }),
    radio('zip', 'keep', 'Keep it as a file', 'Store the .zip itself in the project.', false, (v) => { zipChoice = v; }));

  const dialog = h('dialog', { class: 'wide' },
    h('div', { class: 'stack' },
      h('h2', null, 'Upload a new version'),
      h('p', { class: 'muted' }, createFrom
        ? `Goes onto your own line \u201C${line}\u201D (started from \u201C${createFrom}\u201D the first time). An owner can merge it in later. Nothing changes until you save.`
        : `To ${project}, line ${line}. Nothing changes until you save.`),
      zone, note, progress, progressText, zipBox, modeBox, summary, message, error,
      h('div', { class: 'row end' }, cancelBtn, saveBtn)));

  dialog.addEventListener('close', async () => {
    aborted = true;
    if (sessionId && !committed) { try { await del(uploadUrls.abort(sessionId)); } catch { /* expired */ } }
    dialog.remove();
  });
  document.body.append(dialog);
  dialog.showModal();
  if (items.length) add(items);

  async function ensureSession() {
    if (sessionId) return sessionId;
    const r = await post(uploadUrls.create(project), { line, create_from: createFrom });
    sessionId = r.id;
    return sessionId;
  }

  function showError(err) {
    error.textContent = err instanceof ApiError ? err.message : 'Something went wrong';
  }

  async function add(newItems) {
    if (busy || !newItems.length) return;
    error.textContent = '';
    const single = newItems.length === 1 && /\.zip$/i.test(newItems[0].file.name) && !newItems[0].path.includes('/');
    if (single) {
      zipBox.hidden = false;
      state.queue = newItems.map((i) => ({ ...i, zip: true }));
      note.textContent = `${newItems[0].file.name} · ${fmtBytes(newItems[0].file.size)}`;
      phase = 'upload';
      saveBtn.textContent = 'Upload';
      saveBtn.disabled = false;
      return;
    }
    const { items: stripped, root } = stripCommonRoot(newItems);
    state.queue = stripped;
    state.rootNote = root;
    note.textContent = `${stripped.length} file${stripped.length === 1 ? '' : 's'} · ${fmtBytes(totalBytes())}` +
      (root ? ` · using the contents of “${root}”` : '');
    await startUpload();
  }

  async function startUpload() {
    if (busy) return;
    busy = true;
    zone.classList.add('disabled');
    saveBtn.disabled = true;
    phase = 'save';
    saveBtn.textContent = 'Save version';
    zipBox.hidden = true;
    try {
      const id = await ensureSession();
      progress.hidden = false; progressText.hidden = false;
      const zipItem = state.queue.find((q) => q.zip);
      if (zipItem && zipChoice === 'unpack') {
        await sendFile('POST', uploadUrls.zip(id), zipItem.file, (loaded) => tick(loaded, zipItem.file.size));
        state.doneBytes = zipItem.file.size;
      } else {
        await uploadAll(id);
      }
      progressText.textContent = state.failures.length ? `${state.failures.length} file(s) could not be uploaded` : 'Upload complete';
      modeBox.hidden = false;
      await refresh();
    } catch (err) {
      showError(err);
    } finally {
      busy = false;
    }
  }

  function tick(loaded, size) {
    const total = totalBytes() || size;
    const sofar = state.doneBytes + loaded;
    progress.value = Math.min(1, sofar / total);
    progressText.textContent = `${fmtBytes(sofar)} of ${fmtBytes(total)}`;
  }

  async function uploadAll(id) {
    let next = 0;
    const inflight = new Map();
    const worker = async () => {
      while (!aborted && next < state.queue.length) {
        const item = state.queue[next++];
        const key = Symbol();
        inflight.set(key, 0);
        const report = (loaded) => {
          inflight.set(key, loaded);
          tick([...inflight.values()].reduce((a, b) => a + b, 0), item.file.size);
        };
        try {
          if (item.file.size >= PIECE_THRESHOLD) await uploadInPieces(id, item, report);
          else await sendFile('PUT', uploadUrls.file(id, item.path), item.file, report);
        } catch (err) {
          // Name problems are shown in the summary; anything else is a failed transfer.
          if (!(err instanceof ApiError && err.status === 422)) state.failures.push(`${item.path}: ${err.message}`);
        }
        inflight.delete(key);
        state.doneBytes += item.file.size;
        state.done++;
      }
    };
    await Promise.all(Array.from({ length: CONCURRENCY }, worker));
  }

  /** Appends the file piece by piece; after a failure asks the server how much it has and carries on. */
  async function uploadInPieces(id, item, report) {
    const size = item.file.size;
    const created = await post(uploadUrls.parts(id), { path: item.path, size });
    if (created.skipped) return;
    const part = created.part;
    let offset = created.offset;
    let failures = 0;
    while (offset < size && !aborted) {
      const end = Math.min(size, offset + PIECE_SIZE);
      try {
        const r = await sendFile('PATCH', uploadUrls.part(id, part, offset), item.file.slice(offset, end), (loaded) => report(offset + loaded));
        offset = r.offset;
        failures = 0;
      } catch (err) {
        if (err instanceof ApiError && err.status === 409 && typeof err.body?.offset === 'number') { offset = err.body.offset; continue; }
        const retryable = !(err instanceof ApiError) || err.status === 0 || err.status >= 500 || err.status === 408 || err.status === 429;
        if (!retryable || ++failures > MAX_RETRIES) throw err;
        progressText.textContent = `Connection problem, retrying (${failures}/${MAX_RETRIES})\u2026`;
        await sleep(Math.min(15000, 500 * 2 ** failures));
        try { offset = (await get(uploadUrls.partStatus(id, part))).offset; } catch { /* the loop tries again */ }
      }
    }
    if (!aborted) await finishPart(id, part);
  }

  /** Safe to repeat: if an earlier attempt succeeded and only its reply was lost, the part is gone (404) and that means done. */
  async function finishPart(id, part) {
    let failures = 0;
    for (;;) {
      try {
        await post(uploadUrls.partFinish(id, part));
        return;
      } catch (err) {
        if (err instanceof ApiError && err.status === 404 && failures > 0) return;
        const retryable = !(err instanceof ApiError) || err.status === 0 || err.status >= 500;
        if (!retryable || ++failures > MAX_RETRIES) throw err;
        progressText.textContent = `Connection problem, retrying (${failures}/${MAX_RETRIES})\u2026`;
        await sleep(Math.min(15000, 500 * 2 ** failures));
      }
    }
  }

  async function refresh() {
    if (!sessionId || aborted) return;
    try {
      const s = await get(uploadUrls.summary(sessionId, mode));
      renderSummary(s);
    } catch (err) {
      showError(err);
    }
  }

  function list(title, names, total) {
    if (!total) return null;
    return h('details', null, h('summary', null, `${title} (${total})`),
      h('ul', { class: 'mini-list' }, names.map((n) => h('li', null, n)), total > names.length && h('li', { class: 'muted' }, `…and ${total - names.length} more`)));
  }

  function renderSummary(s) {
    clear(summary);
    const parts = [];
    if (s.added) parts.push(`${s.added} new`);
    if (s.modified) parts.push(`${s.modified} changed`);
    if (s.removed) parts.push(`${s.removed} removed`);
    if (s.unchanged) parts.push(`${s.unchanged} unchanged`);
    // Build through h(): Element.append(null) would add the literal text "null".
    summary.append(h('div', null,
      h('p', { class: 'summary-line' }, parts.length ? parts.join(' · ') : 'Nothing to upload yet'),
      s.stripped_root && h('p', { class: 'muted' }, `Using the contents of “${s.stripped_root}”.`),
      s.skipped ? h('p', { class: 'muted' }, `${s.skipped} junk file${s.skipped === 1 ? '' : 's'} skipped (.DS_Store, Backup folders, …).`) : null,
      list('New files', s.examples.added, s.added),
      list('Changed files', s.examples.modified, s.modified),
      list('Removed files', s.examples.removed, s.removed),
      s.warnings.map((w) => h('p', { class: 'muted' }, w))));
    const issues = [...s.problems, ...state.failures];
    if (issues.length) {
      summary.append(h('div', { class: 'error-box' },
        h('strong', null, 'This can’t be saved yet'),
        h('p', { class: 'muted' }, 'Rename these on your computer (they can’t exist on every platform) and upload again.'),
        h('ul', { class: 'mini-list' }, issues.slice(0, 30).map((p) => h('li', null, p)), issues.length > 30 && h('li', null, `…and ${issues.length - 30} more`))));
    } else if (!s.can_commit && s.files) {
      summary.append(h('p', { class: 'muted' }, 'This matches the current version exactly, so there is nothing to save.'));
    }
    saveBtn.disabled = !(s.can_commit && !state.failures.length);
  }

  async function save() {
    if (busy || !sessionId) return;
    busy = true;
    saveBtn.disabled = true;
    error.textContent = '';
    try {
      await post(uploadUrls.commit(sessionId), { message: message.value, mode });
      committed = true;
      dialog.close();
      onDone?.(line);
    } catch (err) {
      showError(err);
      await refresh();
    } finally {
      busy = false;
    }
  }
}
