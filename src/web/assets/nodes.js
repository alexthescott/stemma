// Fetching only adds copies named line@node; your own lines never move.
import { h, clear, windowBox, fmtDate } from './dom.js';
import { get, post } from './api.js';
import { ago } from './ago.js';
import { activityWords, getNodes, unpair, nodeUrls } from './jobs.js';
import { fetchPanel } from './fetchpanel.js';
import { openPushDialog } from './push.js';
import { hashFor } from './project.js';
import { FormError, errorText } from './util.js';
export async function nodesView(root) {
    const data = await getNodes();
    clear(root);
    const refresh = () => nodesView(root);
    const peerWindows = data.peers.map((p) => peerWindow(p, data.projects, refresh));
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'nodes'), h('span', { class: 'muted' }, 'other Stemma nodes you exchange versions with · nothing syncs by itself')), thisNode(data.node, refresh), bigFetch(data), ...(peerWindows.length ? peerWindows : [windowBox('linked nodes', [
            h('p', null, 'no node is linked yet.'),
            h('p', { class: 'muted' }, 'a link is trust between two nodes. it is separate from the accounts this computer is signed in to, which are listed under accounts and stay until you sign out of them.'),
            h('p', { class: 'muted' }, 'create an invite code here and enter it on the other node, or enter a code from the other node above.')
        ])]));
}
function thisNode(node, refresh) {
    const invite = h('div', { class: 'invite-out', role: 'status', 'aria-live': 'polite' });
    const inviteBtn = h('button', { class: 'button', type: 'button', onclick: async () => {
            inviteBtn.disabled = true;
            try {
                const r = await post(nodeUrls.invite);
                invite.replaceChildren(h('p', null, 'one-time code (valid ', Math.round(r.expires_in_secs / 60), ' minutes, works once):'), h('p', { class: 'code-box' }, r.code), h('p', { class: 'muted' }, `on the other node: nodes ▸ “link to a node”, enter this node’s address and the code. both screens show a fingerprint; they should match what each side shows for the other (this node: ${r.fingerprint}).`));
            }
            catch (err) {
                invite.replaceChildren(h('p', { class: 'error' }, errorText(err)));
            }
            inviteBtn.disabled = false;
        } }, 'create an invite code');
    const url = h('input', { type: 'text', placeholder: 'the other node\u2019s address, starting with https or http', autocomplete: 'off', spellcheck: 'false', required: true });
    const code = h('input', { type: 'text', autocomplete: 'off', spellcheck: 'false', required: true });
    const name = h('input', { type: 'text', autocomplete: 'off', placeholder: 'optional' });
    const mine = h('input', { type: 'text', autocomplete: 'off', spellcheck: 'false', placeholder: 'optional: how they can reach this node' });
    const err = h('p', { class: 'error', role: 'alert' });
    const joinBtn = h('button', { class: 'button primary', type: 'submit' }, 'link');
    const join = h('form', { class: 'stack join-form', onsubmit: async (e) => {
            e.preventDefault();
            err.textContent = '';
            joinBtn.disabled = true;
            try {
                await post(nodeUrls.join, { url: url.value.trim(), code: code.value.trim(), name: name.value.trim() || undefined, my_url: mine.value.trim() || undefined });
                refresh();
            }
            catch (er) {
                err.textContent = errorText(er);
                joinBtn.disabled = false;
            }
        } }, h('label', null, '> their address', url), h('label', null, '> their code', code), h('label', null, '> call it (optional)', name), h('label', null, '> your address (optional)', mine), h('p', { class: 'muted' }, 'give your address if the other node should also be able to fetch from and push to this one. leave it empty if only this node will start transfers (a laptop behind a router, say).'), err, joinBtn);
    return windowBox('this node', [
        h('p', null, h('strong', null, node.name), ' ', h('span', { class: 'badge' }, node.fingerprint)),
        h('p', { class: 'muted' }, 'the fingerprint is this node’s identity. compare it with what the other node shows for you before trusting a link.'),
        h('div', { class: 'two-col' }, h('section', null, h('h2', null, 'let another node link to this one'), inviteBtn, invite), h('section', null, h('h2', null, 'link to a node'), join)),
        keyBackup()
    ], 'node-win');
}
/** The node's identity key, locked with a passphrase, saved as a file (docs/crypto.md). */
function keyBackup() {
    const pass = h('input', { type: 'password', autocomplete: 'new-password', minlength: '12', id: 'key-pass' });
    const again = h('input', { type: 'password', autocomplete: 'new-password', id: 'key-again' });
    const err = h('p', { class: 'error', role: 'alert' });
    const done = h('p', { class: 'muted', role: 'status' });
    const btn = h('button', { class: 'button', type: 'submit' }, 'save the key file');
    const form = h('form', { class: 'key-backup', onsubmit: async (e) => {
            e.preventDefault();
            err.textContent = '';
            done.textContent = '';
            if (pass.value.length < 12) {
                err.textContent = 'use at least 12 characters: the file is only as safe as this passphrase.';
                return;
            }
            if (pass.value !== again.value) {
                err.textContent = 'the two passphrases are not the same.';
                return;
            }
            btn.disabled = true;
            try {
                const r = await post('/api/nodes/key-export', { passphrase: pass.value });
                const url = URL.createObjectURL(new Blob([r.file], { type: 'text/plain' }));
                const a = h('a', { href: url, download: r.name });
                document.body.append(a);
                a.click();
                a.remove();
                setTimeout(() => URL.revokeObjectURL(url), 10_000);
                pass.value = '';
                again.value = '';
                done.textContent = `saved ${r.name}. keep it off this drive, with the passphrase somewhere else. to use it: stemma node import-key --from ${r.name}`;
            }
            catch (er) {
                err.textContent = errorText(er);
            }
            finally {
                btn.disabled = false;
            }
        } }, h('label', { for: 'key-pass' }, '> passphrase (12 characters or more)'), pass, h('label', { for: 'key-again' }, '> again'), again, btn, err, done);
    return h('section', null, h('h2', null, 'back up this node’s key'), h('p', { class: 'muted' }, 'the key is what makes this node itself to the nodes linked with it. if the drive is lost with the key on it, a backup of the store comes back as a new node and every link has to be made again. save the key somewhere other than this drive: another disk, or a password manager.'), form);
}
function bigFetch(data) {
    const linked = data.peers.filter((p) => p.url);
    const out = h('div', { class: 'fetch-all' });
    const btn = h('button', { class: 'button primary big', type: 'button', disabled: linked.length === 0, onclick: async () => {
            btn.disabled = true;
            out.replaceChildren();
            const mine = linked.map((p) => {
                const panel = fetchPanel(p.name, null, () => { });
                out.append(h('section', { class: 'fetch-peer' }, h('h2', null, p.name), panel));
                return panel;
            });
            for (const panel of mine)
                await panel.check();
            btn.disabled = false;
            btn.textContent = 'fetch again';
        } }, 'fetch');
    return windowBox('what’s new', [
        h('p', null, linked.length
            ? 'fetch asks every linked node what it has that you don’t. it only looks: nothing is downloaded until you press download under a node.'
            : 'link a node to see what it has.'),
        btn, out
    ], 'fetch-win');
}
function peerWindow(p, projects, refresh) {
    const remote = h('div', { class: 'remote' }, h('p', { class: 'muted' }, 'asking the node what it allows…'));
    const state = h('span', { class: 'badge' }, 'checking…');
    get(nodeUrls.remote(p.name)).then((r) => fillRemote(remote, state, p, r, refresh)).catch((err) => {
        state.textContent = 'unreachable';
        state.className = 'badge warn';
        remote.replaceChildren(h('p', { class: 'error' }, errorText(err)));
    });
    const grants = grantTable(p, projects, refresh);
    const history = p.activity.length
        ? h('ul', { class: 'plain' }, p.activity.map((a) => h('li', { class: 'muted' }, `${activityWords(a.kind, 'sentence')} “${a.project}” ${ago(a.at)}`, h('span', { class: 'when' }, ` (${fmtDate(a.at)})`))))
        : h('p', { class: 'muted' }, 'no transfers with this node yet.');
    return windowBox(`node ▸ ${p.name}`, [
        h('div', { class: 'row wrap center' }, h('span', { class: 'badge' }, p.fingerprint), state, h('span', { class: 'muted' }, p.url || 'no address (it linked to you, so you can’t reach it from here)'), p.last_seen && h('span', { class: 'muted' }, `last heard from ${ago(p.last_seen)}`)),
        h('div', { class: 'two-col' }, h('section', null, h('h2', null, `what ${p.name} may do here`), grants), h('section', null, h('h2', null, `what you may do on ${p.name}`), remote)),
        h('h2', null, 'history'), history,
        kindRow(p, refresh),
        cloningRow(p, refresh),
        signinRow(p, refresh),
        addressForm(p, refresh),
        h('div', { class: 'row end' }, h('button', { class: 'button danger small', type: 'button', onclick: async () => {
                if (!confirm(`unlink ${p.name}? copies already received stay; they just can’t exchange more until you link again.`))
                    return;
                try {
                    await unpair(p.name);
                    refresh();
                }
                catch (err) {
                    alert(errorText(err));
                }
            } }, 'unlink this node'))
    ], 'peer-win');
}
/** Where the page remembers which node is being paired while the browser is away signing in. */
export const SAME_ACCOUNT_PEER = 'stemma:same-account-peer';
// Saying the nodes are one person's means signing in at the other node, which then gets a copy of
// the person's projects and access when it pulls. Saying they are not removes nothing.
export function kindRow(p, refresh) {
    const err = h('p', { class: 'error', role: 'alert' });
    const same = p.kind === 'same';
    const btn = h('button', { class: `button small${same ? '' : ' primary'}`, type: 'button', onclick: async () => {
            err.textContent = '';
            btn.disabled = true;
            try {
                if (same) {
                    if (!confirm(`stop treating ${p.name} as your own node? nothing is removed; access stops being kept in step.`)) {
                        btn.disabled = false;
                        return;
                    }
                    await post(nodeUrls.kind(p.name), { kind: 'other' });
                    refresh();
                    return;
                }
                if (!p.url)
                    throw new FormError(`there is no address for ${p.name}, so this browser can't be sent there to sign in. set its address first.`);
                if (!confirm(`this means you sign in at ${p.url} with your own account, and that node then copies your projects and your access to them here when this node pulls. you stay an admin only on ${p.name}. your browser has to be able to open ${p.url}. continue?`)) {
                    btn.disabled = false;
                    return;
                }
                const r = await post(nodeUrls.sameStart(p.name), {});
                try {
                    sessionStorage.setItem(SAME_ACCOUNT_PEER, p.name);
                }
                catch { /* the page asks again */ }
                location.assign(r.go);
            }
            catch (er) {
                err.textContent = errorText(er);
                btn.disabled = false;
            }
        } }, same ? 'set back to another person\u2019s' : 'this is my node too');
    return settingSection('node-kind', 'whose node is it', same
        ? `${p.name} is your own node: your projects and your access to them are kept in step when you sync.`
        : `${p.name} is someone else\u2019s node, or one you have not said is yours. only the owners of a project you clone come with it.`, btn, err);
}
/** One of a pairing's settings: what it means now, and the button that changes it. */
function settingSection(cls, title, said, btn, err) {
    return h('section', { class: cls }, h('h2', null, title), h('div', { class: 'row wrap center' }, h('span', null, said), btn), err);
}
/** A setting that is on or off; `ask` is confirmed before turning it off. */
function switchRow(o) {
    const err = h('p', { class: 'error', role: 'alert' });
    const btn = h('button', { class: `button small${o.on ? '' : ' primary'}`, type: 'button', onclick: async () => {
            if (o.on && o.ask && !confirm(o.ask))
                return;
            btn.disabled = true;
            err.textContent = '';
            try {
                await post(o.url, { allowed: !o.on });
                o.refresh();
            }
            catch (er) {
                err.textContent = errorText(er);
                btn.disabled = false;
            }
        } }, o.on ? 'stop' : 'allow');
    return settingSection(o.cls, o.title, o.said, btn, err);
}
// On between your own nodes, off between two people's until an admin turns it on; off keeps what was allowed.
export function cloningRow(p, refresh) {
    const on = !!p.cloning_allowed;
    return switchRow({
        cls: 'node-cloning', title: 'cloning to this node', on, url: nodeUrls.cloning(p.name), refresh,
        said: on
            ? `a project\u2019s admins can let ${p.name} clone it. stopping keeps what was allowed but hides it from ${p.name}.`
            : `projects can\u2019t be cloned to ${p.name} until you allow it here.`,
    });
}
// Off until chosen; turning it off signs out everyone it signed in.
export function signinRow(p, refresh) {
    const on = !!p.signin_allowed;
    return switchRow({
        cls: 'signin-allow', title: 'sign in with this node', on, url: nodeUrls.signin(p.name), refresh,
        ask: `stop ${p.name} signing people in here? everyone it signed in is signed out now.`,
        said: on
            ? `people with an account on ${p.name} can sign in here with it. they see only the projects you share with them.`
            : `people with an account on ${p.name} can’t sign in here with it.`,
    });
}
function addressForm(p, refresh) {
    const input = h('input', { type: 'text', value: p.url || '', spellcheck: 'false', autocomplete: 'off', 'aria-label': `Address of ${p.name}`, placeholder: 'not set' });
    const err = h('p', { class: 'error', role: 'alert' });
    return h('details', { class: 'address' }, h('summary', null, 'address'), h('form', { class: 'row wrap', onsubmit: async (e) => {
            e.preventDefault();
            err.textContent = '';
            try {
                await post(nodeUrls.address(p.name), { url: input.value.trim() || null });
                refresh();
            }
            catch (er) {
                err.textContent = errorText(er);
            }
        } }, input, h('button', { class: 'button small', type: 'submit' }, 'save'), err), h('p', { class: 'muted' }, 'where this node is reached from here. change it if its name or IP moved. the link itself (the keys) is not affected.'));
}
function grantTable(p, projects, refresh) {
    if (!projects.length)
        return h('p', { class: 'muted' }, 'you have no projects yet.');
    const err = h('p', { class: 'error', role: 'alert' });
    const has = (list, name) => list.some((x) => x.name === name);
    const toggle = (project, field, on) => async (e) => {
        e.target.disabled = true;
        err.textContent = '';
        try {
            await post(nodeUrls.grants(p.name), { project, [field]: on });
            refresh();
        }
        catch (er) {
            err.textContent = errorText(er);
            e.target.disabled = false;
        }
    };
    const rows = projects.map((name) => {
        const read = has(p.may_read, name);
        const push = has(p.may_push, name);
        const cell = (on, field, label) => h('button', {
            class: 'button small', type: 'button', 'aria-pressed': String(on),
            title: on ? `${p.name} ${label}. press to stop.` : `let ${p.name} ${label}.`,
            onclick: toggle(name, field, !on),
        }, on ? 'allowed' : 'no');
        return h('tr', null, h('th', { scope: 'row' }, h('a', { href: hashFor(name) }, name)), h('td', { 'data-label': 'fetch from me' }, cell(read, 'read', 'fetch this from you')), h('td', { 'data-label': 'push into mine' }, cell(push, 'push', 'push into this (it arrives as a copy; your lines never move)')));
    });
    return h('div', { class: 'table-wrap' }, h('table', { class: 'grid' }, h('thead', null, h('tr', null, h('th', { scope: 'col' }, 'project'), h('th', { scope: 'col', title: 'they download your versions' }, `↓ ${p.name} fetches`), h('th', { scope: 'col', title: 'they send you lines to merge' }, `↑ ${p.name} pushes`))), h('tbody', null, rows)), err);
}
function fillRemote(el, state, p, r, refresh) {
    if (!r.reachable) {
        state.textContent = 'unreachable';
        state.className = 'badge warn';
        el.replaceChildren(h('p', { class: 'error' }, r.error || 'no answer.'), h('p', { class: 'muted' }, 'if it is on a laptop or behind a router, it can still push to you; you can’t reach it from here.'));
        return;
    }
    state.textContent = 'reachable';
    state.className = 'badge';
    const fetchable = r.may_fetch || [];
    const pushable = r.may_push || [];
    const parts = [];
    parts.push(h('h3', null, '↓ you may fetch'));
    if (!fetchable.length)
        parts.push(h('p', { class: 'muted' }, `${p.name} has not shared anything with you yet. ask its admin to allow it under sync ▸ nodes.`));
    else {
        const all = fetchPanel(p.name, null, refresh);
        parts.push(h('p', null, fetchable.map((x) => x.name).join(', ')), all);
    }
    parts.push(h('h3', null, '↑ you may push into'));
    if (!pushable.length)
        parts.push(h('p', { class: 'muted' }, `${p.name} does not accept pushes from you yet.`));
    else {
        parts.push(h('ul', { class: 'plain' }, pushable.map((x) => h('li', { class: 'row center' }, h('span', null, x.name), h('button', { class: 'button small', type: 'button', onclick: () => openPushDialog({ project: x.name, peer: p.name, onDone: refresh }) }, 'push…')))));
    }
    el.replaceChildren(...parts);
}
