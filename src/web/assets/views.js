import { h, clear, logoMark, windowBox, ditherBand, fmtBytes, fmtDate, nameHash } from './dom.js';
import { get, post, login, urls } from './api.js';
import { hashFor, deleteDialog } from './project.js';
import { openUploadDialog, setUploadContext, collectPicked } from './upload.js';
import { localLook, followsFrom, followLine } from './localfolders.js';
import { summarize } from './syncsummary.js';
import { knownNames, rememberName } from './knownnames.js';
import { passkeysSupported, loginWithPasskey, PasskeyCancelled } from './webauthn.js';
import { homeButtons } from './vouch.js';
import { plateParams, plateUrl } from './chladni.js';
import { folderHead, folderTile, moveButton, newFolderDialog, openMoveMenu } from './projectfolders.js';
import { errorText } from './util.js';
import { formDialog } from './formdialog.js';
import { sentInTheClear } from './transport.js';
export function loginView(root, signedIn) {
    const onLoggedIn = (r) => { rememberName(r.user); signedIn(r); };
    const error = h('p', { class: 'error', role: 'alert' });
    const name = h('input', { type: 'text', name: 'name', autocomplete: 'username', required: true, autofocus: true });
    const password = h('input', { type: 'password', name: 'password', autocomplete: 'current-password', required: true });
    const submit = h('button', { class: 'button primary', type: 'submit' }, 'log in');
    // Shown only once the server confirms someone has a passkey for this address.
    const passkey = h('button', { class: 'button', type: 'button', hidden: true, onclick: async () => {
            error.textContent = '';
            passkey.disabled = true;
            try {
                onLoggedIn(await loginWithPasskey());
            }
            catch (err) {
                if (!(err instanceof PasskeyCancelled)) {
                    error.textContent = errorText(err, 'passkey sign-in failed');
                }
                passkey.disabled = false;
            }
        } }, 'use a passkey');
    const passkeyRow = h('div', { class: 'passkey-row', hidden: true }, h('span', { class: 'or-line', 'aria-hidden': 'true' }, 'or'), passkey);
    if (passkeysSupported()) {
        get('/api/webauthn/available').then((r) => {
            if (r.registered) {
                passkey.hidden = false;
                passkeyRow.hidden = false;
            }
        }).catch(() => { });
    }
    clear(root);
    root.append(h('main', { class: 'login' }, windowBox('log in', [
        h('h1', null, logoMark('logo-lg'), 'stemma'),
        h('p', { class: 'tagline' }, 'every version of your work, kept. fork any of them and keep working.'),
        sentInTheClear(location.protocol, location.hostname) && h('p', { class: 'warn-text plain-http', role: 'note' }, 'this connection is not encrypted: anyone on this network could read your password. '
            + 'use the node\u2019s https address (tailscale or your own domain) instead.'),
        knownNames().length > 0 && h('p', { class: 'known-names muted' }, 'switch to ', knownNames().map((n) => h('button', { type: 'button', class: 'button small', onclick: () => { name.value = n; password.focus(); } }, n))),
        h('form', { class: 'stack', onsubmit: async (e) => {
                e.preventDefault();
                error.textContent = '';
                submit.disabled = true;
                try {
                    const r = await login(name.value, password.value);
                    onLoggedIn(r);
                }
                catch (err) {
                    error.textContent = errorText(err, 'could not reach the server');
                    submit.disabled = false;
                }
            } }, h('label', null, '> name', name), h('label', null, '> password', password), error, submit, passkeyRow, homeButtons(error))
    ], 'login-card'), ditherBand(25), h('p', { class: 'login-foot muted' }, 'self-hosted \u00b7 your files stay on your own machine \u00b7 no telemetry, ever')));
}
function card(p, follows, folders, refresh) {
    const main = p.lines.find((l) => l.name === 'main');
    const lines = `${p.lines.length} line${p.lines.length === 1 ? '' : 's'}`;
    // A 1-bit dithered plate, picked by name so each project keeps its own.
    const n = nameHash(p.name);
    const art = h('span', { class: 'card-art', 'aria-hidden': 'true', 'data-art': String(n % 4), 'data-flip': String((n >>> 2) & 1), 'data-tint': String(((n >>> 3) & 3) === 0 ? 1 : 0) });
    // The project's own Chladni plate, from the seed the server keeps for it; the name-picked plate
    // above stays only for a server too old to send one.
    if (p.plate != null) {
        delete art.dataset.art;
        delete art.dataset.flip;
        art.dataset.plate = '1';
        art.dataset.tint = plateParams(p.plate).tint ? '1' : '0';
        art.style.setProperty('--plate', `url("${plateUrl(p.plate)}")`);
    }
    // Their own photo, dithered by the server, replaces the built-in plate. `?v=` busts the cache on change.
    if (p.cover) {
        art.dataset.cover = '1';
        // Quoted: an unquoted url() is invalid CSS for a name like "Mix (remix)", and the cover silently vanishes.
        art.style.setProperty('--cover', `url("${urls.cover(p.name, p.cover)}")`);
    }
    // Right-click opens the same folder menu as the ⋯ button.
    const oncontextmenu = (e) => {
        e.preventDefault();
        openMoveMenu(p, folders, { x: e.clientX, y: e.clientY }, e.currentTarget, refresh);
    };
    return h('li', { class: 'project-item' }, moveButton(p, folders, refresh), h('a', { class: 'card project-card', href: hashFor(p.name), oncontextmenu }, art, h('span', { class: 'card-body' }, h('span', { class: 'card-top' }, h('span', { class: 'card-title' }, p.name)), h('span', { class: 'muted' }, main?.head || p.lines.some((l) => l.head) ? lines : `${lines} \u00b7 empty`), h('span', { class: 'muted' }, ownerLine(p)), follows.get(p.name) && followLine(follows.get(p.name)), p.access !== 'owner' && h('span', { class: 'badges' }, h('span', { class: 'badge' }, p.access === 'viewer' ? 'view only' : p.access)))));
}
function ownerLine(p) {
    const owners = p.owners || [];
    const who = owners.length ? `owned by ${owners.join(', ')}` : 'no owner';
    const n = p.member_count || 0;
    return `${who} · ${n <= 1 ? 'private' : `shared with ${n}`}`;
}
export async function projectsView(root) {
    const [{ projects, folders = [] }, look] = await Promise.all([get('/api/projects'), localLook()]);
    const refresh = () => { void projectsView(root); };
    const follows = followsFrom(look);
    const sum = summarize(look?.folders || [], look?.checked_at);
    const summary = sum.total ? h('p', { class: `muted ls-summary${sum.attention ? ' attention' : ''}`, role: 'status' }, h('a', { href: '#/folders' }, sum.text)) : null;
    // The first visit after the node starts has no look yet; one is under way, so ask again shortly.
    if (look && !look.checked_at)
        waitForLook(root);
    clear(root);
    const onDone = (_line, project) => { location.hash = hashFor(project); };
    // Dropping a folder anywhere on this page starts a project from it.
    setUploadContext({ newProject: true, line: 'main', onDone });
    const start = (items) => openUploadDialog({ onDone, items });
    const pickFolder = h('input', { type: 'file', webkitdirectory: true, hidden: true, onchange: (e) => start(collectPicked(e.target.files)) });
    const pickFiles = h('input', { type: 'file', multiple: true, hidden: true, onchange: (e) => start(collectPicked(e.target.files)) });
    const touch = matchMedia('(pointer: coarse)').matches;
    // Closed until "add project" is pressed; with no projects yet it starts open so the page isn't blank.
    const hero = h('section', { class: 'hero-drop', id: 'new-project', hidden: projects.length > 0 }, h('div', { class: 'hero-icon', 'aria-hidden': 'true' }, '\u2934'), h('div', { class: 'hero-text' }, h('h2', null, projects.length ? 'start something new' : 'drop a folder to begin'), h('p', { class: 'muted' }, h('span', { class: 'drag-hint' }, 'Drag a folder (a DAW session, an album, an art set) anywhere onto this page. '), h('span', { class: 'touch-hint' }, 'Pick files or a .zip (an album, an art set). '), 'It becomes a project with its first version.')), h('div', { class: 'row wrap' }, 
    // Touch browsers handle folder pickers poorly and can't drag, so files/.zip leads there.
    h('button', { class: `button${touch ? '' : ' primary'}`, onclick: () => pickFolder.click() }, 'choose folder'), h('button', { class: `button${touch ? ' primary' : ''}`, onclick: () => pickFiles.click() }, 'files or .zip'), h('button', { class: 'button', onclick: () => newProjectDialog() }, 'empty project')), pickFolder, pickFiles);
    const addBtn = h('button', { type: 'button', class: 'button small', 'aria-controls': 'new-project', 'aria-expanded': 'false', onclick: () => {
            hero.hidden = !hero.hidden;
            addBtn.setAttribute('aria-expanded', String(!hero.hidden));
            addBtn.textContent = hero.hidden ? 'add project' : 'close';
        } }, 'add project');
    const cardOf = (p) => card(p, follows, folders, refresh);
    const known = new Set(folders.map((f) => f.id));
    // `#/?folder=<id>` opens one of the person's folders; an id that is gone shows the whole list.
    const openId = Number(new URLSearchParams(location.hash.split('?')[1] || '').get('folder'));
    const open = folders.find((f) => f.id === openId);
    if (open) {
        const inside = projects.filter((p) => p.folder === open.id);
        root.append(windowBox('library', [folderHead(open, inside.length, refresh),
            inside.length ? h('ul', { class: 'project-list' }, inside.map(cardOf))
                : h('p', { class: 'muted' }, 'empty. use \u22EF on a project to move it here.')], 'library-win'));
        return;
    }
    const loose = projects.filter((p) => p.folder == null || !known.has(p.folder));
    const tiles = folders.map((f) => folderTile(f, projects.filter((p) => p.folder === f.id).length));
    const list = h('ul', { class: 'project-list' }, loose.map(cardOf));
    const folderBtn = h('button', { type: 'button', class: 'button small', onclick: () => newFolderDialog(refresh) }, 'new folder');
    const arrivingBox = h('section', { class: 'arriving', hidden: true, 'aria-live': 'polite' });
    watchArriving(root, arrivingBox);
    const { projects: archived } = await get('/api/archived-projects');
    root.append(windowBox('library', [
        h('div', { class: 'page-head' }, h('h1', null, 'projects'), projects.length > 0 && h('div', { class: 'row center' }, h('span', { class: 'muted proj-count' }, `${projects.length} project${projects.length === 1 ? '' : 's'}`), folderBtn, addBtn)),
        summary,
        arrivingBox,
        hero,
        tiles.length ? h('ul', { class: 'folder-list', 'aria-label': 'your folders' }, tiles) : null,
        loose.length ? list : null,
        archived.length ? archivedSection(archived, () => projectsView(root)) : null
    ], 'library-win'));
}
function arrivingRows(rows) {
    return h('ul', { class: 'project-list arriving-list' }, rows.map((r) => {
        const total = r.total || 0;
        const done = r.done || 0;
        return h('li', { class: 'arriving-row' }, h('div', { class: 'row wrap center' }, h('strong', { class: 'fname' }, r.name), h('span', { class: 'muted' }, `arriving from ${r.peer}`)), r.state === 'receiving'
            ? h('div', { class: 'stack' }, total > 0 ? h('progress', { max: String(total), value: String(Math.min(done, total)), 'aria-label': `${r.name} arriving` }) : h('progress', { 'aria-label': `${r.name} arriving` }), h('span', { class: 'muted' }, total > 0 ? `${fmtBytes(Math.min(done, total))} of about ${fmtBytes(total)}` : 'asking what to bring…'))
            : h('span', { class: 'muted' }, 'waiting for the one before it'));
    }));
}
/** Admins only; others stop at the first answer. Draws the list again when the last arrives. */
function watchArriving(root, box) {
    let had = false;
    const timer = window.setInterval(async () => {
        if (!box.isConnected) {
            clearInterval(timer);
            return;
        }
        let rows;
        try {
            rows = (await get('/api/arriving')).arriving;
        }
        catch {
            clearInterval(timer);
            return;
        }
        if (!box.isConnected)
            return;
        box.hidden = rows.length === 0;
        box.replaceChildren(...(rows.length ? [arrivingRows(rows)] : []));
        if (had && rows.length === 0) {
            clearInterval(timer);
            await projectsView(root);
            return;
        }
        had = rows.length > 0;
    }, 2000);
}
/** A few tries, never forever. */
function waitForLook(root) {
    let tries = 0;
    const timer = window.setInterval(async () => {
        if (!root.isConnected || !root.querySelector('.library-win') || ++tries > 8) {
            clearInterval(timer);
            return;
        }
        const look = await localLook();
        if (look?.checked_at) {
            clearInterval(timer);
            await projectsView(root);
        }
    }, 1000);
}
// Hidden from the list; history and files are kept.
function archivedSection(archived, refresh) {
    const row = (p) => h('li', { class: 'archived-row' }, h('span', { class: 'fname' }, p.name), h('span', { class: 'muted' }, `archived ${fmtDate(p.archived_at)}`), p.access === 'owner' && h('span', { class: 'row' }, h('button', { class: 'button small', onclick: async (e) => {
            e.target.disabled = true;
            try {
                await post(urls.restore(p.name));
                refresh();
            }
            catch (err) {
                e.target.disabled = false;
                alert(errorText(err));
            }
        } }, 'Restore'), h('button', { class: 'button small danger', onclick: () => deleteDialog(p.name, null, refresh) }, 'delete permanently\u2026')));
    return h('details', { class: 'archived' }, h('summary', null, `archived (${archived.length})`), h('ul', { class: 'archived-list' }, archived.map(row)));
}
function newProjectDialog() {
    const input = h('input', { type: 'text', required: true, autocomplete: 'off' });
    formDialog({
        title: 'new project', ok: 'create', focus: input,
        body: [h('label', null, 'Name', input)],
        submit: async (close) => {
            await post('/api/projects', { name: input.value.trim() });
            close();
            location.hash = hashFor(input.value.trim());
        },
    });
}
