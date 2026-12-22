import { h, fmtBytes } from './dom.js';
import { del, sendFile, urls } from './api.js';
import { openUploadDialog } from './upload.js';
import { openShareDialog, openAccessDialog } from './share.js';
import { openMergeDialog } from './merge.js';
import { openDeleteLineDialog, openDeletedLinesDialog, openTidyDialog, canDeleteLine, lineNote } from './lines.js';
import { stateLabel } from './folderkit.js';
import { icon } from './icons.js';
import type { Kid } from './dom.js';
import type { Project, ProjectLine, VersionTree } from './model.js';
import { errorText } from './util.js';
import { keepProjectButton } from './offline.js';
import { openPublicLinks } from './sharelinks.js';
import { archiveDialog, deleteDialog, forkDialog } from './projectdialogs.js';
import { hashFor } from './projecttypes.js';
import type { OnDone, UploadTarget } from './projecttypes.js';

interface MoreMenuItem { label: string; href?: string; onclick?: () => unknown; danger?: boolean; disabled?: boolean }

export interface HeaderOptions {
  name: string;
  detail: Project;
  line: string;
  lineNames: string[];
  currentSnap: string | undefined;
  onDone: OnDone;
  canEdit: boolean;
  me: string;
  upload: UploadTarget;
  canMerge: boolean;
  tree: VersionTree | null;
  local: Promise<{ rows: HTMLElement[]; state: string | null }>;
  /** null when this person may not use the button. */
  syncButtons: Promise<HTMLElement | null>[];
}

type Glance = (key: string, label: string, face: Kid[], body: Kid[]) => HTMLButtonElement;

/** The header's chips and their drawers: at most one drawer is open, and Escape closes it. */
function chipDeck() {
  const chips: HTMLButtonElement[] = [];
  const drawers: HTMLElement[] = [];
  const toggle = (chip: HTMLButtonElement, drawer: HTMLElement, open = drawer.hidden) => {
    chips.forEach((c) => c.setAttribute('aria-expanded', 'false'));
    drawers.forEach((d) => { d.hidden = true; });
    if (open) { chip.setAttribute('aria-expanded', 'true'); drawer.hidden = false; }
  };
  const glance: Glance = (key, label, face, body) => {
    const drawer = h('div', { class: `ph-drawer ph-drawer-${key}`, id: `ph-drawer-${key}`, role: 'region', 'aria-label': label, hidden: true }, body);
    const chip: HTMLButtonElement = h('button', {
      type: 'button', class: `chip chip-${key}`, 'aria-expanded': 'false', 'aria-controls': drawer.id,
      onclick: () => toggle(chip, drawer),
    }, face, h('span', { class: 'chip-caret', 'aria-hidden': 'true' }, '\u25be'));
    drawer.addEventListener('keydown', (e) => { if (e.key === 'Escape') { toggle(chip, drawer, false); chip.focus(); } });
    chips.push(chip);
    drawers.push(drawer);
    return chip;
  };
  return { glance, chips, drawers };
}

interface LineHere {
  standing: ProjectLine | undefined;
  /** Merged lines that may be deleted, offered apart in the picker. */
  tidy: ProjectLine[];
  removal: { ok: boolean; why: string };
  deleteHere: () => void;
}

function lineHere(o: HeaderOptions): LineHere {
  const { name, detail, line, me, onDone } = o;
  const standing = detail.lines.find((l) => l.name === line);
  const goneTo = (gone: string) => { if (gone === line) location.hash = hashFor(name, {}); else onDone(); };
  return {
    standing,
    tidy: detail.lines.filter((l) => l.name !== line && l.merged_into && canDeleteLine(detail.access, me, l).ok),
    removal: standing ? canDeleteLine(detail.access, me, standing) : { ok: false, why: '' },
    deleteHere: () => { if (standing) openDeleteLineDialog({ project: name, line: standing, onDone: goneTo }); },
  };
}

/** Hidden until this computer keeps a copy of the project or may sync it. */
function syncGlance(glance: Glance, o: HeaderOptions) {
  const syncMark = h('span', { class: 'chip-mark', 'aria-hidden': 'true' });
  const syncText = h('span', null, 'sync');
  const copies = h('div', { class: 'copies-slot' });
  const syncActions = h('div', { class: 'row wrap ph-drawer-actions' });
  const syncChip = glance('sync', 'sync', [syncMark, icon('sync'), syncText], [copies, syncActions]);
  syncChip.hidden = true;
  o.local.then(({ rows, state }) => {
    if (!rows.length) return;
    copies.append(...rows);
    syncChip.hidden = false;
    if (!state) return;
    syncText.textContent = state === 'not_kept' ? 'not on this computer' : stateLabel(state);
    syncMark.classList.add(state === 'synced' ? 'ok' : state === 'diverged' ? 'diverged' : state === 'not_kept' ? 'none' : 'warn');
    syncChip.classList.toggle('attention', state !== 'synced' && state !== 'not_kept');
  }).catch(() => {});
  for (const b of o.syncButtons) b.then((el) => { if (el) { syncActions.append(el); syncChip.hidden = false; } }).catch(() => {});
}

