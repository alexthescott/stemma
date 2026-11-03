// Login and project list views.
import { h, clear, windowBox, fmtDate } from './dom.js';
import { get, post, login, urls, ApiError } from './api.js';
import { hashFor, deleteDialog } from './project.js';
import { openUploadDialog, setUploadContext, collectPicked } from './upload.js';
import { passkeysSupported, loginWithPasskey, PasskeyCancelled } from './webauthn.js';

export function loginView(root, onLoggedIn) {
  const error = h('p', { class: 'error', role: 'alert' });
  const name = h('input', { type: 'text', name: 'name', autocomplete: 'username', required: true, autofocus: true });
  const password = h('input', { type: 'password', name: 'password', autocomplete: 'current-password', required: true });
  const submit = h('button', { class: 'button primary', type: 'submit' }, 'Log in');
  // Shown only once the server confirms a passkey relying party covers this host.
  const passkey = h('button', { class: 'button', type: 'button', hidden: true, onclick: async () => {
    error.textContent = '';
    passkey.disabled = true;
    try {
      onLoggedIn(await loginWithPasskey());
    } catch (err) {
      if (!(err instanceof PasskeyCancelled)) {
        error.textContent = err instanceof ApiError ? err.message : 'Passkey sign-in failed';
      }
      passkey.disabled = false;
    }
  } }, 'Sign in with a passkey');
  const passkeyRow = h('div', { class: 'passkey-row', hidden: true },
    h('span', { class: 'or-line', 'aria-hidden': 'true' }, 'or'), passkey);
  if (passkeysSupported()) {
    get('/api/webauthn/available').then((r) => {
      if (r.enabled) { passkey.hidden = false; passkeyRow.hidden = false; }
    }).catch(() => {});
  }
  clear(root);
  root.append(h('main', { class: 'login' },
    windowBox('Stemma \u00b7 Log in', [
      h('img', { class: 'logo', src: '/favicon.svg', alt: '', width: 56, height: 56 }),
      h('h1', null, 'Stemma'),
      h('p', { class: 'tagline' }, 'Every version of your work, kept. Fork any of them and carry on.'),
      h('form', { class: 'stack', onsubmit: async (e) => {
        e.preventDefault();
        error.textContent = '';
        submit.disabled = true;
        try {
          const r = await login(name.value, password.value);
          onLoggedIn(r);
        } catch (err) {
          error.textContent = err instanceof ApiError ? err.message : 'Could not reach the server';
          submit.disabled = false;
        }
      } },
        h('label', null, 'Name', name),
        h('label', null, 'Password', password),
        error,
        submit,
        passkeyRow)], 'login-card'),
    h('p', { class: 'login-foot muted' }, 'Self-hosted \u00b7 your files stay on your own machine')));
}

// A stable colour per project name, so cards are recognisable at a glance.
function hueOf(name) {
  let n = 0;
  for (const ch of name) n = (n * 31 + ch.codePointAt(0)) % 360;
  return n;
}

function card(p) {
  const main = p.lines.find((l) => l.name === 'main');
  const lines = `${p.lines.length} line${p.lines.length === 1 ? '' : 's'}`;
  const art = h('span', { class: 'card-art', 'aria-hidden': 'true', 'data-art': String(hueOf(p.name) % 4) },
    h('span', { class: 'art-mark' }, [...p.name][0]?.toUpperCase() || '?'));
  return h('li', null, h('a', { class: 'card project-card', href: hashFor(p.name) },
    art,
    h('span', { class: 'card-body' },
      h('span', { class: 'card-top' },
        h('span', { class: 'card-title' }, p.name),
        p.forked_from && h('span', { class: 'badge fork' }, 'fork')),
      h('span', { class: 'muted' }, main?.head || p.lines.some((l) => l.head) ? lines : `${lines} \u00b7 empty`),
      p.forked_from && h('span', { class: 'muted' }, 'from ', p.forked_from.project || 'another project'),
      p.access !== 'owner' && h('span', { class: 'badges' }, h('span', { class: 'badge' }, p.access === 'viewer' ? 'view only' : p.access)))));
}

