// Each person's own folders on the project list (docs/spec.md, "Project folders"). Nobody else
// sees them; moving a project in or out changes nothing about the project.
import { h } from './dom.js';
import { post, del, urls } from './api.js';
import { openMenu } from './contextmenu.js';
import { formDialog } from './formdialog.js';
import type { Project, ProjectFolder } from './model.js';
import { errorText } from './util.js';

const folderUrl = (id: number) => `/api/project-folders/${id}`;

export function newFolderDialog(refresh: () => void, then?: (f: ProjectFolder) => Promise<unknown>) {
  const input = h('input', { type: 'text', required: true, autocomplete: 'off', maxlength: '64' });
  formDialog({
    title: 'new folder', ok: 'create', focus: input,
    body: [h('label', null, 'name', input),
      h('p', { class: 'muted' }, 'only you see your folders. moving a project into one changes nothing for anyone else.')],
    submit: async (close) => {
      const f = await post<ProjectFolder>('/api/project-folders', { name: input.value.trim() });
      if (then) await then(f);
      close();
      refresh();
    },
  });
}

function renameDialog(f: ProjectFolder, refresh: () => void) {
  const input = h('input', { type: 'text', required: true, autocomplete: 'off', maxlength: '64', value: f.name });
  formDialog({
    title: 'rename folder', ok: 'rename', focus: input,
    body: [h('label', null, 'name', input)],
    submit: async (close) => {
      await post(folderUrl(f.id), { name: input.value.trim() });
      close();
      refresh();
    },
  });
}

function deleteDialog(f: ProjectFolder, count: number, refresh: () => void) {
  formDialog({
    title: `delete folder \u201C${f.name}\u201D?`, ok: 'delete folder', okClass: 'button danger',
    body: [h('p', null, count
      ? `${count === 1 ? 'its project moves' : `its ${count} projects move`} back to the top of your list. no project or file is deleted.`
      : 'it is empty. no project or file is deleted.')],
    submit: async (close) => {
      await del(folderUrl(f.id));
      close();
      refresh();
    },
  });
}

const place = (project: string, folder: number | null) => post(urls.folder(project), { folder });

/** One project's menu: which folder it sits in, and (for editors) a different picture. */
export function openMoveMenu(p: Project, folders: ProjectFolder[], at: { x: number; y: number }, restore: Element | null, refresh: () => void) {
  const go = (folder: number | null) => async () => {
    try { await place(p.name, folder); refresh(); } catch (err) { alert(errorText(err)); }
  };
  const reroll = async () => {
    try { await post(urls.plate(p.name)); refresh(); } catch (err) { alert(errorText(err)); }
  };
  openMenu({
    x: at.x, y: at.y, restore, label: `${p.name} actions`,
    items: [
      { heading: 'move to folder' },
      ...folders.map((f) => ({ label: f.name, checked: p.folder === f.id, onclick: go(f.id) })),
      { label: 'no folder', checked: p.folder == null, onclick: go(null) },
      { sep: true },
      { label: 'new folder\u2026', onclick: () => newFolderDialog(refresh, (f) => place(p.name, f.id)) },
      // A cover photo hides the generated picture, so there is nothing to change then.
      (p.access === 'owner' || p.access === 'editor') && !p.cover && { sep: true },
      (p.access === 'owner' || p.access === 'editor') && !p.cover && { label: 'new picture', hint: 'for everyone', onclick: reroll },
    ],
  });
}

/** A small button beside a project card that opens its menu. */
export function moveButton(p: Project, folders: ProjectFolder[], refresh: () => void) {
  const b = h('button', { type: 'button', class: 'card-move', 'aria-label': `${p.name} actions`, 'aria-haspopup': 'menu', title: 'folder and picture' }, '\u22EF');
  b.addEventListener('click', (e) => {
    e.preventDefault();
    const r = b.getBoundingClientRect();
    openMoveMenu(p, folders, { x: r.left, y: r.bottom + 4 }, b, refresh);
  });
  return b;
}

export const folderHref = (id: number) => `#/?folder=${id}`;

const counted = (n: number) => `${n} project${n === 1 ? '' : 's'}`;

/** A 1-bit folder: a tab and a dithered body, drawn in CSS. */
const glyph = () => h('span', { class: 'folder-glyph', 'aria-hidden': 'true' }, h('span', { class: 'folder-tab' }), h('span', { class: 'folder-body' }));

/** A folder on the project list: smaller than a project card, and opens to its projects. */
export function folderTile(f: ProjectFolder, count: number) {
  return h('li', null, h('a', { class: 'folder-tile', href: folderHref(f.id) },
    glyph(),
    h('span', { class: 'folder-text' },
      h('span', { class: 'folder-name' }, f.name),
      h('span', { class: 'muted' }, count ? counted(count) : 'empty'))));
}

/** The head of an open folder: the way back, its name, rename and delete. */
export function folderHead(f: ProjectFolder, count: number, refresh: () => void) {
  return h('div', { class: 'folder-head' },
    h('a', { class: 'folder-back', href: '#/' }, '\u2190 all projects'),
    h('div', { class: 'page-head' },
      h('h1', { class: 'row center' }, glyph(), f.name),
      h('div', { class: 'row center' },
        h('span', { class: 'muted proj-count' }, counted(count)),
        h('button', { type: 'button', class: 'button small', onclick: () => renameDialog(f, refresh) }, 'rename'),
        h('button', { type: 'button', class: 'button small', onclick: () => deleteDialog(f, count, () => { location.hash = '#/'; }) }, 'delete folder'))));
}
