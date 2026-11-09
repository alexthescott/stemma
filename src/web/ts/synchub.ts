// Sync, folders and nodes are one subject (what is where, and what moves when), so they share a
// page: this one. Each section is the screen it always was, shown under a common heading; the
// drill-down screens of a single folder (#/folders/folder, plan, setup) keep their own routes.
import { h, clear, tabStrip } from './dom.js';
import { syncView } from './sync.js';
import { foldersView } from './folders.js';
import { nodesView } from './nodes.js';
import type { Role } from './model.js';

export type HubTab = 'overview' | 'folders' | 'nodes';

const DESCRIPTION: Record<HubTab, string> = {
  overview: 'what this node holds, what came from where, and what a push or pull would do',
  folders: 'folders on the computer hosting this node, kept beside their projects',
  nodes: 'other Stemma nodes you exchange versions with · nothing syncs by itself',
};

export async function syncHubView(root: HTMLElement, tab: HubTab, me: { role: Role; user: string | null }, again: () => unknown) {
  const admin = me.role === 'admin';
  const body = h('div', { class: 'hub-body' });
  clear(root);
  root.append(
    h('div', { class: 'page-head' }, h('h1', null, 'sync'), h('span', { class: 'muted' }, DESCRIPTION[tab])),
    // Folders and nodes belong to whoever administers the computer; everyone else has the overview.
    ...(admin ? [tabStrip('Sync', [
      { href: '#/sync', label: 'overview', current: tab === 'overview' },
      { href: '#/sync/folders', label: 'folders', current: tab === 'folders' },
      { href: '#/sync/nodes', label: 'nodes', current: tab === 'nodes' },
    ])] : []),
    body);
  if (tab !== 'overview' && !admin) {
    body.append(h('div', { class: 'error-box' }, h('h2', null, 'Admins only'), h('p', null, 'Folders and linking nodes are for an admin of this node.')));
    return;
  }
  if (tab === 'folders') await foldersView(body, '', {}, again);
  else if (tab === 'nodes') await nodesView(body);
  else await syncView(body, me);
}
