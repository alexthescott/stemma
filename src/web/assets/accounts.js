import { h, clear, fmtDate, whenClosed } from './dom.js';
import { get, post, del, acceptInvite, accountUrls } from './api.js';
import { passkeysSupported, registerPasskey, PasskeyCancelled } from './webauthn.js';
import { avatar } from './avatar.js';
import { errorText } from './util.js';
function passkeyAddressAdvice() {
    if (location.hostname === '127.0.0.1' || location.hostname === '[::1]') {
        const here = `${location.protocol}//localhost${location.port ? `:${location.port}` : ''}`;
        return `Passkeys don’t work at this address. On this computer, open ${here} instead.`;
    }
    return 'Passkeys aren’t set up for this address. Open Stemma at its HTTPS address (for example over Tailscale), or at localhost on the node’s own computer, to add one.';
}
export async function inviteView(root, token, onDone) {
    clear(root);
    let who;
    try {
        who = (await get(accountUrls.invitePublic(token))).user;
    }
    catch {
        root.append(h('main', { class: 'login' }, h('h1', null, 'Stemma'), h('p', null, 'this invite link is invalid or has expired.'), h('p', { class: 'muted' }, 'ask the person who invited you for a new one.')));
        return;
    }
    const error = h('p', { class: 'error', role: 'alert' });
    const pw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    const again = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    root.append(h('main', { class: 'login' }, h('h1', null, 'Stemma'), h('p', null, `welcome, ${who}. choose a password to finish setting up your account.`), h('form', { class: 'stack', onsubmit: async (e) => {
            e.preventDefault();
            error.textContent = '';
            if (pw.value !== again.value) {
                error.textContent = 'the passwords do not match.';
                return;
            }
            try {
                const r = await acceptInvite(token, pw.value);
                onDone(r);
            }
            catch (err) {
                error.textContent = errorText(err);
            }
        } }, h('label', null, 'Password (at least 8 characters)', pw), h('label', null, 'Repeat password', again), error, h('button', { class: 'button primary', type: 'submit' }, 'create account'))));
}
const REACH_LABEL = { internet: 'anyone', tailnet: 'tailscale', lan: 'this wifi', 'this-computer': 'this computer' };
const REACH_WHO = {
    internet: 'works for anyone on the internet.',
    tailnet: 'works for devices on your tailscale network.',
    lan: 'works for devices on the same wifi as this computer.',
    'this-computer': 'only works on this computer. to invite someone elsewhere, add the address they reach this node at to public_urls in config.toml.',
};
/** The invite link at the address that reaches the most people, with the node's other addresses
 *  a tap away. The page's own address is only a fallback: `localhost` here is nobody else's. */
