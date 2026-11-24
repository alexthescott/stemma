// Setup: the settings half of the sync page, on its own screen (#/sync/setup). They are set once and
// read rarely, so they do not sit in the way of the day-to-day page (synchub.ts). One plain section
// each, with a rail that jumps between them and shows each one's current value:
//   this computer  what it is for (hosting a node, or syncing folders only) and its folders' node
//   reach          who can reach this node (hosts)
//   nodes          other nodes this one exchanges versions with; loaded when opened
//   accounts       who this computer is signed in as, where; which nodes may sign people in here
// The old section addresses (#/sync/nodes, #/sync/reach, ...) open this screen at that section.
import { h } from './dom.js';
import { get } from './api.js';
import { nodesView } from './nodes.js';
import { reachWindow } from './reach.js';
import { accountsSection, computerSection } from './syncsettings.js';
import { instance, localFolders, machineAdmin } from './instance.js';
const SECTIONS = ['computer', 'reach', 'nodes', 'accounts'];
/** True for the sub-addresses of #/sync that open the setup screen. */
export const isSetupAddress = (sub) => sub === 'setup' || SECTIONS.includes(sub);
const sectionAddress = (id) => `#/sync/${id}`;
export async function syncSetupView(root, sub, me, again) {
    const admin = machineAdmin(me.role);
    const mine = localFolders() && (admin || instance().kind === 'client');
    const hosting = admin && instance().kind === 'host' && instance().store;
    const settings = admin || mine;
    const section = (id) => h('div', { class: 'hub-section setup-section', id: `hub-${id}` });
    const computer = section('computer');
    const reach = section('reach');
    const nodes = h('div', { class: 'hub-section setup-section', id: 'hub-nodes' });
    const accounts = section('accounts');
    const shown = [
        ...(settings ? [['computer', computer]] : []),
        ...(hosting ? [['reach', reach]] : []),
        ...(admin ? [['nodes', nodes]] : []),
        ...(mine || hosting ? [['accounts', accounts]] : []),
    ];
    // The rail: one link per section, each with what it is set to now (filled in as it is learned).
    const values = new Map();
    const rail = h('nav', { class: 'setup-rail', 'aria-label': 'Setup sections' }, ...shown.map(([id]) => {
        const value = h('span', { class: 'muted setup-rail-value' });
        values.set(id, value);
        return h('a', {
            class: 'setup-rail-link', href: sectionAddress(id),
            onclick: (e) => {
                e.preventDefault();
                document.getElementById(`hub-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' });
                history.replaceState(null, '', sectionAddress(id));
            },
        }, h('strong', null, id === 'computer' ? 'this computer' : id), value);
    }));
    const setValue = (id, text) => { const v = values.get(id); if (v)
        v.textContent = text; };
    setValue('computer', instance().kind !== 'client' && instance().store ? 'hosting a node' : 'syncing folders only');
    root.replaceChildren(h('div', { class: 'page-head' }, h('h1', null, 'setup'), h('span', { class: 'muted' }, 'what this computer is, who can reach it, who it talks to · most of this is set once')), h('p', null, h('a', { href: '#/sync', class: 'setup-back' }, '← sync')), shown.length ? h('div', { class: 'setup-layout' }, rail, h('div', { class: 'setup-body' }, ...shown.map(([, el]) => el)))
        : h('p', { class: 'muted setup-elsewhere' }, me.role === 'admin'
            ? 'this node’s setup (who can reach it, the nodes it links to, its accounts) is changed at the node’s own computer, not from another device.'
            : 'nothing here is yours to set up.'));
    const failedIn = (el) => (e) => el.append(h('p', { class: 'error' }, String(e)));
    const jobs = [];
    if (settings)
        jobs.push(computerSection(mine).then((ws) => computer.append(...ws), failedIn(computer)));
    if (mine || hosting) {
        jobs.push(accountsSection({ mine, hosting, refresh: () => { void again(); } }).then((ws) => accounts.append(...ws), failedIn(accounts)));
        if (mine) {
            get('/api/local/overview').then((ov) => setValue('accounts', ov.remotes.length ? `${ov.remotes[0].user} on ${ov.remotes[0].server}` : 'no node yet'), () => { });
        }
    }
    if (hosting) {
        jobs.push(reachWindow().then((w) => reach.append(w), failedIn(reach)));
        get('/api/reach').then((r) => setValue('reach', r.mode === 'local' ? 'only this computer' : r.mode === 'tailnet' ? 'my tailnet' : 'the internet'), () => { });
    }
    if (admin) {
        jobs.push(nodesView(nodes).catch(failedIn(nodes)));
        get('/api/nodes').then((n) => setValue('nodes', `${n.peers.length} linked`), () => { });
    }
    await Promise.all(jobs);
    if (SECTIONS.includes(sub))
        document.getElementById(`hub-${sub}`)?.scrollIntoView({ block: 'start' });
}
