// Layout and routes: docs/decisions/2026-11-30-web-sync-page.md
import { h } from './dom.js';
import { get } from './api.js';
import { nodesView } from './nodes.js';
import { reachWindow } from './reach.js';
import { accountsSection, computerSection } from './syncsettings.js';
import { instance, localFolders, machineAdmin } from './instance.js';
import type { LocalOverview, NodesOverview, ReachState, Role } from './model.js';

export type SetupSection = 'computer' | 'reach' | 'nodes' | 'accounts';
const SECTIONS: SetupSection[] = ['computer', 'reach', 'nodes', 'accounts'];

export const isSetupAddress = (sub: string) => sub === 'setup' || (SECTIONS as string[]).includes(sub);

const sectionAddress = (id: SetupSection) => `#/sync/${id}`;

export async function syncSetupView(root: HTMLElement, sub: string, me: { role: Role; user: string | null }, again: () => unknown) {
  const admin = machineAdmin(me.role);
  const mine = localFolders() && (admin || instance().kind === 'client');
  const hosting = admin && instance().kind === 'host' && instance().store;
  const settings = admin || mine;

  const section = (id: SetupSection) => h('div', { class: 'hub-section setup-section', id: `hub-${id}` });
  const computer = section('computer');
  const reach = section('reach');
  const nodes = h('div', { class: 'hub-section setup-section', id: 'hub-nodes' });
  const accounts = section('accounts');
  const shown: [SetupSection, HTMLElement][] = [
    ...(settings ? [['computer', computer] as [SetupSection, HTMLElement]] : []),
    ...(hosting ? [['reach', reach] as [SetupSection, HTMLElement]] : []),
    ...(admin ? [['nodes', nodes] as [SetupSection, HTMLElement]] : []),
    ...(mine || hosting ? [['accounts', accounts] as [SetupSection, HTMLElement]] : []),
  ];

  const values = new Map<SetupSection, HTMLElement>();
  const rail = h('nav', { class: 'setup-rail', 'aria-label': 'Setup sections' }, ...shown.map(([id]) => {
    const value = h('span', { class: 'muted setup-rail-value' });
    values.set(id, value);
    return h('a', {
      class: 'setup-rail-link', href: sectionAddress(id),
      onclick: (e: Event) => {
        e.preventDefault();
        document.getElementById(`hub-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' });
        history.replaceState(null, '', sectionAddress(id));
      },
    }, h('strong', null, id === 'computer' ? 'this computer' : id), value);
  }));
  const setValue = (id: SetupSection, text: string) => { const v = values.get(id); if (v) v.textContent = text; };
  setValue('computer', instance().kind !== 'client' && instance().store ? 'hosting a node' : 'syncing folders only');

  root.replaceChildren(
    h('div', { class: 'page-head' }, h('h1', null, 'setup'),
      h('span', { class: 'muted' }, 'what this computer is, who can reach it, who it talks to · most of this is set once')),
    h('p', null, h('a', { href: '#/sync', class: 'setup-back' }, '← sync')),
    shown.length ? h('div', { class: 'setup-layout' }, rail, h('div', { class: 'setup-body' }, ...shown.map(([, el]) => el)))
      : h('p', { class: 'muted setup-elsewhere' }, me.role === 'admin'
        ? 'this node’s setup (who can reach it, the nodes it links to, its accounts) is changed at the node’s own computer, not from another device.'
        : 'nothing here is yours to set up.'));

  const failedIn = (el: HTMLElement) => (e: unknown) => el.append(h('p', { class: 'error' }, String(e)));
  const jobs: Promise<unknown>[] = [];
  if (settings) jobs.push(computerSection(mine, () => { void again(); }).then((ws) => computer.append(...ws), failedIn(computer)));
  if (mine || hosting) {
    jobs.push(accountsSection({ mine, hosting, refresh: () => { void again(); } }).then((ws) => accounts.append(...ws), failedIn(accounts)));
    if (mine) {
      get<LocalOverview>('/api/local/overview').then((ov) => setValue('accounts',
        ov.remotes.length ? `${ov.remotes[0].user} on ${ov.remotes[0].server}` : 'no node yet'), () => {});
    }
  }
  if (hosting) {
    jobs.push(reachWindow().then((w) => reach.append(w), failedIn(reach)));
    get<ReachState>('/api/reach').then((r) => setValue('reach', r.mode === 'local' ? 'only this computer' : r.mode === 'tailnet' ? 'my tailnet' : 'the internet'), () => {});
  }
  if (admin) {
    jobs.push(nodesView(nodes).catch(failedIn(nodes)));
    get<NodesOverview>('/api/nodes').then((n) => setValue('nodes', `${n.peers.length} linked`), () => {});
  }
  await Promise.all(jobs);
  if (SECTIONS.includes(sub as SetupSection)) document.getElementById(`hub-${sub}`)?.scrollIntoView({ block: 'start' });
}
