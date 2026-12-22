import { h, clear, fmtDate, whenClosed } from './dom.js';
import { get, post, del, acceptInvite, accountUrls } from './api.js';
import { passkeysSupported, registerPasskey, PasskeyCancelled } from './webauthn.js';
import { avatar } from './avatar.js';
import { FormError, errorText } from './util.js';
import { formDialog } from './formdialog.js';
function passkeyAddressAdvice() {
    if (location.hostname === '127.0.0.1' || location.hostname === '[::1]') {
        const here = `${location.protocol}//localhost${location.port ? `:${location.port}` : ''}`;
        return `passkeys don’t work at this address. on this computer, open ${here} instead.`;
    }
    return 'passkeys aren’t set up for this address. open stemma at its https address (for example over tailscale), or at localhost on the node’s own computer, to add one.';
}
export async function inviteView(root, token, onDone) {
    clear(root);
    let who;
    try {
        who = (await get(accountUrls.invitePublic(token))).user;
    }
    catch {
        root.append(h('main', { class: 'login' }, h('h1', null, 'stemma'), h('p', null, 'this invite link is invalid or has expired.'), h('p', { class: 'muted' }, 'ask the person who invited you for a new one.')));
        return;
    }
    const error = h('p', { class: 'error', role: 'alert' });
    const pw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    const again = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    root.append(h('main', { class: 'login' }, h('h1', null, 'stemma'), h('p', null, `welcome, ${who}. choose a password to finish setting up your account.`), h('form', { class: 'stack', onsubmit: async (e) => {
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
        } }, h('label', null, 'password (at least 8 characters)', pw), h('label', null, 'repeat password', again), error, h('button', { class: 'button primary', type: 'submit' }, 'create account'))));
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
        } }, 'copy');
    const pick = options.length > 1 ? h('div', { class: 'row invite-addresses', role: 'group', 'aria-label': 'Who the link is for' }) : null;
    const choose = (i) => {
        input.value = `${options[i].url}/#/invite/${token}`;
        who.textContent = REACH_WHO[options[i].reach];
        copy.textContent = 'copy';
        pick?.querySelectorAll('button').forEach((b, j) => b.setAttribute('aria-pressed', String(i === j)));
    };
    pick?.append(...options.map((a, i) => h('button', { type: 'button', class: 'button small', title: a.url, onclick: () => choose(i) }, REACH_LABEL[a.reach])));
    choose(0);
    return h('div', { class: 'stack' }, h('div', { class: 'link-box' }, input, copy), who, pick);
}
function showInvite({ user, token, addresses }) {
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, `invite link for ${user}`), h('p', { class: 'muted' }, 'send this to them privately. it works once and expires in 7 days. they choose their own password.'), linkBox(token, addresses || []), h('div', { class: 'row end' }, h('button', { class: 'button primary', onclick: () => dialog.close() }, 'done'))));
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
            } }, u.pending ? 'new invite link' : 'reset password link'), !self && h('button', { class: 'button small', title: u.home && u.role !== 'admin' ? `allowed only when ${u.home} is paired as your own node` : '', onclick: async () => {
                try {
                    await post(accountUrls.role(u.name), { role: u.role === 'admin' ? 'member' : 'admin' });
                    rerender();
                }
                catch (err) {
                    alert(errorText(err));
                }
            } }, u.role === 'admin' ? 'make member' : 'make admin'), !self && h('button', { class: 'button small danger', onclick: async () => {
                if (!confirm(`remove ${u.name}? they are signed out immediately. their uploads stay in the history.`))
                    return;
                try {
                    await del(accountUrls.user(u.name));
                    rerender();
                }
                catch (err) {
                    alert(errorText(err));
                }
            } }, 'remove'))));
    }
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'people'), h('button', { class: 'button primary', onclick: () => addDialog(rerender) }, 'invite someone')), h('p', { class: 'muted' }, 'members only see projects that have been shared with them. admins see everything and manage people.'), rows);
}
function addDialog(rerender) {
    const name = h('input', { type: 'text', required: true, autocomplete: 'off', placeholder: 'e.g. sam' });
    const role = h('select', null, h('option', { value: 'member' }, 'member'), h('option', { value: 'admin' }, 'admin'));
    formDialog({
        title: 'invite someone', ok: 'create invite', focus: name,
        body: [h('label', null, 'name (no spaces)', name), h('label', null, 'role', role)],
        submit: async (close) => {
            const r = await post(accountUrls.users, { name: name.value.trim(), role: role.value });
            close();
            showInvite(r);
            rerender();
        },
    });
}
export function passwordDialog() {
    const current = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    const next = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    const again = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 8 });
    formDialog({
        title: 'change password', ok: 'change password', focus: current,
        body: [
            h('p', { class: 'muted' }, 'your other sessions are signed out.'),
            h('label', null, 'current password', current),
            h('label', null, 'new password (at least 8 characters)', next),
            h('label', null, 'repeat new password', again)
        ],
        submit: async (close) => {
            if (next.value !== again.value)
                throw new FormError('the new passwords do not match.');
            await post(accountUrls.password, { current: current.value, new: next.value });
            close();
        },
    });
}
/** Sends the browser to a paired node to confirm it as this account's home (docs/sync-model.md, "Moving an account's home"). */
export async function moveHomeDialog() {
    const { homes } = await get('/api/signin/homes');
    if (!homes.length) {
        formDialog({ title: 'move this account to my own node', body: [
                h('p', { class: 'muted' }, 'no paired node may sign people in here yet. pair your node, then ask this node\u2019s admin to turn on "sign in with this node" for it.')
            ],
            submit: async () => { } });
        return;
    }
    const pick = h('select', { required: true }, homes.map((n) => h('option', { value: n.node }, n.name)));
    const current = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    formDialog({
        title: 'move this account to my own node', ok: 'continue',
        body: [
            h('p', { class: 'muted' }, 'the node you pick becomes where you sign in here. your projects, access and devices stay; this password and your passkeys stop working, and you sign in here through that node from then on. you are sent there to confirm.'),
            h('label', null, 'your node', pick),
            h('label', null, 'current password', current)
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
        body: [
            h('p', { class: 'muted' }, 'you sign in with the new name from now on. you stay signed in everywhere, and earlier versions still show the old name as their author.'),
            h('label', null, 'new name (no spaces)', name),
            h('label', null, 'current password', current)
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
        return 'apple device';
    if (p.includes('android'))
        return 'android phone';
    if (p.includes('win'))
        return 'windows pc';
    if (p.includes('linux'))
        return 'linux device';
    return 'this device';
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
            } }, 'remove')))));
    }
    // A form rather than prompt(): the password is masked, a password manager can fill it, and iOS
    // doesn't block it.
    function add() {
        error.textContent = '';
        const nameInput = h('input', { type: 'text', name: 'passkey-name', value: deviceGuess(), autocomplete: 'off' });
        const passwordInput = h('input', { type: 'password', name: 'password', autocomplete: 'current-password', required: true });
        const d = formDialog({
            title: 'add a passkey', ok: 'add passkey', focus: nameInput,
            body: [
                h('label', null, 'name (for example, the device it is on)', nameInput),
                h('label', null, 'your password, to confirm it is you', passwordInput)
            ],
            canSubmit: () => passwordInput.value.length > 0,
            submit: async (close) => {
                addBtn.disabled = true;
                try {
                    await registerPasskey(nameInput.value.trim() || undefined, passwordInput.value);
                }
                catch (err) {
                    if (err instanceof PasskeyCancelled) {
                        close();
                        return;
                    }
                    // The browser's own WebAuthn errors (e.g. SecurityError) explain more than a generic line.
                    throw err instanceof DOMException ? new FormError(`passkey failed: ${err.message}`) : err;
                }
                finally {
                    addBtn.disabled = false;
                }
                close();
                await load();
            },
        });
        passwordInput.addEventListener('input', d.refresh);
    }
    await load();
}
export async function devicesDialog() {
    const body = h('div', { class: 'stack' });
    const dialog = h('dialog', { class: 'wide' }, h('div', { class: 'stack' }, h('h2', null, 'signed-in devices'), h('p', { class: 'muted' }, 'computers that sync with this server. to add one, run ', h('code', null, `stemma login ${location.origin}`), ' on it. revoking signs that device out immediately.'), body, h('div', { class: 'row end' }, h('button', { class: 'button primary', onclick: () => dialog.close() }, 'done'))));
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
                    ? 'revoke this device? this computer will stop syncing until you sign in again.'
                    : `revoke “${t.name}”? it is signed out at once.`;
                if (!window.confirm(question))
                    return;
                try {
                    await del(accountUrls.token(t.id));
                    await load();
                }
                catch (err) {
                    body.append(h('p', { class: 'error' }, errorText(err)));
                }
            } }, 'revoke')))));
    }
    await load();
}