function lineGlance(glance: Glance, o: HeaderOptions, here: LineHere) {
  const { name, detail, line, currentSnap, onDone, canEdit, me, canMerge } = o;
  const { standing, tidy, removal, deleteHere } = here;
  const option = (l: ProjectLine) => h('option', { value: l.name, selected: l.name === line }, lineNote(l) ? `${l.name} \u00b7 ${lineNote(l)}` : l.name);
  const rest = detail.lines.filter((l) => !tidy.includes(l));
  const picker = h('select', {
    'aria-label': 'Line',
    onchange: (e) => { location.hash = hashFor(name, { line: e.target.value }); },
  }, rest.map(option), tidy.length ? h('optgroup', { label: 'merged, safe to delete' }, tidy.map(option)) : null);
  const others = detail.lines.length - 1;
  const lineChip = glance('line', 'lines', [
    icon('line'), h('span', { class: 'chip-name' }, line),
    others > 0 && h('span', { class: 'muted' }, `+${others}`),
    standing?.merged_into && h('span', { class: 'muted' }, '\u00b7 merged'),
  ], [
    h('div', { class: 'ph-which' },
      h('label', { class: 'picker' }, 'line ', picker),
      standing?.merged_into && h('span', { class: 'badge line-note', title: 'everything on this line is also in the other line' }, `merged into ${standing.merged_into}`),
      canEdit && standing?.merged_into && removal.ok && h('button', { class: 'button small', type: 'button', onclick: deleteHere }, 'delete line\u2026'),
    ),
    h('div', { class: 'row wrap ph-drawer-actions' },
      canMerge && h('button', { class: 'button', type: 'button', onclick: () => openMergeDialog({
        project: name, into: line, lines: o.lineNames, onDone,
        deletable: (l) => { const x = detail.lines.find((y) => y.name === l); return !!x && canDeleteLine(detail.access, me, { ...x, merged_into: line }).ok; },
      }) }, 'merge\u2026'),
      canEdit && currentSnap && h('button', { class: 'button', type: 'button', onclick: () => forkDialog(name, currentSnap) }, 'fork from this version')),
  ]);
  if (standing?.merged_into) lineChip.classList.add('attention');
}

function accessGlance(glance: Glance, o: HeaderOptions) {
  const { name, detail, me } = o;
  const people = detail.member_count ?? (detail.owners || []).length;
  const accessChip = glance('access', 'who can see this', [
    icon('lock'), icon('people'), h('span', null, String(Math.max(people, 1))),
    detail.access === 'viewer' && h('span', { class: 'muted' }, 'view only'),
  ], [
    h('p', null, ownersText(detail)),
    h('div', { class: 'row wrap ph-drawer-actions' },
      h('button', { class: 'button access-chip', type: 'button', onclick: () => openAccessDialog(name, me, { canManage: detail.access === 'owner' }) }, 'who can access'),
      detail.access === 'owner' && h('button', { class: 'button', type: 'button', onclick: () => openShareDialog(name, me) }, 'share')),
  ]);
  accessChip.setAttribute('aria-label', `${ownersText(detail)}${detail.access === 'viewer' ? ', view only' : ''}`);
}

function sizeGlance(glance: Glance, tree: VersionTree | null) {
  if (!tree?.entries.length) return;
  const total = tree.entries.reduce((n, e) => n + e.size, 0);
  const parts = sizeParts(tree);
  glance('size', 'what takes up space', [icon('drive'), h('span', null, fmtBytes(total))], [
    h('p', { class: 'muted' }, `${tree.entries.length} file${tree.entries.length === 1 ? '' : 's'} \u00b7 ${fmtBytes(total)} in this version`),
    h('div', { class: 'size-bar', 'aria-hidden': 'true' }, parts.map((p, i) => h('span', { class: `size-seg s${i}`, style: { flexGrow: String(p.bytes) } }))),
    h('ul', { class: 'plain size-legend' }, parts.map((p, i) => h('li', null,
      h('span', { class: `size-sw s${i}`, 'aria-hidden': 'true' }), p.name, ' ', h('span', { class: 'muted' }, fmtBytes(p.bytes))))),
  ]);
}

