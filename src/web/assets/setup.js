// First run in client mode (src/server/client_setup.rs). The other choice, joining someone else's
// node, is the connect form in folders.ts.
import { h, clear, windowBox, fmtBytes } from './dom.js';
import { get, post, login, ApiError } from './api.js';
import { errorText, poll } from './util.js';
export async function welcomeView(root, sub) {
    if (sub === 'host') {
        await hostView(root);
        return;
    }
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'welcome to stemma'), h('span', { class: 'muted' }, 'what is this computer for?')), windowBox('keep my music here', [
        h('p', null, 'this computer keeps every version of your projects, and other people can join it. pick this if the music lives here, on a drive plugged into this computer.'),
        h('a', { class: 'button primary', href: '#/welcome/host' }, 'set up a node here')
    ]), windowBox('join someone else’s node', [
        h('p', null, 'someone else keeps the music. this computer only syncs folders with theirs. pick this if a friend or your own other computer already runs stemma.'),
        h('a', { class: 'button', href: '#/folders/setup' }, 'connect to a node')
    ]));
}
/** Stemma does not encrypt the store: whoever holds the drive can read it. The OS can lock it. */
function encryptHint() {
    const ua = navigator.userAgent;
    const how = /Mac/.test(ua) ? 'in finder, right-click the drive ▸ encrypt'
        : /Windows/.test(ua) ? 'in file explorer, right-click the drive ▸ turn on bitlocker (windows pro)'
            : 'format it as an encrypted (luks) drive in the disks app before you start';
    return `anyone holding the drive can read what is on it. to lock it with a password: ${how}.`;
}
function placeLabel(p) {
    const notes = [`${fmtBytes(p.free_bytes)} free`, p.fs, p.internal ? 'this computer’s own disk' : null].filter(Boolean).join(' · ');
    return [h('strong', null, p.name), h('br'), h('span', { class: 'muted' }, notes),
        p.problem ? h('p', { class: 'error' }, p.problem) : null];
}
async function hostView(root) {
    const { places, previews } = await get('/api/local/setup/places');
    const err = h('p', { class: 'error', role: 'alert' });
    const status = h('p', { class: 'muted', role: 'status' });
    const internalNote = h('p', { class: 'error', hidden: true });
    const internalOk = h('input', { type: 'checkbox', id: 's-internal' });
    const internalRow = h('label', { class: 'ls-row', hidden: true, for: 's-internal' }, internalOk, 'i understand: use this computer’s own disk anyway');
    const typed = h('input', { type: 'text', id: 's-path', placeholder: 'or type a folder, e.g. /Volumes/MyDrive', autocomplete: 'off' });
    const name = h('input', { type: 'text', id: 's-name', autocomplete: 'username', placeholder: 'your name' });
    const pass = h('input', { type: 'password', id: 's-pass', autocomplete: 'new-password' });
    const again = h('input', { type: 'password', id: 's-again', autocomplete: 'new-password' });
    const go = h('button', { class: 'button primary', type: 'submit' }, 'set up this node');
    let chosen = places.find((p) => !p.problem && !p.internal)?.path ?? '';
    const askInternal = (shown, text = '') => {
        internalRow.hidden = !shown;
        internalNote.hidden = !shown;
        internalNote.textContent = text;
    };
    const cards = places.length
        ? places.map((p) => {
            const radio = h('input', {
                type: 'radio', name: 'place', value: p.path, disabled: p.problem ? true : null, checked: p.path === chosen ? true : null,
                onchange: () => { chosen = p.path; typed.value = ''; askInternal(p.internal, p.internal ? 'this is the computer’s own disk. the music shares it with everything else, and goes with the computer if it breaks. a separate drive is safer.' : ''); },
            });
            return h('label', { class: `ls-card${p.path === chosen ? ' sel' : ''}` }, radio, h('span', null, placeLabel(p)));
        })
        : [h('p', { class: 'muted' }, 'no drives were found. plug one in and reload, or type a folder below.')];
    root.addEventListener('change', () => {
        for (const card of root.querySelectorAll('.ls-card'))
            card.classList.toggle('sel', !!card.querySelector('input:checked'));
    });
    async function waitForNode() {
        // The sync-only server stops and the real one starts on the same address, within a few seconds.
        const up = await poll(async () => {
            try {
                const r = await fetch('/api/instance', { cache: 'no-store' });
                return r.ok && (await r.json())?.kind === 'host';
            }
            catch {
                return false; /* the address is between servers */
            }
        }, Boolean, { every: 500, tries: 120 });
        if (up)
            return;
        throw new ApiError(0, 'the node did not start in time. open stemma again from the menu bar icon.');
    }
    const form = h('form', { class: 'ls-form', onsubmit: async (e) => {
            e.preventDefault();
            err.textContent = '';
            const folder = typed.value.trim() || chosen;
            if (!folder) {
                err.textContent = 'choose where the music will live.';
                return;
            }
            if (pass.value !== again.value) {
                err.textContent = 'the two passwords are not the same.';
                return;
            }
            go.disabled = true;
            try {
                await post('/api/local/setup/host', { folder, admin_name: name.value.trim(), password: pass.value, internal_ok: internalOk.checked });
            }
            catch (e2) {
                go.disabled = false;
                if (e2 instanceof ApiError && e2.needs === 'internal-ok') {
                    askInternal(true, e2.message);
                    return;
                }
                err.textContent = errorText(e2);
                return;
            }
            status.textContent = 'creating your node…';
            try {
                await waitForNode();
                status.textContent = 'signing you in…';
                await login(name.value.trim(), pass.value);
                // A whole new page load: this address now belongs to the node, with none of the old state.
                // Then the last question: who can reach it. (Assigning only a new hash would not reload.)
                history.replaceState(null, '', '/#/sync/reach');
                location.reload();
            }
            catch (e3) {
                go.disabled = false;
                status.textContent = '';
                err.textContent = errorText(e3);
            }
        } }, h('label', { for: 's-name' }, 'your name'), name, h('label', { for: 's-pass' }, 'password'), pass, h('label', { for: 's-again' }, 'again'), again, go);
    clear(root);
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'set up a node'), h('a', { class: 'muted', href: '#/welcome' }, '← back')), windowBox('1 · where will the music live?', [
        h('p', { class: 'muted' }, 'a drive that stays plugged in is best. stemma puts a folder called “stemma” there.'),
        h('div', { class: 'ls-cards' }, cards), typed,
        h('p', { class: 'muted setup-lock' }, encryptHint()),
        previews === false
            ? h('p', { class: 'warn-text setup-previews' }, 'previews (waveforms, thumbnails) need ffmpeg, which was not found. everything else works; install ffmpeg and open stemma again to add them.')
            : null
    ]), windowBox('2 · who are you?', [
        h('p', { class: 'muted' }, 'this makes the first account, the admin. you can add friends later.'), form
    ]), internalNote, internalRow, err, status);
}
