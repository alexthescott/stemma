// Share dialog: who can see and change a project (owners and admins only).
import { h, clear } from './dom.js';
import { get, post, del, shareUrls, ApiError } from './api.js';

const LEVELS = [
  ['viewer', 'Viewer', 'Can browse, download and fork into a project of their own.'],
  ['editor', 'Editor', 'Can also upload new versions and create lines.'],
  ['owner', 'Owner', 'Can also share the project with others.'],
];
const message = (err) => (err instanceof ApiError ? err.message : 'Something went wrong');

export async function openShareDialog(project, me) {
  const body = h('div', { class: 'stack' });
  const error = h('p', { class: 'error', role: 'alert' });
  const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' },
    h('h2', null, `Share ${project}`),
    h('p', { class: 'muted' }, 'Admins always have access. Everyone else sees only what is shared with them.'),
    body, error,
    h('div', { class: 'row end' }, h('button', { class: 'button primary', onclick: () => dialog.close() }, 'Done'))));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();

  const levelSelect = (value) => h('select', { 'aria-label': 'Access level' },
    LEVELS.map(([v, label]) => h('option', { value: v, selected: v === value }, label)));

  async function render() {
    error.textContent = '';
    let members, people;
    try {
      [{ members }, { people }] = await Promise.all([get(shareUrls.members(project)), get(shareUrls.people)]);
    } catch (err) { error.textContent = message(err); return; }
    clear(body);

    const list = h('ul', { class: 'user-list' });
    if (!members.length) list.append(h('li', { class: 'muted' }, 'Nobody else has access yet.'));
    for (const m of members) {
      const sel = levelSelect(m.access);
      sel.addEventListener('change', async () => {
        try { await post(shareUrls.members(project), { user: m.user, access: sel.value }); await render(); }
        catch (err) { error.textContent = message(err); }
      });
      list.append(h('li', { class: 'user-row' },
        h('div', null, h('strong', null, m.user), m.pending && h('span', { class: 'badge' }, 'invited'),
          m.user === me && h('span', { class: 'muted' }, ' (you)')),
        h('div', { class: 'row' }, sel,
          h('button', { class: 'button small danger', onclick: async () => {
            try { await del(shareUrls.member(project, m.user)); await render(); }
            catch (err) { error.textContent = message(err); }
          } }, 'Remove'))));
    }
    body.append(list);

    const taken = new Set(members.map((m) => m.user));
    const candidates = people.filter((p) => !taken.has(p) && p !== me);
    if (candidates.length) {
      const who = h('select', { 'aria-label': 'Person' }, candidates.map((p) => h('option', { value: p }, p)));
      const level = levelSelect('viewer');
      body.append(h('div', { class: 'add-member' },
        h('strong', null, 'Add someone'),
        h('div', { class: 'row' }, who, level,
          h('button', { class: 'button primary small', onclick: async () => {
            try { await post(shareUrls.members(project), { user: who.value, access: level.value }); await render(); }
            catch (err) { error.textContent = message(err); }
          } }, 'Share')),
        h('p', { class: 'muted' }, LEVELS.map(([, label, hint]) => `${label}: ${hint}`).join(' '))));
    } else {
      body.append(h('p', { class: 'muted' }, 'Everyone on this server already has access. Invite more people from the People page.'));
    }
  }
  await render();
}
