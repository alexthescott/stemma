// Sync, folders and nodes are one subject (what is out of step, and what moves when), so they are one
// page, ordered by urgency instead of by kind of object:
//   needs you   folders that wait for a decision (diverged, line gone, node ahead, merged up)
//   folders     every folder on this computer beside its project
//   projects    what this node holds and what a push or pull would do
// then the settings, each its own plain section:
//   this computer  what it is for (hosting a node, or syncing folders only) and its folders' node
//   reach          who can reach this node (hosts)
//   nodes          other nodes this one exchanges versions with; collapsed until opened
//   accounts       who this computer is signed in as, where; which nodes may sign people in here
// The old tab addresses (#/sync/folders, #/sync/nodes) still work: they scroll to their section. The
// drill-down screens of a single folder (#/folders/folder, plan, setup) keep their own routes.
import { h, windowBox } from './dom.js';
import { get } from './api.js';
import { syncView } from './sync.js';
import { foldersView } from './folders.js';
import { nodesView } from './nodes.js';
import { reachWindow } from './reach.js';
import { accountsSection, computerSection } from './syncsettings.js';
import { instance, localFolders } from './instance.js';
import type { LocalActivity, LocalOverview, FolderSummary, Role } from './model.js';
import { sameDir } from './folderkit.js';
import { enc } from './util.js';

export type HubTab = 'overview' | 'folders' | 'computer' | 'nodes' | 'reach' | 'accounts';

const plural = (n: number, w: string) => `${n} ${w}${n === 1 ? '' : 's'}`;
const base = (p: string) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p;

/** What each waiting folder needs, as a sentence and the one button that starts it. */
function waiting(f: FolderSummary): { text: string; href: string; label: string; primary: boolean } | null {
  const folder = `#/folders/folder?dir=${enc(f.dir)}`;
  switch (f.state) {
    case 'diverged':
      return { text: `${f.merged_into ? `merged into ${f.merged_into} · ` : ''}diverged: ${plural(f.mine, 'file')} changed here, node +${f.behind}`, href: folder,
        label: f.merged_into ? `reconcile with ${f.merged_into}` : 'reconcile', primary: true };
    case 'line_gone':
      return { text: `line “${f.line}” was deleted on the node · files here are untouched`, href: folder, label: 'choose a line', primary: true };
    case 'behind':
      return { text: `${f.merged_into ? `merged into ${f.merged_into} · ` : ''}node is ahead by ${plural(f.behind, 'version')}`, href: `#/folders/plan?dir=${enc(f.dir)}`, label: `bring in ${f.behind}`, primary: false };
    case 'pending':
    case 'synced':
      return f.merged_into ? { text: `line “${f.line}” was merged into ${f.merged_into}`, href: folder, label: `follow ${f.merged_into}…`, primary: false } : null;
    case 'never_synced':
      return { text: 'linked, not synced yet: push it as the first version, or bring the node’s in', href: folder, label: 'open', primary: false };
    default: return null;
  }
}

function needsYou(folders: FolderSummary[]) {
  const rows = folders.map((f) => ({ f, w: waiting(f) })).filter((x) => x.w);
  if (!rows.length) return null;
  // Decisions first (diverged, line gone), then the rest.
  rows.sort((a, b) => Number(b.w!.primary) - Number(a.w!.primary));
  return windowBox(`needs you · ${rows.length}`, h('div', { class: 'hub-needs' }, rows.map(({ f, w }) =>
    h('div', { class: `hub-need${w!.primary ? ' hot' : ''}` },
      h('div', null, h('strong', null, f.project), ' ', h('span', { class: 'muted' }, base(f.dir)), h('br'), h('span', null, w!.text)),
      h('a', { class: `button small${w!.primary ? ' primary' : ''}`, href: w!.href }, w!.label)))), 'hub-needs-win');
}

/** The address of a jump tab: the page itself for projects, else its section. */
const tabAddress = (id: string) => (id === 'projects' ? '#/sync' : `#/sync/${id}`);

