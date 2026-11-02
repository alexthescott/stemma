// Entry point: hash router, session bootstrap, status banner.
import { h, clear } from './dom.js';
import { get, post, restoreSession, setUnauthorizedHandler, ApiError } from './api.js';
import { loginView, projectsView } from './views.js';
import { projectView } from './project.js';
import { installGlobalDrop, setUploadContext } from './upload.js';

const app = document.getElementById('app');
let user = null;

function parseHash() {
  const raw = location.hash.replace(/^#/, '') || '/';
  const [path, qs] = raw.split('?');
  const params = Object.fromEntries(new URLSearchParams(qs || ''));
  const m = /^\/p\/([^/]+)$/.exec(path);
  if (m) return { view: 'project', name: decodeURIComponent(m[1]), params };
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
      h('span', { class: 'spacer' }),
      h('span', { class: 'muted' }, user),
      h('button', { class: 'button small', onclick: async () => {
        try { await post('/api/logout'); } catch { /* already out */ }
        user = null;
        location.hash = '#/login';
      } }, 'Log out')),
    content,
  ];
}

async function render() {
  const route = parseHash();
  setUploadContext(null); // only project pages accept drops (the project view sets it again)
  if (route.view === 'login') { loginView(app, () => { location.hash = '#/'; }); return; }
  if (!user) {
    try { user = (await restoreSession()).user; } catch { location.hash = '#/login'; return; }
  }
  const main = h('main', { class: 'content' });
  clear(app);
  const note = await banner();
  app.append(...shell(h('div', null, note, main)));
  try {
    if (route.view === 'project') await projectView(main, route.name, route.params);
    else await projectsView(main);
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) return;
    main.append(h('div', { class: 'error-box' }, h('h2', null, err instanceof ApiError && err.status === 404 ? 'Not found' : 'Something went wrong'), h('p', null, err.message)));
  }
}

installGlobalDrop();
setUnauthorizedHandler(() => { user = null; location.hash = '#/login'; });
window.addEventListener('hashchange', render);
render();
