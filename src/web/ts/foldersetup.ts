// This computer's setup: connect to a node, bring one project in to a folder, and order the nodes.
import { h, clear, windowBox } from './dom.js';
import { get, post } from './api.js';
import { enc } from './util.js';
import type { LocalNode, LocalOverview } from './model.js';
import { act, pickFolder, render } from './folderkit.js';
import { comparePanel } from './foldercompare.js';
import { watchJob } from './foldertransfer.js';

// The settings of this computer as a whole: which node it is signed in to, whether it keeps
// history of its own, and which node it tries first. On a node they sit in the sync page's nodes
// section; on a computer with no store this is the "set up" page. Bringing a project into a folder
// is not here: that is a page of its own, reached from the project.
export async function setupView(root: HTMLElement, params: URLSearchParams) {
  // Old links asked this page to bring a project in.
  const project = params.get('project');
  if (project) { location.replace(`#/folders/bring?project=${enc(project)}`); return; }
  const err = h('p', { class: 'error' });
  root.append(h('div', { class: 'page-head' }, h('h1', null, 'this computer'),
    h('span', { class: 'muted' }, 'the node this computer syncs folders with. to put a project in a folder, use “bring in…” beside it.')), err);
  root.append(...await thisComputerWindows(err));
}

/** Connect (when no node is signed in yet), or what this computer keeps and which node it uses. */
export async function thisComputerWindows(err: HTMLElement): Promise<Node[]> {
  const ov = await get<LocalOverview>('/api/local/overview');
  if (!ov.remotes.length) return [connectWindow(err)];
  const r = ov.remotes[0];
  const radio = (name: string, value: string, current: string, title: string, text: string, onchange: (value: string) => void) => h('label', { class: `ls-card${current === value ? ' sel' : ''}` },
    h('input', { type: 'radio', name, value, checked: current === value ? true : null, onchange: () => onchange(value) }),
    h('span', null, h('strong', null, title), h('br'), h('span', { class: 'muted' }, text)));
  const save = async (fn: () => Promise<unknown>) => { try { await fn(); render(); } catch (e) { err.textContent = (e as Error).message; } };
  return [
    windowBox('connected', ov.remotes.map((x) => h('div', { class: 'ls-row' },
      h('span', null, h('strong', null, x.server), ' ', h('span', { class: 'muted' }, `signed in as ${x.user}`)),
      x.error ? h('span', { class: 'error' }, x.state === 'sign_in_again' ? 'the node no longer accepts this computer: sign in again' : x.error) : null))),
    windowBox('this computer keeps', h('div', { class: 'ls-cards' },
      radio('mode', 'folder', ov.mode, 'files only', 'real folders for your daw. history stays on the node. if you diverge, you reconcile here.', (v) => save(() => post('/api/local/mode', { mode: v }))),
      radio('mode', 'node', ov.mode, 'files and full history', 'this computer runs its own store and can pair with other nodes (set up with stemma init).', (v) => save(() => post('/api/local/mode', { mode: v }))))),
    await nodeOrderWindow(err),
  ];
}