export async function syncHubView(root: HTMLElement, tab: HubTab, me: { role: Role; user: string | null }, again: () => unknown) {
  const admin = me.role === 'admin';
  // This computer's folders: only from a browser on it. On a node they are its host's, so its admin
  // only; on a sync-only computer they are the person's own, whatever their role on the node.
  const mine = localFolders() && (admin || instance().kind === 'client');
  const section = (id: string) => h('div', { class: 'hub-section', id: `hub-${id}` });
  const needs = h('div', { class: 'hub-needs-slot' });
  const folders = section('folders');
  const projects = section('projects');
  // Who can reach this node: its admin, at the node's own computer (a change there needs the passkey).
  const hosting = admin && instance().kind === 'host' && instance().store;
  const reach = section('reach');
  const nodes = h('details', { class: 'hub-section hub-nodes', id: 'hub-nodes', open: tab === 'nodes' });
  const nodesBody = h('div', { class: 'hub-section' });
  nodes.append(h('summary', { class: 'button' }, 'nodes · other Stemma nodes you exchange versions with'), nodesBody);
  const computer = section('computer');
  const accounts = section('accounts');
  const settings = admin || mine;

  const jump = (id: string, label: string) => h('a', {
    class: 'tab', href: tabAddress(id),
    onclick: (e: Event) => {
      e.preventDefault();
      if (id === 'nodes') nodes.open = true;
      document.getElementById(`hub-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      history.replaceState(null, '', tabAddress(id));
    },
  }, label);

  root.replaceChildren(
    h('div', { class: 'page-head' }, h('h1', null, 'sync'),
      h('span', { class: 'muted' }, 'what is out of step, and what moves when · nothing syncs by itself')),
    h('nav', { class: 'tabs', 'aria-label': 'Jump to' },
      ...(mine ? [jump('folders', 'folders')] : []), jump('projects', 'projects'),
      ...(settings ? [jump('computer', 'this computer')] : []), ...(hosting ? [jump('reach', 'reach')] : []),
      ...(admin ? [jump('nodes', 'nodes')] : []), ...(mine || hosting ? [jump('accounts', 'accounts')] : [])),
    needs, ...(mine ? [folders] : []), projects, ...(settings ? [computer] : []), ...(hosting ? [reach] : []),
    ...(admin ? [nodes] : []), ...(mine || hosting ? [accounts] : []));

  const jobs: Promise<unknown>[] = [syncView(projects, me)];
  const failedIn = (el: HTMLElement) => (e: unknown) => el.append(h('p', { class: 'error' }, String(e)));
  if (settings) jobs.push(computerSection(mine).then((ws) => computer.append(...ws), failedIn(computer)));
  if (mine || hosting) {
    jobs.push(accountsSection({ mine, hosting, refresh: () => { void again(); } })
      .then((ws) => accounts.append(...ws), failedIn(accounts)));
  }
  if (hosting) jobs.push(reachWindow().then((w) => reach.append(w), (e) => reach.append(h('p', { class: 'error' }, String(e)))));
  if (mine) {
    jobs.push(foldersView(folders, '', {}, again));
    jobs.push(Promise.all([get<LocalOverview>('/api/local/overview'), get<LocalActivity>('/api/local/activity').catch(() => null)]).then(([ov, act]) => {
      // A folder some process is syncing right now needs nothing from the person.
      const moving = (f: FolderSummary) => !!act?.busy.some((b) => sameDir(b.folder, f.dir));
      const w = needsYou((ov.folders || []).filter((f) => !moving(f)));
      if (w) needs.append(w);
    }, () => {}));
  }
  if (admin) {
    // Loaded when opened: each linked node is asked what it allows, which takes a moment.
    let loaded = false;
    const loadNodes = () => {
      if (loaded || !nodes.open) return;
      loaded = true;
      nodesView(nodesBody).catch((e) => nodesBody.append(h('p', { class: 'error' }, String(e))));
    };
    nodes.addEventListener('toggle', loadNodes);
    loadNodes();
  }
  await Promise.all(jobs);
  if (tab !== 'overview') document.getElementById(`hub-${tab}`)?.scrollIntoView({ block: 'start' });
}
