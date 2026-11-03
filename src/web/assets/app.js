// Entry point: hash router, session bootstrap, status banner.
import { h } from './dom.js';
import { get, post, restoreSession, setUnauthorizedHandler, ApiError } from './api.js';
import { loginView, projectsView } from './views.js';
import { projectView } from './project.js';
import { stopWatching } from './waveprefetch.js';
import { inviteView, usersView, passwordDialog, devicesDialog, passkeysDialog } from './accounts.js';
import { installGlobalDrop, setUploadContext } from './upload.js';
import { mountDock, refreshDock, clearTrack } from './player.js';

const app = document.getElementById('app');
let user = null;
let role = 'member';

function parseHash() {
  const raw = location.hash.replace(/^#/, '') || '/';
  const [path, qs] = raw.split('?');
  const params = Object.fromEntries(new URLSearchParams(qs || ''));
  const m = /^\/p\/([^/]+)$/.exec(path);
  if (m) return { view: 'project', name: decodeURIComponent(m[1]), params };
  const inv = /^\/invite\/([^/]+)$/.exec(path);
  if (inv) return { view: 'invite', token: decodeURIComponent(inv[1]) };
  if (path === '/users') return { view: 'users' };
  if (path === '/login') return { view: 'login' };
  return { view: 'projects' };
}

async function banner() {
  try {
    const s = await get('/api/status');
    if (s.ffmpeg === false) {
      return h('div', { class: 'banner', role: 'status' },
        'ffmpeg was not found on this server, so audio waveforms and some image previews are unavailable. Install it (e.g. brew install ffmpeg) and restart.');
    }
  } catch { /* status is optional */ }
  return null;
}

// The frame (top bar + page slot) is built once per sign-in and stays in place. Each navigation
// builds the next page off-screen and swaps it in whole, so the old page stays up until the new
// one is ready: no blank moment, and the audio element (see player.js) is never touched.
let frame = null; // { topbar, page, note }
let renderSeq = 0;

function signOut() {
  user = null;
  role = 'member';
  frame = null;
  clearTrack();
}

function buildTopbar() {
  return h('header', { class: 'topbar' },
    h('a', { href: '#/', class: 'brand' }, 'Stemma'),
    role === 'admin' && h('a', { href: '#/users', class: 'toplink' }, 'People'),
    h('span', { class: 'spacer' }),
    h('button', { class: 'linklike', title: 'Sign in with Touch ID, Face ID or your phone', onclick: () => passkeysDialog() }, 'Passkeys'),
    h('button', { class: 'linklike', title: 'Computers signed in with the stemma command', onclick: () => devicesDialog() }, 'Devices'),
    h('button', { class: 'linklike', title: 'Change password', onclick: () => passwordDialog() }, user),
    h('button', { class: 'button small', onclick: async () => {
      try { await post('/api/logout'); } catch { /* already out */ }
      signOut();
      location.hash = '#/login';
    } }, 'Log out'));
}

async function render() {
  const seq = ++renderSeq;
  const stale = () => seq !== renderSeq;
  const route = parseHash();
  setUploadContext(null); // only project pages accept drops (the project view sets it again)
  stopWatching(); // a project page starts its own prefetching again; anything else needs none
  if (route.view === 'invite' || route.view === 'login') {
    const page = h('div');
    const done = (r) => { user = r.user; role = r.role; location.hash = '#/'; };
    if (route.view === 'invite') inviteView(page, route.token, done);
    else loginView(page, done);
    frame = null;
    app.replaceChildren(page);
    refreshDock();
    return;
  }
  if (!user) {
    try { const me = await restoreSession(); user = me.user; role = me.role; } catch { if (!stale()) location.hash = '#/login'; return; }
    if (stale()) return;
  }
  const main = h('main', { class: 'content' });
  try {
    if (route.view === 'users') await usersView(main, user, render);
    else if (route.view === 'project') await projectView(main, route.name, route.params, user);
    else await projectsView(main);
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) return;
    main.append(h('div', { class: 'error-box' }, h('h2', null, err instanceof ApiError && err.status === 404 ? 'Not found' : 'Something went wrong'), h('p', null, err.message)));
  }
  if (stale()) return;
  if (!frame) {
    const note = await banner();
    if (stale()) return;
    const page = h('div');
    frame = { page, topbar: buildTopbar(), note };
    app.replaceChildren(frame.topbar, page);
  }
  frame.page.replaceChildren(...[frame.note, main].filter(Boolean));
  refreshDock();
}

installGlobalDrop();
setUnauthorizedHandler(() => { signOut(); location.hash = '#/login'; });
mountDock();
window.addEventListener('hashchange', render);
render();
