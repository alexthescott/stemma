// Login and project list views.
import { h, clear } from './dom.js';
import { get, post, login, ApiError } from './api.js';
import { hashFor } from './project.js';

export function loginView(root, onLoggedIn) {
  const error = h('p', { class: 'error', role: 'alert' });
  const name = h('input', { type: 'text', name: 'name', autocomplete: 'username', required: true, autofocus: true });
  const password = h('input', { type: 'password', name: 'password', autocomplete: 'current-password', required: true });
  clear(root);
  root.append(h('main', { class: 'login' },
    h('h1', null, 'Stemma'),
    h('form', { class: 'stack', onsubmit: async (e) => {
      e.preventDefault();
      error.textContent = '';
      try {
        const r = await login(name.value, password.value);
        onLoggedIn(r);
      } catch (err) {
        error.textContent = err instanceof ApiError ? err.message : 'Could not reach the server';
      }
    } },
      h('label', null, 'Name', name),
      h('label', null, 'Password', password),
      error,
      h('button', { class: 'button primary', type: 'submit' }, 'Log in'))));
}

export async function projectsView(root) {
  const { projects } = await get('/api/projects');
  clear(root);
  const list = h('ul', { class: 'project-list' });
  for (const p of projects) {
    const main = p.lines.find((l) => l.name === 'main');
    list.append(h('li', null, h('a', { class: 'card', href: hashFor(p.name) },
      h('span', { class: 'card-title' }, p.name),
      p.forked_from && h('span', { class: 'badge fork' }, 'forked from ', p.forked_from.project || 'another project'),
      p.access !== 'owner' && h('span', { class: 'badge' }, p.access === 'viewer' ? 'view only' : p.access),
      h('span', { class: 'muted' }, `${p.lines.length} line${p.lines.length === 1 ? '' : 's'}${main?.head ? '' : ' · empty'}`))));
  }
  root.append(
    h('div', { class: 'page-head' }, h('h1', null, 'Projects'),
      h('button', { class: 'button primary', onclick: () => newProjectDialog() }, 'New project')),
    projects.length ? list : h('p', { class: 'muted' }, 'No projects yet.'));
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