function linkBox(token, addresses) {
    const options = addresses.length ? addresses : [{ url: location.origin, reach: 'this-computer' }];
    const input = h('input', { type: 'text', readonly: true, 'aria-label': 'Invite link' });
    const who = h('p', { class: 'muted invite-reach' });
    const copy = h('button', { type: 'button', class: 'button small', onclick: async () => {
            try {
                await navigator.clipboard.writeText(input.value);
                copy.textContent = 'copied';
            }
            catch {
                input.select();
                copy.textContent = 'press Ctrl/Cmd+C';
            }
        } }, 'Copy');
    const pick = options.length > 1 ? h('div', { class: 'row invite-addresses', role: 'group', 'aria-label': 'Who the link is for' }) : null;
    const choose = (i) => {
        input.value = `${options[i].url}/#/invite/${token}`;
        who.textContent = REACH_WHO[options[i].reach];
        copy.textContent = 'Copy';
        pick?.querySelectorAll('button').forEach((b, j) => b.setAttribute('aria-pressed', String(i === j)));
    };
    pick?.append(...options.map((a, i) => h('button', { type: 'button', class: 'button small', title: a.url, onclick: () => choose(i) }, REACH_LABEL[a.reach])));
    choose(0);
    return h('div', { class: 'stack' }, h('div', { class: 'link-box' }, input, copy), who, pick);
}
function showInvite({ user, token, addresses }) {
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, `Invite link for ${user}`), h('p', { class: 'muted' }, 'send this to them privately. it works once and expires in 7 days. they choose their own password.'), linkBox(token, addresses || []), h('div', { class: 'row end' }, h('button', { class: 'button primary', onclick: () => dialog.close() }, 'done'))));
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
}
export async function usersView(root, me, rerender) {
    const { users } = await get(accountUrls.users);
    clear(root);
    const rows = h('ul', { class: 'user-list' });
    for (const u of users) {
        const self = u.name === me;
        rows.append(h('li', { class: 'user-row' }, h('div', { class: 'user-who' }, avatar(u.name, 40), h('div', null, h('strong', null, u.name), ' ', h('span', { class: `badge${u.role === 'admin' ? ' line' : ''}` }, u.role), u.pending && h('span', { class: 'badge' }, 'invited'), u.home && h('span', { class: 'badge', title: `signs in with ${u.home}` }, `via ${u.home}`), self && h('span', { class: 'muted' }, ' (you)'), h('div', { class: 'muted' }, `added ${fmtDate(u.created_at)}`))), h('div', { class: 'row' }, 
        // Its home node checks its password; there is none here to reset.
        !u.home && h('button', { class: 'button small', onclick: async () => {
                try {
                    showInvite(await post(accountUrls.invite(u.name)));
                }
                catch (err) {
                    alert(errorText(err));
                }
            } }, u.pending ? 'New invite link' : 'Reset password link'), !self && h('button', { class: 'button small', title: u.home && u.role !== 'admin' ? `allowed only when ${u.home} is paired as your own node` : '', onclick: async () => {
                try {
                    await post(accountUrls.role(u.name), { role: u.role === 'admin' ? 'member' : 'admin' });
                    rerender();
                }
                catch (err) {
                    alert(errorText(err));
                }
            } }, u.role === 'admin' ? 'Make member' : 'Make admin'), !self && h('button', { class: 'button small danger', onclick: async () => {
                if (!confirm(`remove ${u.name}? they are signed out immediately. their uploads stay in the history.`))
                    return;
                try {
                    await del(accountUrls.user(u.name));
                    rerender();
                }
                catch (err) {
                    alert(errorText(err));
                }
            } }, 'Remove'))));
    }
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'People'), h('button', { class: 'button primary', onclick: () => addDialog(rerender) }, 'invite someone')), h('p', { class: 'muted' }, 'members only see projects that have been shared with them. admins see everything and manage people.'), rows);
}
function addDialog(rerender) {
    const name = h('input', { type: 'text', required: true, autocomplete: 'off', placeholder: 'e.g. sam' });
    const role = h('select', null, h('option', { value: 'member' }, 'Member'), h('option', { value: 'admin' }, 'Admin'));
    const error = h('p', { class: 'error', role: 'alert' });
    const dialog = h('dialog', null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
            e.preventDefault();
            try {
                const r = await post(accountUrls.users, { name: name.value.trim(), role: role.value });
                dialog.close();
                showInvite(r);
                rerender();
            }
            catch (err) {
                error.textContent = errorText(err);
            }
        } }, h('h2', null, 'invite someone'), h('label', null, 'Name (no spaces)', name), h('label', null, 'Role', role), error, h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), h('button', { type: 'submit', class: 'button primary' }, 'create invite'))));
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
    name.focus();
}
/** A modal form with an error line and cancel / submit buttons. `submit` may throw: the message is
 *  shown and the dialog stays; call `close` when done. */
