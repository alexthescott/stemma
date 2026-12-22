import { h, logoMark } from './dom.js';
import { get, post, restoreSession, setUnauthorizedHandler, setPasskeyConfirmer, ApiError, forgetSeen } from './api.js';
import { confirmWithPasskey, PasskeyCancelled } from './webauthn.js';
import { loginView, projectsView } from './views.js';
import { shareInView } from './sharein.js';
import { projectView } from './project.js';
import { stopWatching } from './waveprefetch.js';
import { inviteView, usersView } from './accounts.js';
import { installGlobalDrop, setUploadContext } from './upload.js';
import { clearTrack } from './player.js';
import { mountDock, refreshDock } from './dock.js';
import { settingsView } from './settings.js';
import { syncHubView } from './synchub.js';
import { isSetupAddress, syncSetupView } from './syncsetup.js';
import { foldersView } from './folders.js';
import { welcomeView } from './setup.js';
import { rememberAfterSignin, moveHomeView, sameAccountView, signinFromView, takeAfterSignin, vouchView } from './vouch.js';
import { loadPrefs, toggleTheme, isDark, resetPrefs, refreshPrefsOnReturn } from './prefs.js';
import { loadInstance, localFolders, machineAdmin } from './instance.js';
import { avatar } from './avatar.js';
import { dec } from './util.js';
import { onConn, retryNow, startConn, startEvents, stopEvents } from './conn.js';
import { startOfflineScreen } from './offlinescreen.js';
const app = document.getElementById('app');
let user = null;
let role = 'member';
// A sync-only server with no node to show (instance.ts): no accounts or projects, only folders.
let clientMode = false;
function parseHash() {
    const raw = location.hash.replace(/^#/, '') || '/';
    const [path, qs] = raw.split('?');
    const params = Object.fromEntries(new URLSearchParams(qs || ''));
    const m = /^\/p\/([^/]+)$/.exec(path);
    if (m)
        return { view: 'project', name: dec(m[1]), params };
    const inv = /^\/invite\/([^/]+)$/.exec(path);
    if (inv)
        return { view: 'invite', token: dec(inv[1]) };
    if (path === '/users')
        return { view: 'users' };
    // Storage lives in settings, and nodes and folders on the sync page; the old addresses still land there.
    if (path === '/storage')
        return { view: 'settings', sub: 'storage' };
    if (path === '/nodes')
        return { view: 'sync', sub: 'nodes' };
    const sync = /^\/sync(?:\/(folders|projects|setup|computer|nodes|reach|accounts)?)?$/.exec(path);
    if (sync)
        return { view: 'sync', sub: sync[1] || '' };
    const folders = /^\/folders(?:\/([a-z]+))?$/.exec(path);
    if (folders)
        return { view: 'folders', sub: folders[1] || '', params };
    const settings = /^\/settings(?:\/(storage))?$/.exec(path);
    if (settings)
        return { view: 'settings', sub: settings[1] || '' };
    const welcome = /^\/welcome(?:\/(host))?$/.exec(path);
    if (welcome)
        return { view: 'welcome', sub: welcome[1] || '' };
    if (path === '/login')
        return { view: 'login' };
    // Signing in with another node: here as the home node (a node asks), or back here with its answer.
    const vouch = /^\/vouch\/([0-9a-f]+)$/.exec(path);
    if (vouch)
        return { view: 'vouch', token: vouch[1] };
    const from = /^\/signin-from\/([0-9a-f]+)$/.exec(path);
    if (from)
        return { view: 'signin-from', token: from[1] };
    const same = /^\/same-account\/([0-9a-f]+)$/.exec(path);
    if (same)
        return { view: 'same-account', token: same[1] };
    const move = /^\/move-home\/([0-9a-f]+)$/.exec(path);
    if (move)
        return { view: 'move-home', token: move[1] };
    if (path === '/share-in')
        return { view: 'share-in' };
    return { view: 'projects' };
}
// One banner for the page's life: its listener is added once, not on every render.
let nodeBannerEl = null;
function nodeBannerElement() {
    if (!nodeBannerEl) {
        const when = h('span', { class: 'node-banner-when' });
        const retry = h('button', { type: 'button', class: 'linklike node-banner-retry', onclick: retryNow }, 'retry now');
        const what = h('span', { class: 'node-banner-what' });
        nodeBannerEl = h('div', { class: 'node-banner', role: 'status', hidden: true }, what, when, ' ', retry);
        let tick;
        const draw = (s) => {
            window.clearInterval(tick);
            nodeBannerEl.hidden = !s.offline;
            what.textContent = s.drive
                ? 'the node\u2019s drive is not connected. plug it back in; nothing was changed, and this page picks up again when it is back. '
                : 'the node is unreachable. showing the projects and previews already seen here; changes wait until it answers. ';
            retry.hidden = !s.offline || s.probing;
            if (!s.offline) {
                when.textContent = '';
                return;
            }
            const say = () => {
                if (s.probing) {
                    when.textContent = 'trying now…';
                    return;
                }
                const secs = Math.max(0, Math.ceil((s.nextAt - Date.now()) / 1000));
                when.textContent = `trying again in ${secs}s.`;
            };
            say();
            if (!s.probing)
                tick = window.setInterval(say, 500);
        };
        startConn();
        onConn(draw);
        startOfflineScreen(() => !clientMode);
        window.addEventListener('stemma:reconnected', () => { void render(); });
    }
    return nodeBannerEl;
}
async function banner() {
    try {
        const s = await get('/api/status');
        if (s.ffmpeg === false) {
            return h('div', { class: 'banner', role: 'status' }, 'ffmpeg was not found on this server, so audio waveforms and some image previews are unavailable. install it (for example, brew install ffmpeg) and restart.');
        }
    }
    catch { /* status is optional */ }
    return null;
}
// Built once per sign-in; each navigation builds the next page off-screen and swaps it in whole:
// no blank moment, and the audio element (player.ts) is never touched.
let frame = null;
let renderSeq = 0;
const KEPT_FOR = 'stemma:kept-for';
const AUDIO = 'stemma-audio-v1';
/** Tracks kept offline and files waiting from the share sheet belong to one person. */
function forgetKept() {
    if (typeof caches !== 'undefined')
        caches.delete(AUDIO).catch(() => { });
    if (typeof indexedDB !== 'undefined')
        indexedDB.deleteDatabase('stemma-share-in');
    try {
        localStorage.removeItem(KEPT_FOR);
    }
    catch { /* storage is blocked */ }
}
/** Someone signed in: what another person left kept on this device goes. */
function keptBelongsTo(name) {
    try {
        const before = localStorage.getItem(KEPT_FOR);
        if (before !== null && before !== name)
            forgetKept();
        localStorage.setItem(KEPT_FOR, name);
    }
    catch { /* storage is blocked, so nothing is kept either */ }
}
/** Why what is kept stays: docs/architecture.md, "Offline listening". */
function signedOut() {
    stopEvents();
    user = null;
    role = 'member';
    frame = null;
    forgetSeen();
    resetPrefs();
    clearTrack();
    // The next person on this device starts clean. (Named in sw.ts as well.)
    if (typeof caches !== 'undefined')
        caches.delete('stemma-data-v1').catch(() => { });
}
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
/** Admin mode is entered with a passkey at this computer and runs out; shows whether it is on. */
function adminModeButton() {
    let left = 0;
    const btn = h('button', { type: 'button', class: 'button small admin-mode-btn' });
    const paint = (note = '') => {
        const on = left > 0;
        btn.textContent = on ? `admin mode · ${Math.max(1, Math.ceil(left / 60))}m` : 'admin mode: off';
        btn.title = note || (on ? 'you can change this computer’s settings. click to leave admin mode.' : 'confirm with your passkey, at this computer, to change its settings.');
        btn.setAttribute('aria-pressed', String(on));
    };
    const refresh = async () => {
        try {
            left = (await get('/api/me')).admin_mode_secs || 0;
        }
        catch { /* keeps what it knew */ }
        paint();
    };
    btn.onclick = async () => {
        try {
            if (left > 0)
                await post('/api/webauthn/confirm/leave');
            else
                await confirmHere();
        }
        catch (err) {
            await refresh();
            paint(err instanceof Error ? err.message : String(err));
            return;
        }
        await refresh();
    };
    paint();
    void refresh();
    // Each top bar builds its own button; one left behind (signed out, signed in again) stops here
    // rather than poll /api/me from a detached page.
    const timer = window.setInterval(() => {
        if (!btn.isConnected) {
            clearInterval(timer);
            return;
        }
        if (!document.hidden)
            void refresh();
    }, 30_000);
    return btn;
}
function buildTopbar() {
    if (clientMode)
        return buildClientTopbar();
    const links = {
        projects: h('a', { href: '#/', class: 'toplink' }, 'projects'),
        sync: h('a', { href: '#/sync', class: 'toplink' }, 'sync'),
        users: machineAdmin(role) && h('a', { href: '#/users', class: 'toplink' }, 'people'),
        settings: h('a', { href: '#/settings', class: 'toplink' }, 'settings'),
    };
    const themeLabel = () => (isDark() ? 'switch to the light theme' : 'switch to the dark theme');
    const themeBtn = h('button', { class: 'button small theme-btn', 'aria-label': themeLabel(), title: themeLabel(), onclick: async () => {
            try {
                await toggleTheme();
            }
            catch { /* stays as it was */ }
            themeBtn.setAttribute('aria-label', themeLabel());
            themeBtn.title = themeLabel();
        } }, '◐');
    const bar = h('header', { class: 'topbar' }, h('a', { href: '#/', class: 'brand' }, logoMark(), 'stemma'), h('nav', { 'aria-label': 'Main' }, links.projects, links.sync, links.users, links.settings), h('span', { class: 'spacer' }), machineAdmin(role) && adminModeButton(), h('a', { href: '#/settings', class: 'toplink user-link', title: 'your account and settings' }, avatar(user, 22), h('span', { class: 'user-name' }, user)), themeBtn, h('button', { class: 'button small logout-btn', onclick: async () => {
            try {
                await post('/api/logout');
            }
            catch { /* already out */ }
            signedOut();
            forgetKept();
            location.hash = '#/login';
        } }, 'sign out'));
    bar.setCurrent = (view) => {
        const key = view === 'project' ? 'projects' : (view === 'folders' || view === 'nodes') ? 'sync' : view === 'storage' ? 'settings' : view;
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
// A slow page shows a bar across the top (the old page stays up) so a click never looks ignored.
let busyTimer;
function setBusy(on) {
    clearTimeout(busyTimer);
    const bar = document.getElementById('nav-busy');
    if (!on) {
        document.body.removeAttribute('aria-busy');
        bar?.remove();
        return;
    }
    document.body.setAttribute('aria-busy', 'true');
    busyTimer = window.setTimeout(() => {
        if (!document.getElementById('nav-busy'))
            document.body.append(h('div', { id: 'nav-busy', role: 'progressbar', 'aria-label': 'Loading' }));
    }, 150);
}
async function render() {
    const seq = renderSeq + 1;
    setBusy(true);
    try {
        await renderPage();
    }
    catch (err) {
        // Throws before a view's own error box (asking what this node is, restoring the session) end
        // up here, not as an unhandled rejection with the busy bar left on.
        if (seq === renderSeq && !(err instanceof ApiError && err.status === 401)) {
            app.replaceChildren(h('div', { class: 'error-box' }, h('h2', null, 'something went wrong'), h('p', null, err.message)));
            frame = null;
        }
    }
    finally {
        if (seq === renderSeq)
            setBusy(false);
    }
}
/** For a computer with no store: whether it is signed in to a node. */
const nodeConnected = () => get('/api/local/nodes').then((r) => r.nodes.length > 0, () => false);
async function renderPage() {
    const seq = ++renderSeq;
    const stale = () => seq !== renderSeq;
    const route = parseHash();
    setUploadContext(null); // only project pages accept drops (the project view sets it again)
    stopWatching(); // a project page starts its own prefetching again; anything else needs none
    if (route.view === 'invite' || route.view === 'login' || route.view === 'signin-from') {
        const page = h('div');
        // Signing in doesn't reload the page, so apply this user's theme and highlight now.
        const done = async (r) => {
            user = r.user;
            role = r.role;
            keptBelongsTo(user);
            await loadPrefs();
            // A page first loaded at a sign-in address has not asked what this node is yet.
            await loadInstance();
            // A spent sign-in answer is replaced, so it stays out of the address bar and history.
            if (route.view === 'signin-from')
                location.replace(takeAfterSignin());
            else
                location.hash = takeAfterSignin();
        };
        if (route.view === 'invite')
            inviteView(page, route.token, done);
        else if (route.view === 'signin-from')
            void signinFromView(page, route.token, done);
        else
            loginView(page, done);
        frame = null;
        app.replaceChildren(page);
        refreshDock();
        return;
    }
    if (clientMode && await nodeConnected()) {
        // A node was connected from this page: it is an ordinary page of that node's now.
        clientMode = false;
        user = null;
        frame = null;
    }
    if (stale())
        return;
    if (!user) {
        const inst = await loadInstance();
        try {
            const me = await restoreSession();
            user = me.user;
            role = me.role;
            keptBelongsTo(user);
            // Before any page reads a setting: the account's choices, not the defaults /theme.js guessed.
            await loadPrefs();
        }
        catch (err) {
            if (err instanceof ApiError && err.status === 503) {
                // No node answers. A sync-only server with no node signed in has nothing else to show; otherwise
                // (including a phone's service worker answering for a node) keep the page; the banner says offline.
                if (inst.kind === 'client') {
                    if (!await nodeConnected())
                        clientMode = true;
                }
                user = 'this computer';
            }
            else {
                // A node asking this one to vouch waits until the person has signed in here.
                // (From the route: by now the sign-out handler may already have moved the address to #/login.)
                if (route.view === 'vouch')
                    rememberAfterSignin(`#/vouch/${route.token}`);
                if (route.view === 'same-account')
                    rememberAfterSignin(`#/same-account/${route.token}`);
                // Shared files wait in the browser, so signing in first loses nothing.
                if (route.view === 'share-in')
                    rememberAfterSignin('#/share-in');
                if (!stale())
                    location.hash = '#/login';
                return;
            }
        }
        if (stale())
            return;
    }
    if (clientMode && route.view !== 'folders' && route.view !== 'welcome') {
        location.hash = '#/folders';
        return;
    }
    // Opened from another device: that device's folders are not this server's to see or change.
    if (route.view === 'folders' && !localFolders()) {
        location.replace('#/sync');
        return;
    }
    // On a node the folders list is a section of the sync page (the drill-down screens keep their routes).
    if (route.view === 'folders' && !route.sub && !clientMode) {
        location.replace('#/sync/folders');
        return;
    }
    if (!clientMode)
        startEvents();
    const main = h('main', { class: 'content' });
    // Shown while the node is unreachable: folders still work, listings and previews are the ones kept.
    const nodeBanner = nodeBannerElement();
    const notePending = frame ? null : banner(); // runs alongside the view's own requests
    try {
        if (route.view === 'users' && !machineAdmin(role)) {
            location.replace('#/');
            return;
        }
        if (route.view === 'users')
            await usersView(main, user, render);
        else if (route.view === 'settings')
            await settingsView(main, user, role, route.sub);
        else if (route.view === 'sync' && isSetupAddress(route.sub || ''))
            await syncSetupView(main, route.sub || '', { role, user }, render);
        else if (route.view === 'sync')
            await syncHubView(main, (route.sub || 'overview'), { role, user }, render, stale);
        else if (route.view === 'folders' && !route.sub) {
            // No node signed in: the folders already here, or for a new computer, what it is for.
            const { folders } = await get('/api/local/overview');
            if (!folders.length) {
                location.replace('#/welcome');
                return;
            }
            await syncHubView(main, 'folders', { role, user }, render, stale);
        }
        else if (route.view === 'folders')
            await foldersView(main, route.sub, route.params, render, stale);
        else if (route.view === 'welcome')
            await welcomeView(main, route.sub);
        else if (route.view === 'vouch')
            await vouchView(main, route.token, user);
        else if (route.view === 'same-account')
            await sameAccountView(main, route.token);
        else if (route.view === 'move-home')
            await moveHomeView(main, route.token);
        else if (route.view === 'share-in')
            await shareInView(main);
        else if (route.view === 'project')
            await projectView(main, route.name, route.params, user, stale);
        else
            await projectsView(main);
    }
    catch (err) {
        if (err instanceof ApiError && err.status === 401)
            return;
        main.append(h('div', { class: 'error-box' }, h('h2', null, err instanceof ApiError && err.status === 404 ? 'not found' : 'something went wrong'), h('p', null, err.message)));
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
// Offline support (sw.ts) needs HTTPS or localhost; without it the app works online only.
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
setUnauthorizedHandler(() => { signedOut(); location.hash = '#/login'; });
// Changes to this computer's settings need a passkey made here (only `localhost` can use one).
async function confirmHere() {
    if (location.hostname !== 'localhost') {
        const here = `${location.protocol}//localhost${location.port ? `:${location.port}` : ''}`;
        throw new ApiError(403, `open ${here} on this computer to change its settings`);
    }
    try {
        await confirmWithPasskey();
    }
    catch (err) {
        if (err instanceof PasskeyCancelled)
            throw new ApiError(403, 'this change needs your passkey for this computer');
        throw err;
    }
}
setPasskeyConfirmer(confirmHere);
mountDock();
refreshPrefsOnReturn();
window.addEventListener('hashchange', render);
render();
