// Signing in with another node. On the node being visited, the sign-in page offers each node its
// admin lets sign people in; the browser goes to that node (the home node), where the person
// confirms, and comes back with a signed answer. See src/server/vouch.rs.
import { h, clear, windowBox } from './dom.js';
import { get, post, setCsrf, ApiError } from './api.js';
import type { SignedIn, SigninHome } from './model.js';
import { errorText } from './util.js';

/** Where to go once signed in, when sign-in interrupted something (a node asking to vouch). */
const AFTER_KEY = 'stemma:after-signin';

export function rememberAfterSignin(hash: string) {
  try { sessionStorage.setItem(AFTER_KEY, hash); } catch { /* private window: back to the start */ }
}

export function takeAfterSignin(): string {
  try {
    const v = sessionStorage.getItem(AFTER_KEY);
    sessionStorage.removeItem(AFTER_KEY);
    return v && v.startsWith('#/') ? v : '#/';
  } catch { return '#/'; }
}

/** "sign in with macmini" buttons for the sign-in page, or nothing when no node may. */
export function homeButtons(error: HTMLElement): HTMLElement {
  const row = h('div', { class: 'stack signin-homes', hidden: true });
  get<{ homes: SigninHome[] }>('/api/signin/homes').then(({ homes }) => {
    if (!homes.length) return;
    row.append(h('span', { class: 'or-line', 'aria-hidden': 'true' }, 'or'),
      ...homes.map((home) => {
        const b: HTMLButtonElement = h('button', { type: 'button', class: 'button', onclick: async () => {
          error.textContent = '';
          b.disabled = true;
          try {
            const r = await post<{ go: string }>('/api/signin/elsewhere', { home: home.node });
            location.assign(r.go);
          } catch (err) { error.textContent = errorText(err); b.disabled = false; }
        } }, `sign in with ${home.name}`);
        return b;
      }));
    row.hidden = false;
  }).catch(() => { /* an older node, or none: only the usual sign-in */ });
  return row;
}

/** At the home node: another node asks to sign the person in there. Shown once signed in here. */
export async function vouchView(root: HTMLElement, request: string, user: string) {
  const error = h('p', { class: 'error', role: 'alert' });
  let asking: { node: string; back: string; purpose?: string | null };
  try {
    asking = await post<{ node: string; back: string; purpose?: string | null }>('/api/signin/vouch', { request, peek: true });
  } catch (err) {
    clear(root);
    root.append(windowBox('sign in elsewhere', [h('p', { class: 'error' }, errorText(err)), h('a', { class: 'button', href: '#/' }, 'back to projects')]));
    return;
  }
  const go: HTMLButtonElement = h('button', { type: 'button', class: 'button primary', onclick: async () => {
    go.disabled = true;
    error.textContent = '';
    try {
      const r = await post<{ go: string }>('/api/signin/vouch', { request });
      location.assign(r.go);
    } catch (err) { error.textContent = errorText(err); go.disabled = false; }
  } }, asking.purpose === 'same-account' ? `yes, ${asking.node} is my node` : `sign in at ${asking.node}`);
  clear(root);
  if (asking.purpose === 'same-account') {
    root.append(
      h('div', { class: 'page-head' }, h('h1', null, 'pair your own node')),
      windowBox(`is ${asking.node} your node?`, [
        h('p', null, `${asking.node} says it is another node of yours, and asks you to confirm as `, h('strong', null, user), ' from this node.'),
        h('p', null, `if you agree, your projects and your access to them are copied to ${asking.node} when it pulls. you stay an admin only on this node.`),
        h('p', { class: 'muted' }, `you go back to ${asking.back} afterwards to finish. say no if ${asking.node} belongs to someone else.`),
        error,
        h('div', { class: 'row' }, go, h('a', { class: 'button', href: '#/' }, 'no'))]));
    return;
  }
  root.append(
    h('div', { class: 'page-head' }, h('h1', null, 'sign in elsewhere')),
    windowBox(`${asking.node} asks who you are`, [
      h('p', null, `${asking.node} wants to sign you in as `, h('strong', null, user), ' from this node.'),
      h('p', { class: 'muted' }, `you go back to ${asking.back} afterwards. ${asking.node} decides what you can see there; this node shares nothing by it.`),
      error,
      h('div', { class: 'row' }, go, h('a', { class: 'button', href: '#/' }, 'cancel'))]));
}

/** Back at the node that asked, with the home node's agreement that it is the person's own: finish pairing. */
export async function sameAccountView(root: HTMLElement, assertion: string) {
  clear(root);
  const status = h('p', { class: 'muted', role: 'status' }, 'pairing…');
  root.append(
    h('div', { class: 'page-head' }, h('h1', null, 'pair your own node')),
    windowBox('pairing', [status]));
  let peer = '';
  try { peer = sessionStorage.getItem('stemma:same-account-peer') || ''; sessionStorage.removeItem('stemma:same-account-peer'); } catch { /* none */ }
  const fail = (text: string) => {
    status.className = 'error';
    status.textContent = text;
    status.after(h('a', { class: 'button', href: '#/sync/nodes' }, 'back to nodes'));
  };
  if (!peer) { fail('this page does not know which node was being paired. start again from the node\u2019s page.'); return; }
  try {
    const r = await post<{ person: string }>(`/api/nodes/${encodeURIComponent(peer)}/same-account/finish`, { assertion });
    status.textContent = `${peer} is now your own node. you appear here as ${r.person}; sync to bring your projects and access over.`;
    status.after(h('a', { class: 'button primary', href: '#/sync/nodes' }, 'back to nodes'));
  } catch (err) { fail(errorText(err)); }
}

/** Back at the visited node with the home node's answer: finish signing in. */
export async function signinFromView(root: HTMLElement, assertion: string, onSignedIn: (s: SignedIn) => void) {
  clear(root);
  const status = h('p', { class: 'muted', role: 'status' }, 'signing you in…');
  root.append(h('main', { class: 'login' }, windowBox('sign in', [status])));
  try {
    const r = await post<SignedIn>('/api/signin/from', { assertion });
    setCsrf(r.csrf);
    onSignedIn(r);
  } catch (err) {
    status.className = 'error';
    status.textContent = err instanceof ApiError ? err.message : errorText(err);
    status.after(h('a', { class: 'button', href: '#/login' }, 'back to sign in'));
  }
}
