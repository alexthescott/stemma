// Entry point: hash router, session bootstrap, status banner.
import { h, logoMark } from './dom.js';
import { get, post, restoreSession, setUnauthorizedHandler, ApiError } from './api.js';
import { loginView, projectsView } from './views.js';
import { projectView } from './project.js';
import { stopWatching } from './waveprefetch.js';
import { inviteView, usersView } from './accounts.js';
import { installGlobalDrop, setUploadContext } from './upload.js';
import { mountDock, refreshDock, clearTrack } from './player.js';
import { settingsView } from './settings.js';
import { storageView } from './storage.js';
import { nodesView } from './nodes.js';
import { syncView } from './sync.js';
import { foldersView } from './folders.js';
import { loadPrefs, toggleTheme, isDark } from './prefs.js';
const app = document.getElementById('app');
let user = null;
let role = 'member';
// True when this server has no store (a computer that only syncs folders): there are no accounts or
// projects, only the folders screens, so the page skips sign-in and shows a short nav.
let clientMode = false;
function parseHash() {
    const raw = location.hash.replace(/^#/, '') || '/';
    const [path, qs] = raw.split('?');
    const params = Object.fromEntries(new URLSearchParams(qs || ''));
    const m = /^\/p\/([^/]+)$/.exec(path);
    if (m)
        return { view: 'project', name: decodeURIComponent(m[1]), params };
    const inv = /^\/invite\/([^/]+)$/.exec(path);
    if (inv)
        return { view: 'invite', token: decodeURIComponent(inv[1]) };
    if (path === '/users')
        return { view: 'users' };
    if (path === '/storage')
        return { view: 'storage' };
    if (path === '/nodes')
        return { view: 'nodes' };
    if (path === '/sync')
        return { view: 'sync' };
    const folders = /^\/folders(?:\/([a-z]+))?$/.exec(path);
    if (folders)
        return { view: 'folders', sub: folders[1] || '', params };
    if (path === '/settings')
        return { view: 'settings' };
    if (path === '/login')
        return { view: 'login' };
    return { view: 'projects' };
}
// One banner for the page's life: its listener is added once, not on every render.
let nodeBannerEl = null;
function nodeBannerElement() {
    if (!nodeBannerEl) {
        nodeBannerEl = h('div', { class: 'node-banner', role: 'status', hidden: true }, 'the node is unreachable. showing the projects and previews already seen here; changes wait until it answers.');
        window.addEventListener('stemma:node', (e) => { nodeBannerEl.hidden = !e.detail.offline; });
    }
    return nodeBannerEl;
}
async function banner() {
    try {
        const s = await get('/api/status');
        if (s.ffmpeg === false) {
            return h('div', { class: 'banner', role: 'status' }, 'ffmpeg was not found on this server, so audio waveforms and some image previews are unavailable. Install it (e.g. brew install ffmpeg) and restart.');
        }
    }
    catch { /* status is optional */ }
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
    // The next person on this device starts clean. (Named in sw.ts as well.)
    if (typeof caches !== 'undefined')
        caches.delete('stemma-data-v1').catch(() => { });
}
// The short nav for a computer with no store: its folders, and setting them up.
function buildClientTopbar() {
    const folders = h('a', { href: '#/folders', class: 'toplink' }, 'folders');
    const setup = h('a', { href: '#/folders/setup', class: 'toplink' }, 'set up');
    const bar = h('header', { class: 'topbar' }, h('a', { href: '#/folders', class: 'brand' }, logoMark(), 'stemma'), h('nav', { 'aria-label': 'Main' }, folders, setup));
    bar.setCurrent = (view, route) => {
        const on = route?.sub === 'setup' ? setup : folders;
        for (const a of [folders, setup]) {
            if (a === on)
                a.setAttribute('aria-current', 'page');
            else
                a.removeAttribute('aria-current');
        }
    };
    return bar;
}
function buildTopbar() {
    if (clientMode)
        return buildClientTopbar();
    const links = {
        projects: h('a', { href: '#/', class: 'toplink' }, 'projects'),
        storage: h('a', { href: '#/storage', class: 'toplink' }, 'storage'),
        sync: h('a', { href: '#/sync', class: 'toplink' }, 'sync'),
        // The folders of the computer hosting this node, so only its admin has them.
        folders: role === 'admin' && h('a', { href: '#/folders', class: 'toplink' }, 'folders'),
        nodes: role === 'admin' && h('a', { href: '#/nodes', class: 'toplink' }, 'nodes'),
        users: role === 'admin' && h('a', { href: '#/users', class: 'toplink' }, 'people'),
        settings: h('a', { href: '#/settings', class: 'toplink' }, 'settings'),
    };
    const themeLabel = () => (isDark() ? 'Switch to the light theme' : 'Switch to the dark theme');
    const themeBtn = h('button', { class: 'button small theme-btn', 'aria-label': themeLabel(), title: themeLabel(), onclick: async () => {
            try {
                await toggleTheme();
            }
            catch { /* stays as it was */ }
            themeBtn.setAttribute('aria-label', themeLabel());
            themeBtn.title = themeLabel();
        } }, '◐');
    const bar = h('header', { class: 'topbar' }, h('a', { href: '#/', class: 'brand' }, logoMark(), 'stemma'), h('nav', { 'aria-label': 'Main' }, links.projects, links.storage, links.sync, links.folders, links.nodes, links.users, links.settings), h('span', { class: 'spacer' }), h('a', { href: '#/settings', class: 'toplink user-link', title: 'Your account and settings' }, user), themeBtn, h('button', { class: 'button small logout-btn', onclick: async () => {
            try {
                await post('/api/logout');
            }
            catch { /* already out */ }
            signOut();
            location.hash = '#/login';
        } }, 'log out'));
    // Marks the current section; called on every navigation.
    bar.setCurrent = (view) => {
        const key = view === 'project' ? 'projects' : view;
        for (const [k, a] of Object.entries(links)) {
            if (a) {
                if (k === key)
                    a.setAttribute('aria-current', 'page');
                else
                    a.removeAttribute('aria-current');
            }
        }
    };
    return bar;
}
async function render() {
    const seq = ++renderSeq;
    const stale = () => seq !== renderSeq;
    const route = parseHash();
    setUploadContext(null); // only project pages accept drops (the project view sets it again)
    stopWatching(); // a project page starts its own prefetching again; anything else needs none
    if (route.view === 'invite' || route.view === 'login') {
        const page = h('div');
        // Signing in doesn't reload the page, so apply this user's theme and highlight now.
        const done = (r) => { user = r.user; role = r.role; loadPrefs(); location.hash = '#/'; };
        if (route.view === 'invite')
            inviteView(page, route.token, done);
        else
            loginView(page, done);
        frame = null;
        app.replaceChildren(page);
        refreshDock();
        return;
    }
    if (!user) {
        try {
            const me = await restoreSession();
            user = me.user;
            role = me.role;
        }
        catch (err) {
            // No such route: this server has no store, so there is nobody to sign in.
            if (err instanceof ApiError && err.status === 404) {
                clientMode = true;
                user = 'this computer';
            }
            else if (err instanceof ApiError && err.status === 503) {
                // This computer's own server is up but no node answers. With no node signed in there is
                // nothing else to show; with one, the page stays whole and the banner says it is offline.
                const nodes = await get('/api/local/nodes').catch(() => ({ nodes: [] }));
                // A service worker only ever runs against a node (client mode refuses to serve it), and it
                // is what answered here: this is a phone that cannot reach its node, so keep the page.
                if (!nodes.nodes.length && !navigator.serviceWorker?.controller)
                    clientMode = true;
                user = 'this computer';
            }
            else {
                if (!stale())
                    location.hash = '#/login';
                return;
            }
        }
        if (stale())
            return;
    }
    if (clientMode && route.view !== 'folders') {
        location.hash = '#/folders';
        return;
    } // the only thing to show
    const main = h('main', { class: 'content' });
    // Shown while the node is unreachable: folders still work, listings and previews are the ones kept.
    const nodeBanner = nodeBannerElement();
    const notePending = frame ? null : banner(); // runs alongside the view's own requests
    try {
        if (route.view === 'users')
            await usersView(main, user, render);
        else if (route.view === 'settings')
            await settingsView(main, user);
        else if (route.view === 'storage')
            await storageView(main, role);
        else if (route.view === 'sync')
            await syncView(main, { role, user });
        else if (route.view === 'folders')
            await foldersView(main, route.sub, route.params, render);
        else if (route.view === 'nodes') {
            if (role !== 'admin')
                main.append(h('div', { class: 'error-box' }, h('h2', null, 'Admins only'), h('p', null, 'Linking nodes is for an admin of this node.')));
            else
                await nodesView(main);
        }
        else if (route.view === 'project')
            await projectView(main, route.name, route.params, user);
        else
            await projectsView(main);
    }
    catch (err) {
        if (err instanceof ApiError && err.status === 401)
            return;
        main.append(h('div', { class: 'error-box' }, h('h2', null, err instanceof ApiError && err.status === 404 ? 'Not found' : 'Something went wrong'), h('p', null, err.message)));
    }
    if (stale())
        return;
    if (!frame) {
        const note = await notePending;
        if (stale())
            return;
        const page = h('div');
        frame = { page, topbar: buildTopbar(), note };
        app.replaceChildren(frame.topbar, page);
    }
    frame.topbar.setCurrent(route.view, route);
    frame.page.replaceChildren(...[frame.note, nodeBanner, main].filter(Boolean));
    refreshDock();
}
// Keeps the app and what it has shown for when the node cannot be reached (see sw.ts). Needs HTTPS
// or localhost; without it the app simply works online only.
async function startOfflineSupport() {
    if (!window.isSecureContext || !('serviceWorker' in navigator))
        return;
    try {
        await navigator.serviceWorker.register('/sw.js');
        const ready = await navigator.serviceWorker.ready;
        // What loaded before the worker was in control, so even a first visit opens offline.
        const loaded = performance.getEntriesByType('resource').map((r) => new URL(r.name))
            .filter((u) => u.origin === location.origin && !u.pathname.startsWith('/api/') && u.pathname !== '/theme.js')
            .map((u) => u.pathname + u.search);
        ready.active?.postMessage({ shell: ['/', ...new Set(loaded)] });
        await navigator.storage?.persist?.();
    }
    catch { /* none here (client mode), or the browser refused: online only */ }
}
void startOfflineSupport();
installGlobalDrop();
setUnauthorizedHandler(() => { signOut(); location.hash = '#/login'; });
mountDock();
window.addEventListener('hashchange', render);
render();