export async function projectsView(root) {
  const { projects } = await get('/api/projects');
  clear(root);
  const onDone = (_line, project) => { location.hash = hashFor(project); };
  // Dropping a folder anywhere on this page starts a project from it.
  setUploadContext({ newProject: true, line: 'main', onDone });
  const start = (items) => openUploadDialog({ onDone, items });
  const pickFolder = h('input', { type: 'file', webkitdirectory: true, hidden: true, onchange: (e) => start(collectPicked(e.target.files)) });
  const pickFiles = h('input', { type: 'file', multiple: true, hidden: true, onchange: (e) => start(collectPicked(e.target.files)) });

  const hero = h('section', { class: 'hero-drop' },
    h('div', { class: 'hero-icon', 'aria-hidden': 'true' }, '\u2934'),
    h('div', { class: 'hero-text' },
      h('h2', null, projects.length ? 'Start something new' : 'Drop a folder to begin'),
      h('p', { class: 'muted' }, 'Drag a folder (a DAW session, an album, an art set) anywhere onto this page. It becomes a project with its first version.')),
    h('div', { class: 'row wrap' },
      h('button', { class: 'button primary', onclick: () => pickFolder.click() }, 'Choose folder'),
      h('button', { class: 'button', onclick: () => pickFiles.click() }, 'Files or .zip'),
      h('button', { class: 'button', onclick: () => newProjectDialog() }, 'Empty project')),
    pickFolder, pickFiles);

  const list = h('ul', { class: 'project-list' }, projects.map(card));
  const { projects: archived } = await get('/api/archived-projects');
  root.append(windowBox('Stemma \u00b7 Library', [
    h('div', { class: 'page-head' }, h('h1', null, 'Stemma'),
      projects.length > 0 && h('span', { class: 'muted' }, `${projects.length} project${projects.length === 1 ? '' : 's'}`)),
    hero,
    projects.length ? list : null,
    archived.length ? archivedSection(archived, () => projectsView(root)) : null], 'library-win'));
}

// Archived projects: hidden from the list, history and files kept. Restore, or delete for good.
function archivedSection(archived, refresh) {
  const row = (p) => h('li', { class: 'archived-row' },
    h('span', { class: 'fname' }, p.name),
    h('span', { class: 'muted' }, `archived ${fmtDate(p.archived_at)}`),
    p.access === 'owner' && h('span', { class: 'row' },
      h('button', { class: 'button small', onclick: async (e) => {
        e.target.disabled = true;
        try { await post(urls.restore(p.name)); refresh(); } catch (err) { e.target.disabled = false; alert(err instanceof ApiError ? err.message : 'Something went wrong'); }
      } }, 'Restore'),
      h('button', { class: 'button small danger', onclick: () => deleteDialog(p.name, null, refresh) }, 'Delete permanently\u2026')));
  return h('details', { class: 'archived' },
    h('summary', null, `Archived (${archived.length})`),
    h('ul', { class: 'archived-list' }, archived.map(row)));
}

function newProjectDialog() {
  const input = h('input', { type: 'text', required: true, autocomplete: 'off' });
  const error = h('p', { class: 'error', role: 'alert' });
  const dialog = h('dialog', null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
    e.preventDefault();
    try {
      await post('/api/projects', { name: input.value.trim() });
      dialog.close();
      location.hash = hashFor(input.value.trim());
    } catch (err) { error.textContent = err instanceof ApiError ? err.message : 'Something went wrong'; }
  } },
    h('h2', null, 'New project'), h('label', null, 'Name', input), error,
    h('div', { class: 'row end' },
      h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'Cancel'),
      h('button', { type: 'submit', class: 'button primary' }, 'Create'))));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  input.focus();
}