function formDialog(o) {
    const error = h('p', { class: 'error', role: 'alert' });
    const dialog = h('dialog', null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
            e.preventDefault();
            error.textContent = '';
            try {
                await o.submit(() => dialog.close());
            }
            catch (err) {
                error.textContent = errorText(err);
            }
        } }, h('h2', null, o.title), ...o.fields, error, h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'cancel'), o.ok ? h('button', { type: 'submit', class: 'button primary' }, o.ok) : '')));
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
    o.focus?.focus();
    if (o.focus?.type === 'text')
        o.focus.select();
}
export function passwordDialog() {
    const current = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    const next = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    const again = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    formDialog({
        title: 'change password', ok: 'change password', focus: current,
        fields: [
            h('p', { class: 'muted' }, 'your other sessions are signed out.'),
            h('label', null, 'Current password', current),
            h('label', null, 'New password (at least 8 characters)', next),
            h('label', null, 'Repeat new password', again)
        ],
        submit: async (close) => {
            if (next.value !== again.value)
                throw new Error('the new passwords do not match.');
            await post(accountUrls.password, { current: current.value, new: next.value });
            close();
        },
    });
}
/** Sends the browser to a paired node to confirm it as this account's home (docs/sync-model.md, "Moving an account's home"). */
export async function moveHomeDialog() {
    const { homes } = await get('/api/signin/homes');
    if (!homes.length) {
        formDialog({ title: 'move this account to my own node', fields: [
                h('p', { class: 'muted' }, 'no paired node may sign people in here yet. pair your node, then ask this node\u2019s admin to turn on "sign in with this node" for it.')
            ],
            submit: async () => { } });
        return;
    }
    const pick = h('select', { required: true }, homes.map((n) => h('option', { value: n.node }, n.name)));
    const current = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    formDialog({
        title: 'move this account to my own node', ok: 'continue',
        fields: [
            h('p', { class: 'muted' }, 'the node you pick becomes where you sign in here. your projects, access and devices stay; this password and your passkeys stop working, and you sign in here through that node from then on. you are sent there to confirm.'),
            h('label', null, 'Your node', pick),
            h('label', null, 'Current password', current)
        ],
        submit: async () => {
            const r = await post('/api/account/move/start', { home: pick.value, password: current.value });
            location.assign(r.go);
        },
    });
}
/** Renames the signed-in account. Sessions, passkeys and devices stay signed in; the page reloads
 *  so every place that shows the name picks up the new one. */
