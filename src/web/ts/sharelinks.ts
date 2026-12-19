// The owner's side of public share links (docs/decisions/2026-12-19-share-links.md): turn them on,
// make one, revoke one. The address is shown once, when it is made: only its hash is kept.
import { h, clear, whenClosed, fmtDate } from './dom.js';
import { get, post, del } from './api.js';
import { errorText } from './util.js';

interface Link { id: number; path: string | null; expires_at: number; allow_download: boolean; created_by: string; created_at: number; version: string }
interface Links { enabled: boolean; is_owner: boolean; max_days: number; links: Link[] }

const base = (project: string) => `/api/projects/${encodeURIComponent(project)}/shares`;

/** `path`: one file of the newest version; absent for all of it. */
export async function openPublicLinks(project: string, path?: string) {
  const body = h('div', { class: 'stack' });
  const error = h('p', { class: 'error', role: 'alert' });
  const dialog: HTMLDialogElement = h('dialog', { class: 'wide public-links' }, h('div', { class: 'stack' },
    h('h2', null, path ? `public link: ${path.split('/').pop()}` : `public link: ${project}`),
    body, error,
    h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button primary', onclick: () => dialog.close() }, 'done'))));
  whenClosed(dialog);
  document.body.append(dialog);
  dialog.showModal();

  const fail = (e: unknown) => { error.textContent = errorText(e); };
  async function render(fresh?: string) {
    error.textContent = '';
    let data: Links;
    try { data = await get<Links>(base(project)); } catch (e) { fail(e); return; }
    clear(body);
    if (!data.enabled) {
      body.append(h('p', { class: 'muted' }, 'public links are off for this project. a link lets anyone who has it and its password listen, without an account, until it expires.'));
      if (data.is_owner) {
        body.append(h('button', { type: 'button', class: 'button', onclick: () => post(`${base(project)}/enable`, { on: true }).then(() => render(), fail) }, 'turn on public links'));
      } else {
        body.append(h('p', { class: 'muted' }, 'an owner of the project turns this on.'));
      }
      return;
    }
    if (fresh) {
      const full = new URL(fresh, location.origin).toString();
      const field: HTMLInputElement = h('input', { type: 'text', readonly: true, value: full, 'aria-label': 'Link address', class: 'link-url' });
      body.append(h('div', { class: 'stack fresh-link' },
        h('p', null, 'the link is ready. copy it now: it can’t be shown again.'),
        field,
        h('button', { type: 'button', class: 'button small', onclick: () => { field.select(); (navigator.clipboard?.writeText(full) ?? Promise.reject(new Error('no clipboard'))).catch(() => { error.textContent = 'could not copy: select the address and copy it by hand.'; }); } }, 'copy'),
        h('p', { class: 'muted' }, 'send the password separately.')));
    }
    const password: HTMLInputElement = h('input', { type: 'password', autocomplete: 'new-password', 'aria-label': 'Password for the link', placeholder: 'password (8 or more characters)' });
    const days: HTMLInputElement = h('input', { type: 'number', min: 1, max: data.max_days, value: 7, 'aria-label': 'Days until it expires' });
    const download: HTMLInputElement = h('input', { type: 'checkbox' });
    const form = h('form', { class: 'stack' },
      h('label', null, 'password', password),
      h('label', null, 'expires in (days)', days),
      h('label', { class: 'check' }, download, ' offer a download button'),
      h('div', { class: 'row end' }, h('button', { type: 'submit', class: 'button primary' }, 'make link')));
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const make = form.querySelector<HTMLButtonElement>('button[type=submit]')!;
      make.disabled = true; // a second press would make a second link and lose the first address
      post<{ url: string }>(base(project), { password: password.value, days: Number(days.value), allow_download: download.checked, ...(path ? { path } : {}) })
        .then((r) => { void render(r.url); }, (err) => { make.disabled = false; fail(err); });
    });
    body.append(h('p', { class: 'muted' }, `it opens the newest version${path ? ' of this file' : ''} as it is now; later uploads aren’t included.`), form);
    if (data.links.length) {
      body.append(h('h3', null, 'live links'), h('ul', { class: 'user-list' }, data.links.map((l) => h('li', { class: 'user-row' },
        h('span', null, `${l.path ? l.path.split('/').pop() : 'whole project'} · by ${l.created_by} · until ${fmtDate(l.expires_at)}${l.allow_download ? ' · download on' : ''}`),
        h('button', { type: 'button', class: 'button small', 'aria-label': `Revoke link ${l.id}`, onclick: () => del(`${base(project)}/${l.id}`).then(() => render(), fail) }, 'revoke')))));
    }
    if (data.is_owner) {
      body.append(h('button', { type: 'button', class: 'linklike', onclick: () => {
        if (confirm('Turn off public links? Every link of this project stops working at once.')) post(`${base(project)}/enable`, { on: false }).then(() => render(), fail);
      } }, 'turn off public links'));
    }
  }
  await render();
}
