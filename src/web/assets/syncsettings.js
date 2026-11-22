// The settings half of the sync page, one plain section each: what this computer is, and who is
// signed in where. (Reach and nodes have their own sections: reach.ts and nodes.ts.)
import { h, windowBox } from './dom.js';
import { get, post } from './api.js';
import { thisComputerWindows } from './foldersetup.js';
import { signinRow } from './nodes.js';
import { instance } from './instance.js';
import { errorText } from './util.js';
/** What this computer is for, said first and plainly, then (on its own computer) the choices for
 *  its folders: which node they sync with and what it keeps. */
export async function computerSection(mine) {
    const host = instance().kind !== 'client' && instance().store;
    const card = h('div', { class: 'ls-card sel role-card' }, h('span', null, h('strong', null, host ? 'hosting a node' : 'syncing folders only'), h('br'), h('span', { class: 'muted' }, host
        ? 'it keeps every version of its projects, and other computers sign in and sync with it. who can reach it is under reach.'
        : 'real folders for your daw; every version stays on the node it syncs with.')));
    const how = h('p', { class: 'muted' }, host
        ? 'who can reach it, the nodes it is linked with and who may sign in are the sections below.'
        : 'to keep full history here too, set up a node on it with stemma init.');
    const role = windowBox('this computer is', [h('div', { class: 'ls-cards' }, card), how], 'role-win');
    if (!mine)
        return [role];
    const err = h('p', { class: 'error', role: 'alert' });
    return [role, err, h('div', { class: 'hub-this-computer' }, ...await thisComputerWindows(err))];
}
/** One node this computer is signed in to: as whom, and which of its projects show here. */
function remoteRow(r, refresh) {
    const err = h('p', { class: 'error', role: 'alert' });
    const pick = (value, title, text) => h('label', { class: `ls-card${r.scope === value ? ' sel' : ''}` }, h('input', { type: 'radio', name: `scope-${r.server}`, value, checked: r.scope === value ? true : null, onchange: async () => {
            err.textContent = '';
            try {
                await post('/api/local/scope', { server: r.server, scope: value });
                refresh();
            }
            catch (e) {
                err.textContent = errorText(e);
            }
        } }), h('span', null, h('strong', null, title), h('br'), h('span', { class: 'muted' }, text)));
    const signOut = h('button', { class: 'button small', type: 'button', onclick: async () => {
            if (!confirm(`sign this computer out of ${r.server}? folders that sync with it stop syncing until you sign in again. nothing in them is deleted.`))
                return;
            err.textContent = '';
            signOut.disabled = true;
            try {
                await post('/api/local/signout', { server: r.server });
                refresh();
            }
            catch (e) {
                err.textContent = errorText(e);
                signOut.disabled = false;
            }
        } }, 'sign out');
    const state = r.state ?? 'signed_in';
    const label = state === 'sign_in_again' ? 'sign in again' : state === 'unreachable' ? 'not reachable from here' : state === 'error' ? 'problem' : 'signed in';
    const also = r.addresses?.length ? h('p', { class: 'muted ls-path' }, `also answers at ${r.addresses.join(', ')}`) : null;
    return h('div', { class: 'stack account-remote' }, h('div', { class: 'ls-row' }, h('span', null, h('strong', null, r.server), ' ', h('span', { class: 'muted' }, `signed in as ${r.user}`), state === 'signed_in' ? null : h('span', { class: 'sync-state ls-offline' }, ` ${label}`)), signOut), state === 'sign_in_again' ? h('p', { class: 'muted' }, 'the node no longer accepts this computer, for example because the password changed there. sign out, then sign in again under this computer.') : null, also, r.error ? h('p', { class: 'error' }, r.error) : null, h('div', { class: 'ls-cards' }, pick('projects', 'projects i bring in', 'the sync page lists only what this computer follows; anything else shared stays out of the way.'), pick('node', 'everything shared with me', 'every project the node shares with you is listed, ready to bring in. nothing downloads until you ask.')), err);
}
/** Who is signed in where: this computer's sign-ins (on its own computer), and for a node's admin,
 *  which paired nodes may sign their people in here. */
export async function accountsSection(opts) {
    const out = [];
    if (opts.mine) {
        const ov = await get('/api/local/overview');
        out.push(windowBox('this computer is signed in to', [
            h('p', { class: 'muted' }, 'these are your accounts on other nodes, one per node. they are separate from links between nodes: unlinking does not sign you out, and signing out does not unlink.'),
            ov.remotes.length
                ? h('div', { class: 'stack' }, ov.remotes.map((r) => remoteRow(r, opts.refresh)))
                : h('p', { class: 'muted' }, 'no node yet. connect to one under this computer.')
        ], 'accounts-win'));
    }
    if (opts.hosting) {
        const { peers } = await get('/api/nodes');
        // The people each node has signed in here; they are accounts on this node, removed on its accounts page.
        const people = await get('/api/users').then((r) => r.users, () => []);
        const through = (name) => people.filter((u) => u.home === name).map((u) => u.name);
        out.push(windowBox('sign in here with another node', [
            h('p', { class: 'muted' }, 'people with an account on a linked node can sign in here with it, if you allow that node. they see only the projects you share with them. ', h('a', { href: '#/users' }, 'accounts on this node')),
            peers.length
                ? h('div', { class: 'stack' }, peers.map((p) => h('div', { class: 'stack' }, h('strong', null, p.name), signinRow(p, opts.refresh), h('p', { class: 'muted' }, through(p.name).length
                    ? `signed in here through ${p.name}: ${through(p.name).join(', ')}. remove one on the accounts page; unlinking ${p.name} signs them all out.`
                    : `nobody has signed in here through ${p.name}.`))))
                : h('p', { class: 'muted' }, 'no linked nodes yet. link one under nodes.')
        ], 'vouch-win'));
    }
    return out;
}