function projectMenu(o: HeaderOptions, here: LineHere) {
  const { name, detail, line, currentSnap, onDone, canEdit, me } = o;
  const { standing, tidy, removal, deleteHere } = here;
  return moreMenu([
    currentSnap && { label: 'download version as .zip', href: urls.zip(name, currentSnap) },
    canEdit && standing && line !== 'main' && !standing.remote && (removal.ok
      ? { label: 'delete this line\u2026', onclick: deleteHere }
      : { label: `delete this line (${removal.why})`, disabled: true }),
    tidy.length > 1 && { label: `tidy up merged lines (${tidy.length})\u2026`, onclick: () => openTidyDialog({ project: name, lines: tidy, onDone: () => onDone() }) },
    (detail.deleted_lines || 0) > 0 && canEdit && { label: `deleted lines (${detail.deleted_lines})\u2026`, onclick: () => openDeletedLinesDialog({ project: name, onDone: () => onDone() }) },
    canEdit && { label: detail.cover ? 'change cover photo\u2026' : 'set cover photo\u2026', onclick: () => pickCover(name, onDone) },
    canEdit && detail.cover && { label: 'remove cover photo', onclick: async () => { try { await del(urls.cover(name)); onDone(); } catch (err) { alert(errorText(err)); } } },
    detail.access === 'owner' && { label: 'share', onclick: () => openShareDialog(name, me) },
    canEdit && { label: 'public link\u2026', onclick: () => { void openPublicLinks(name); } },
    detail.access === 'owner' && { label: 'archive\u2026', onclick: () => archiveDialog(name) },
    detail.access === 'owner' && { label: 'delete permanently\u2026', danger: true, onclick: () => deleteDialog(name) },
  ] as MoreMenuItem[]);
}

export function header(o: HeaderOptions) {
  const { name, onDone, canEdit, upload } = o;
  const here = lineHere(o);
  const { glance, chips, drawers } = chipDeck();
  syncGlance(glance, o);
  lineGlance(glance, o, here);
  accessGlance(glance, o);
  sizeGlance(glance, o.tree);
  const bar = h('div', { class: 'ph-bar' },
    h('div', { class: 'ph-title' },
      h('a', { href: '#/', class: 'crumb' }, 'projects'), ' / ',
      h('h1', { class: 'inline' }, name)),
    h('div', { class: 'ph-chips', role: 'group', 'aria-label': 'Project at a glance' }, chips),
    h('div', { class: 'ph-actions' },
      canEdit && h('button', { class: 'button primary', type: 'button', onclick: () => openUploadDialog({ project: name, ...upload, onDone }) }, icon('upload'), 'upload'),
      o.tree && keepProjectButton(name, o.tree),
      projectMenu(o, here)));
  return h('div', { class: 'proj-head' }, bar, drawers);
}

/** The top-level folders and files of a version by size, largest first; the rest summed as "other". */
function sizeParts(tree: VersionTree) {
  const by = new Map<string, number>();
  for (const e of tree.entries) {
    const top = e.path.includes('/') ? `${e.path.slice(0, e.path.indexOf('/'))}/` : e.path;
    by.set(top, (by.get(top) || 0) + e.size);
  }
  const all = [...by].map(([name, bytes]) => ({ name, bytes })).sort((a, b) => b.bytes - a.bytes);
  if (all.length <= 6) return all;
  return [...all.slice(0, 5), { name: `${all.length - 5} more`, bytes: all.slice(5).reduce((n, p) => n + p.bytes, 0) }];
}

function ownersText(detail: Project) {
  const owners = detail.owners || [];
  const text = owners.length ? `owned by ${owners.join(', ')}` : 'no owner';
  return `private · ${text}`;
}

// Any photo works; the server turns it into the same 1-bit dithered plate the built-in covers use.
function pickCover(name: string, onDone: OnDone) {
  const input: HTMLInputElement = h('input', { type: 'file', accept: 'image/*', hidden: true, onchange: async () => {
    const file = input.files![0];
    input.remove();
    if (!file) return;
    try { await sendFile('PUT', urls.cover(name), file); onDone(); } catch (err) { alert(errorText(err)); }
  } });
  document.body.append(input);
  input.click();
}

// Items passed as false are dropped; with none left there is no menu.
function moreMenu(items: MoreMenuItem[]) {
  items = items.filter(Boolean);
  if (!items.length) return null;
  const menu = h('details', { class: 'menu' }, h('summary', { class: 'button icon-only more-button', 'aria-label': 'more', title: 'more' }, icon('more')));
  const close = () => menu.removeAttribute('open');
  const list = h('div', { class: 'menu-list' });
  items.forEach((it, i) => {
    const cls = `menu-item${it.danger ? ' danger' : ''}${it.danger && i ? ' sep' : ''}`;
    list.append(it.href
      ? h('a', { class: cls, href: it.href, download: '', onclick: close }, it.label)
      : h('button', { class: cls, type: 'button', disabled: !!it.disabled, onclick: () => { close(); it.onclick?.(); } }, it.label));
  });
  menu.append(list);
  menu.addEventListener('keydown', (e) => { if (e.key === 'Escape') { close(); menu.querySelector('summary')!.focus(); } });
  // Listening only while open, so a re-rendered page doesn't leave a listener per render behind.
  const outside = (e: MouseEvent) => { if (!menu.isConnected || !menu.contains(e.target as Node)) close(); };
  menu.addEventListener('toggle', () => {
    if (menu.open) document.addEventListener('click', outside);
    else document.removeEventListener('click', outside);
  });
  return menu;
}