// One project into one folder on this computer: pick the folder, see what will happen to it, press
// bring in. Nothing else is on this page, so it is clear what is being asked.
export async function bringView(root: HTMLElement, project: string) {
  const err = h('p', { class: 'error' });
  let ov = await get<LocalOverview>('/api/local/overview');
  // The overview is from the last look; a project made since isn't in it yet. Look again once.
  const known = (o: LocalOverview) => o.folders.some((f) => f.project === project) || o.not_following.some((x) => x.project === project);
  if (ov.remotes.length && !known(ov)) {
    try { ov = await post<LocalOverview>('/api/local/check'); } catch { /* say "not found" below */ }
  }
  root.append(
    h('div', { class: 'muted' }, h('a', { href: '#/folders' }, 'sync'), ' / ', h('a', { href: `#/p/${enc(project)}` }, project), ' / bring in'),
    h('h1', null, `bring ${project} into a folder`),
    h('p', null, 'keeps the project as ordinary files in a folder on this computer, for your daw. the history stays on the node; when the files change here, you push them as a new version.'),
    err);
  if (!ov.remotes.length) { root.append(connectWindow(err)); return; }
  const r = ov.remotes[0];
  const followed = ov.folders.find((f) => f.project === project);
  if (followed) {
    root.append(windowBox('already here', h('p', null, `${project} is already in `, h('span', { class: 'ls-path' }, followed.dir), '. ',
      h('a', { href: `#/folders/folder?dir=${enc(followed.dir)}` }, 'open that folder'))));
    return;
  }
  const p = ov.not_following.find((x) => x.project === project);
  if (!p) {
    root.append(windowBox('not found', h('p', { class: 'muted' }, `the node at ${r.server} doesn’t share a project called “${project}” with ${r.user}.`)));
    return;
  }
  const dir: HTMLInputElement = h('input', { type: 'text', id: 'bring-dir', value: p.suggested_dir, autocomplete: 'off', onchange: () => panel.run() });
  const panel = comparePanel(r.server, p.project, dir);
  const note = h('div', { class: 'muted', role: 'status' });
  const go: HTMLButtonElement = h('button', { class: 'button primary', type: 'button', onclick: () => act(go, err, async () => {
    const choices = panel.settled();
    if (choices === null) { err.textContent = 'choose what to keep for each file that differs first'; return; }
    note.className = 'muted';
    note.textContent = 'starting…';
    try {
      const { job } = await post<{ job: string }>('/api/local/follow/start', { server: r.server, project: p.project, dir: dir.value.trim(), choices });
      await watchJob(job, note);
    } catch (e) {
      const resumeDir = (e as { resumeDir?: string | null }).resumeDir;
      note.replaceChildren((e as Error).message, ...(resumeDir ? [' ', h('a', { href: `#/folders/folder?dir=${enc(resumeDir)}` }, 'what arrived is kept: resume…')] : []));
      note.className = 'error';
      return;
    }
    location.hash = '#/folders';
  }) }, `bring in ${p.project}`);
  root.append(
    windowBox('1 · which folder', [
      h('label', { for: 'bring-dir' }, 'folder on this computer'),
      h('div', { class: 'ls-row' }, dir,
        h('button', { class: 'button small', type: 'button', onclick: () => pickFolder(dir.value, (chosen) => { dir.value = chosen; panel.run(); }) }, 'choose…')),
      h('p', { class: 'muted hint' }, 'or paste a path: in Finder, select the folder and press \u2325\u2318C (copy as pathname).'),
      h('ul', { class: 'muted ls-explain' },
        h('li', null, 'an empty or new folder: the project’s files are downloaded into it.'),
        h('li', null, 'a folder that already has the files: they are compared first, and matching files are not downloaded again.'),
        h('li', null, 'a file that differs: you choose which to keep, below. nothing is overwritten without a choice.'),
        h('li', null, 'a file only in your folder: it stays, ready to push as a new version.'))]),
    windowBox('2 · what will happen', panel.el),
    windowBox('3 · bring it in', [h('div', { class: 'ls-row' }, go, h('a', { class: 'button', href: '#/folders' }, 'cancel')), note]));
  await panel.run();
}

function connectWindow(err: HTMLElement) {
  const url = h('input', { type: 'text', id: 'c-url', placeholder: 'studio-mini.local:9000', autocomplete: 'off', inputmode: 'url' });
  const user = h('input', { type: 'text', id: 'c-user', autocomplete: 'username' });
  const pass = h('input', { type: 'password', id: 'c-pass', autocomplete: 'current-password' });
  const go = h('button', { class: 'button primary', type: 'submit' }, 'connect');
  const form = h('form', { class: 'ls-form', onsubmit: (e) => {
    e.preventDefault();
    act(go, err, async () => {
      await post('/api/local/connect', { url: url.value.trim(), user: user.value.trim(), password: pass.value });
      pass.value = '';
      render();
    });
  } },
  h('label', { for: 'c-url' }, 'node address'), url,
  h('label', { for: 'c-user' }, 'name'), user,
  h('label', { for: 'c-pass' }, 'password'), pass,
  go);
  return windowBox('connect to a node', [h('p', { class: 'muted' }, 'the node is the other stemma, for example the one on your mac mini. its address is shown where it runs.'), form]);
}

// Which signed-in node this computer tries first. The first one that answers is used; the rest
// are tried in this order when it does not.
async function nodeOrderWindow(err: HTMLElement) {
  const data = await get<{ nodes: LocalNode[] }>('/api/local/nodes');
  const rows = data.nodes.map((n, i) => {
    const move = (to: number) => async () => {
      const order = data.nodes.map((x) => x.server);
      [order[i], order[to]] = [order[to], order[i]];
      try { await post('/api/local/nodes/order', { order }); render(); } catch (e) { err.textContent = (e as Error).message; }
    };
    return h('li', { class: 'ls-nodeorder' },
      h('span', null, h('strong', null, `${n.rank}. ${n.user}`), ' ', h('span', { class: 'ls-path' }, n.server), ' ',
        h('span', { class: `sync-state ${n.reachable ? 'ls-synced' : 'ls-offline'}` }, n.reachable ? 'answers' : 'unreachable'),
        n.in_use ? h('span', { class: 'sync-state' }, ' in use') : null),
      h('span', { class: 'ls-row' },
        i > 0 ? h('button', { class: 'button small', type: 'button', onclick: move(i - 1) }, 'try first') : null,
        i < data.nodes.length - 1 ? h('button', { class: 'button small', type: 'button', onclick: move(i + 1) }, 'try later') : null));
  });
  return windowBox('nodes this computer uses', rows.length
    ? [h('p', { class: 'muted' }, 'folders sync with the first node that answers, in this order. nothing moves between them by itself.'), h('ul', { class: 'plain' }, rows)]
    : h('p', { class: 'muted' }, 'no node is signed in yet. connect one above.'));
}
