// Entry point: hash router, session bootstrap, status banner.
import { h, clear } from './dom.js';
import { get, post, restoreSession, setUnauthorizedHandler, ApiError } from './api.js';
import { loginView, projectsView } from './views.js';
import { projectView } from './project.js';
import { inviteView, usersView, passwordDialog, devicesDialog } from './accounts.js';
import { installGlobalDrop, setUploadContext } from './upload.js';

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

function shell(content) {
  return [
    h('header', { class: 'topbar' },
      h('a', { href: '#/', class: 'brand' }, 'Stemma'),
      role === 'admin' && h('a', { href: '#/users', class: 'toplink' }, 'People'),
      h('span', { class: 'spacer' }),
      h('button', { class: 'linklike', title: 'Computers signed in with the stemma command', onclick: () => devicesDialog() }, 'Devices'),
      h('button', { class: 'linklike', title: 'Change password', onclick: () => passwordDialog() }, user),
      h('button', { class: 'button small', onclick: async () => {
        try { await post('/api/logout'); } catch { /* already out */ }
        user = null;
        role = 'member';
        location.hash = '#/login';
      } }, 'Log out')),
    content,
  ];
}

async function render() {
  const route = parseHash();
  setUploadContext(null); // only project pages accept drops (the project view sets it again)
  if (route.view === 'invite') {
    inviteView(app, route.token, (r) => { user = r.user; role = r.role; location.hash = '#/'; });
    return;
  }
  if (route.view === 'login') {
    loginView(app, (r) => { user = r.user; role = r.role; location.hash = '#/'; });
    return;
  }
  if (!user) {
    try { const me = await restoreSession(); user = me.user; role = me.role; } catch { location.hash = '#/login'; return; }
  }
  const main = h('main', { class: 'content' });
  clear(app);
  const note = await banner();
  app.append(...shell(h('div', null, note, main)));
  try {
    if (route.view === 'users') await usersView(main, user, render);
    else if (route.view === 'project') await projectView(main, route.name, route.params, user);
    else await projectsView(main);
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) return;
    main.append(h('div', { class: 'error-box' }, h('h2', null, err instanceof ApiError && err.status === 404 ? 'Not found' : 'Something went wrong'), h('p', null, err.message)));
  }
}

installGlobalDrop();
setUnauthorizedHandler(() => { user = null; role = 'member'; location.hash = '#/login'; });
window.addEventListener('hashchange', render);
render();
