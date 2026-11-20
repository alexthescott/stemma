// Signing in with another node. On the node being visited, the sign-in page offers each node its
// admin lets sign people in; the browser goes to that node (the home node), where the person
// confirms, and comes back with a signed answer. See src/server/vouch.rs.
import { h, clear, windowBox } from './dom.js';
import { get, post, setCsrf, ApiError } from './api.js';
import { errorText } from './util.js';
/** Where to go once signed in, when sign-in interrupted something (a node asking to vouch). */
const AFTER_KEY = 'stemma:after-signin';
export function rememberAfterSignin(hash) {
    try {
        sessionStorage.setItem(AFTER_KEY, hash);
    }
    catch { /* private window: back to the start */ }
}
export function takeAfterSignin() {
    try {
        const v = sessionStorage.getItem(AFTER_KEY);
        sessionStorage.removeItem(AFTER_KEY);
        return v && v.startsWith('#/') ? v : '#/';
    }
    catch {
        return '#/';
    }
}
/** "sign in with macmini" buttons for the sign-in page, or nothing when no node may. */
export function homeButtons(error) {
    const row = h('div', { class: 'stack signin-homes', hidden: true });
    get('/api/signin/homes').then(({ homes }) => {
        if (!homes.length)
            return;
        row.append(h('span', { class: 'or-line', 'aria-hidden': 'true' }, 'or'), ...homes.map((home) => {
            const b = h('button', { type: 'button', class: 'button', onclick: async () => {
                    error.textContent = '';
                    b.disabled = true;
                    try {
                        const r = await post('/api/signin/elsewhere', { home: home.node });
                        location.assign(r.go);
                    }
                    catch (err) {
                        error.textContent = errorText(err);
                        b.disabled = false;
                    }
                } }, `sign in with ${home.name}`);
            return b;
        }));
        row.hidden = false;
    }).catch(() => { });
    return row;
}
/** At the home node: another node asks to sign the person in there. Shown once signed in here. */
export async function vouchView(root, request, user) {
    const error = h('p', { class: 'error', role: 'alert' });
    let asking;
    try {
        asking = await post('/api/signin/vouch', { request, peek: true });
    }
    catch (err) {
        clear(root);
        root.append(windowBox('sign in elsewhere', [h('p', { class: 'error' }, errorText(err)), h('a', { class: 'button', href: '#/' }, 'back to projects')]));
        return;
    }
    const go = h('button', { type: 'button', class: 'button primary', onclick: async () => {
            go.disabled = true;
            error.textContent = '';
            try {
                const r = await post('/api/signin/vouch', { request });
                location.assign(r.go);
            }
            catch (err) {
                error.textContent = errorText(err);
                go.disabled = false;
            }
        } }, `sign in at ${asking.node}`);
    clear(root);
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'sign in elsewhere')), windowBox(`${asking.node} asks who you are`, [
        h('p', null, `${asking.node} wants to sign you in as `, h('strong', null, user), ' from this node.'),
        h('p', { class: 'muted' }, `you go back to ${asking.back} afterwards. ${asking.node} decides what you can see there; this node shares nothing by it.`),
        error,
        h('div', { class: 'row' }, go, h('a', { class: 'button', href: '#/' }, 'cancel'))
    ]));
}
/** Back at the visited node with the home node's answer: finish signing in. */
export async function signinFromView(root, assertion, onSignedIn) {
    clear(root);
    const status = h('p', { class: 'muted', role: 'status' }, 'signing you in…');
    root.append(h('main', { class: 'login' }, windowBox('sign in', [status])));
    try {
        const r = await post('/api/signin/from', { assertion });
        setCsrf(r.csrf);
        onSignedIn(r);
    }
    catch (err) {
        status.className = 'error';
        status.textContent = err instanceof ApiError ? err.message : errorText(err);
        status.after(h('a', { class: 'button', href: '#/login' }, 'back to sign in'));
    }
}