export function nameDialog(user) {
    const name = h('input', { type: 'text', value: user, autocomplete: 'username', required: true, maxlength: 64, pattern: '\\S+', spellcheck: 'false', autocapitalize: 'off' });
    const current = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    formDialog({
        title: 'change name', ok: 'change name', focus: name,
        fields: [
            h('p', { class: 'muted' }, 'you sign in with the new name from now on. you stay signed in everywhere, and earlier versions still show the old name as their author.'),
            h('label', null, 'New name (no spaces)', name),
            h('label', null, 'Current password', current)
        ],
        submit: async (close) => {
            const next = name.value.trim();
            if (next === user) {
                close();
                return;
            }
            await post(accountUrls.name, { name: next, current: current.value });
            close();
            location.reload();
        },
    });
}
function deviceGuess() {
    const p = (navigator.userAgentData?.platform || navigator.platform || '').toLowerCase();
    if (p.includes('mac') || p.includes('iphone') || p.includes('ipad') || /ios/.test(p))
        return 'Apple device';
    if (p.includes('android'))
        return 'Android phone';
    if (p.includes('win'))
        return 'Windows PC';
    if (p.includes('linux'))
        return 'Linux device';
    return 'This device';
}
export async function passkeysDialog() {
    const body = h('div', { class: 'stack' });
    const error = h('p', { class: 'error', role: 'alert' });
    const addBtn = h('button', { class: 'button primary', onclick: () => add() }, 'add a passkey');
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, 'passkeys'), h('p', { class: 'muted' }, 'sign in with Touch ID, Face ID, Windows Hello or your phone instead of a password. passkeys are tied to this site’s address.'), body, error, h('div', { class: 'row end' }, passkeysSupported() ? addBtn : null, h('button', { class: 'button', onclick: () => dialog.close() }, 'done'))));
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
    const when = (ts) => (ts ? fmtDate(ts) : 'never');
    async function load() {
        clear(body);
        error.textContent = '';
        if (!passkeysSupported()) {
            body.append(h('p', { class: 'muted' }, 'this browser does not support passkeys.'));
            return;
        }
        // A passkey is bound to the server's configured hostname; elsewhere the browser would refuse.
        const { enabled } = await get('/api/webauthn/available').catch(() => ({ enabled: true }));
        addBtn.hidden = !enabled;
        if (!enabled) {
            body.append(h('p', { class: 'muted' }, passkeyAddressAdvice()));
        }
        let passkeys;
        try {
            passkeys = (await get('/api/webauthn/credentials')).passkeys;
        }
        catch (err) {
            body.append(h('p', { class: 'error' }, errorText(err)));
            return;
        }
        if (!passkeys.length) {
            body.append(h('p', { class: 'muted' }, 'no passkeys yet. add one to sign in without a password.'));
            return;
        }
        body.append(h('ul', { class: 'user-list' }, passkeys.map((k) => h('li', { class: 'user-row' }, h('div', null, h('strong', null, k.name), h('br'), h('span', { class: 'muted' }, `added ${fmtDate(k.created_at)} · last used ${when(k.last_used)}`
            + (k.algorithm ? ` · ${k.algorithm.toLowerCase()}, not yet post-quantum` : ''))), h('button', { class: 'button small danger', onclick: async () => {
                if (!confirm(`remove the passkey "${k.name}"? it can no longer be used to sign in.`))
                    return;
                try {
                    await del(`/api/webauthn/credentials/${k.id}`);
                    await load();
                }
                catch (err) {
                    error.textContent = errorText(err);
                }
            } }, 'Remove')))));
    }
    async function add() {
        error.textContent = '';
        const raw = prompt('Name this passkey (e.g. the device it lives on):', deviceGuess());
        if (raw === null)
            return;
        const name = raw.trim();
        const password = prompt('Enter your password to confirm it is you:');
        if (!password)
            return;
        addBtn.disabled = true;
        try {
            await registerPasskey(name || undefined, password);
            await load();
        }
        catch (err) {
            if (err instanceof PasskeyCancelled)
                return;
            // The browser's own WebAuthn errors (e.g. SecurityError) explain more than a generic line.
            error.textContent = err instanceof DOMException ? `passkey failed: ${err.message}` : errorText(err);
        }
        finally {
            addBtn.disabled = false;
        }
    }
    await load();
}
export async function devicesDialog() {
    const body = h('div', { class: 'stack' });
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, 'signed-in devices'), h('p', { class: 'muted' }, 'computers that sync with this server. to add one, run ', h('code', null, `stemma login ${location.origin}`), ' on it. Revoking signs that device out immediately.'), body, h('div', { class: 'row end' }, h('button', { class: 'button primary', onclick: () => dialog.close() }, 'done'))));
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
    const when = (ts) => (ts ? fmtDate(ts) : 'never');
    async function load() {
        clear(body);
        let tokens;
        try {
            tokens = (await get(accountUrls.tokens)).tokens;
        }
        catch (err) {
            body.append(h('p', { class: 'error' }, errorText(err)));
            return;
        }
        if (!tokens.length) {
            body.append(h('p', { class: 'muted' }, 'no devices are signed in.'));
            return;
        }
        body.append(h('ul', { class: 'user-list' }, tokens.map((t) => h('li', { class: 'user-row' }, h('div', null, h('strong', null, t.name), t.current && h('span', { class: 'badge' }, 'this device'), h('br'), h('span', { class: 'muted' }, `last used ${when(t.last_used)} \u00b7 expires ${fmtDate(t.expires_at)}`)), h('button', { class: 'button small danger', onclick: async () => {
                const question = t.current
                    ? 'Revoke this device? This computer will stop syncing until you sign in again.'
                    : `Revoke “${t.name}”? It is signed out at once.`;
                if (!window.confirm(question))
                    return;
                try {
                    await del(accountUrls.token(t.id));
                    await load();
                }
                catch (err) {
                    body.append(h('p', { class: 'error' }, errorText(err)));
                }
            } }, 'Revoke')))));
    }
    await load();
}
