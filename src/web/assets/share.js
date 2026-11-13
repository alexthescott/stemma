// Share dialog: who can see and change a project (owners only).
import { h, clear } from './dom.js';
import { get, post, del, shareUrls, ApiError } from './api.js';
import { avatar } from './avatar.js';
const LEVELS = [
    ['viewer', 'Viewer', 'Can browse, download and fork into a project of their own.'],
    ['editor', 'Editor', 'Can also upload new versions and create lines.'],
    ['owner', 'Owner', 'Can also share the project with others.'],
];
const message = (err) => (err instanceof ApiError ? err.message : 'something went wrong');
const LEVEL_LABEL = { owner: 'Owner', editor: 'Editor', viewer: 'Viewer' };
// Read-only view of who owns a project and who else can see it. Any member may open it;
// owners get a button through to the share dialog.
export async function openAccessDialog(project, me, { canManage = false } = {}) {
    const body = h('div', { class: 'stack' });
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, `Who can see ${project}`), body, h('div', { class: 'row end' }, canManage && h('button', { class: 'button', onclick: () => { dialog.close(); openShareDialog(project, me); } }, 'manage sharing…'), h('button', { class: 'button primary', onclick: () => dialog.close() }, 'done'))));
    dialog.addEventListener('close', () => dialog.remove());
    document.body.append(dialog);
    dialog.showModal();
    try {
        const { you, members } = await get(shareUrls.access(project));
        const order = { owner: 0, editor: 1, viewer: 2 };
        const sorted = [...members].sort((a, b) => order[a.access] - order[b.access] || a.user.localeCompare(b.user));
        body.append(h('p', null, `you are ${you === 'owner' ? 'an owner' : you === 'editor' ? 'an editor' : 'a viewer'} of this project.`), h('p', { class: 'muted' }, 'it is private: only the people below can see it, admins included.'), h('ul', { class: 'user-list' }, sorted.map((m) => h('li', { class: 'user-row' }, h('div', { class: 'user-who' }, avatar(m.user, 32), h('strong', null, m.user), m.user === me && h('span', { class: 'muted' }, ' (you)'), m.pending && h('span', { class: 'badge' }, 'invited')), h('span', null, m.creator && h('span', { class: 'badge' }, 'creator'), h('span', { class: m.access === 'owner' ? 'badge line' : 'badge' }, LEVEL_LABEL[m.access] || m.access))))));
    }
    catch (err) {
        body.append(h('p', { class: 'error', role: 'alert' }, message(err)));
    }
}
export async function openShareDialog(project, me) {
    const body = h('div', { class: 'stack' });
    const error = h('p', { class: 'error', role: 'alert' });
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, `Share ${project}`), h('p', { class: 'muted' }, 'this project is private: only the people listed here can see it, admins included. a project always keeps at least one owner, and its creator stays an owner.'), body, error, h('div', { class: 'row end' }, h('button', { class: 'button primary', onclick: () => dialog.close() }, 'done'))));
    dialog.addEventListener('close', () => dialog.remove());
    document.body.append(dialog);
    dialog.showModal();
    const levelSelect = (value) => h('select', { 'aria-label': 'Access level' }, LEVELS.map(([v, label]) => h('option', { value: v, selected: v === value }, label)));
    async function render() {
        error.textContent = '';
        let members, people;
        try {
            [{ members }, { people }] = await Promise.all([get(shareUrls.members(project)), get(shareUrls.people)]);
        }
        catch (err) {
            error.textContent = message(err);
            return;
        }
        clear(body);
        const list = h('ul', { class: 'user-list' });
        if (!members.length)
            list.append(h('li', { class: 'muted' }, 'nobody else has access yet.'));
        for (const m of members) {
            // The creator always stays an owner: show that, offer nothing to change.
            if (m.creator) {
                list.append(h('li', { class: 'user-row' }, h('div', { class: 'user-who' }, avatar(m.user, 32), h('strong', null, m.user), m.user === me && h('span', { class: 'muted' }, ' (you)')), h('div', { class: 'row' }, h('span', { class: 'badge' }, 'creator'), h('span', { class: 'badge line' }, 'Owner'))));
                continue;
            }
            const sel = levelSelect(m.access);
            sel.addEventListener('change', async () => {
                try {
                    await post(shareUrls.members(project), { user: m.user, access: sel.value });
                    await render();
                }
                catch (err) {
                    error.textContent = message(err);
                }
            });
            list.append(h('li', { class: 'user-row' }, h('div', { class: 'user-who' }, avatar(m.user, 32), h('strong', null, m.user), m.pending && h('span', { class: 'badge' }, 'invited'), m.user === me && h('span', { class: 'muted' }, ' (you)')), h('div', { class: 'row' }, sel, h('button', { class: 'button small danger', onclick: async () => {
                    try {
                        await del(shareUrls.member(project, m.user));
                        await render();
                    }
                    catch (err) {
                        error.textContent = message(err);
                    }
                } }, 'Remove'))));
        }
        body.append(list);
        const taken = new Set(members.map((m) => m.user));
        const candidates = people.filter((p) => !taken.has(p) && p !== me);
        if (candidates.length) {
            const who = h('select', { 'aria-label': 'Person' }, candidates.map((p) => h('option', { value: p }, p)));
            const level = levelSelect('viewer');
            body.append(h('div', { class: 'add-member' }, h('strong', null, 'Add someone'), h('div', { class: 'row' }, who, level, h('button', { class: 'button primary small', onclick: async () => {
                    try {
                        await post(shareUrls.members(project), { user: who.value, access: level.value });
                        await render();
                    }
                    catch (err) {
                        error.textContent = message(err);
                    }
                } }, 'Share')), h('p', { class: 'muted' }, LEVELS.map(([, label, hint]) => `${label}: ${hint}`).join(' '))));
        }
        else {
            body.append(h('p', { class: 'muted' }, 'everyone on this server already has access. invite more people from the people page.'));
        }
    }
    await render();
}
