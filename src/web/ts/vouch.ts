// The visited node's sign-in page sends the browser to the home node, where the person confirms;
// it comes back with a signed answer (src/server/vouch.rs).
import { h, clear, windowBox } from './dom.js';
import { get, post, setCsrf } from './api.js';
import type { SignedIn, SigninHome } from './model.js';
import { FormError, errorText } from './util.js';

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

type Asked = { node: string; back: string; purpose?: string | null };

const ASKS: Record<string, (a: Asked, user: string) => { head: string; box: string; yes: string; no: string; text: (Node | string)[] }> = {
  '': (a, user) => ({
    head: 'sign in elsewhere', box: `${a.node} asks who you are`, yes: `sign in at ${a.node}`, no: 'cancel',
    text: [
      h('p', null, `${a.node} wants to sign you in as `, h('strong', null, user), ' from this node.'),
      h('p', { class: 'muted' }, `you go back to ${a.back} afterwards. ${a.node} decides what you can see there; this node shares nothing by it.`)],
  }),
  'same-account': (a, user) => ({
    head: 'pair your own node', box: `is ${a.node} your node?`, yes: `yes, ${a.node} is my node`, no: 'no',
    text: [
      h('p', null, `${a.node} says it is another node of yours, and asks you to confirm as `, h('strong', null, user), ' from this node.'),
      h('p', null, `if you agree, your projects and your access to them are copied to ${a.node} when it pulls. you stay an admin only on this node.`),
      h('p', { class: 'muted' }, `you go back to ${a.back} afterwards to finish. say no if ${a.node} belongs to someone else.`)],
  }),
  'move-home': (a, user) => ({
    head: 'move your account here', box: `move your account on ${a.node} here?`, yes: 'yes, move my account to this node', no: 'no',
    text: [
      h('p', null, `${a.node} asks to make this node the place its account for you signs in, confirmed as `, h('strong', null, user), '.'),
      h('p', null, `if you agree, you sign in on ${a.node} through this node from then on, for a day at a time. nothing is copied from either node.`),
      h('p', { class: 'muted' }, `you go back to ${a.back} afterwards to finish. say no if that account is not yours.`)],
  }),
};

/** At the home node: another node asks to sign the person in, pair as theirs, or take over their account. */
export async function vouchView(root: HTMLElement, request: string, user: string) {
  const error = h('p', { class: 'error', role: 'alert' });
  let asking: Asked;
  try {
    asking = await post<Asked>('/api/signin/vouch', { request, peek: true });
  } catch (err) {
    clear(root);
    root.append(windowBox('sign in elsewhere', [h('p', { class: 'error' }, errorText(err)), h('a', { class: 'button', href: '#/' }, 'back to projects')]));
    return;
  }
  const ask = (ASKS[asking.purpose || ''] || ASKS[''])(asking, user);
  const go: HTMLButtonElement = h('button', { type: 'button', class: 'button primary', onclick: async () => {
    go.disabled = true;
    error.textContent = '';
    try {
      const r = await post<{ go: string }>('/api/signin/vouch', { request });
      location.assign(r.go);
    } catch (err) { error.textContent = errorText(err); go.disabled = false; }
  } }, ask.yes);
  clear(root);
  root.append(
    h('div', { class: 'page-head' }, h('h1', null, ask.head)),
    windowBox(ask.box, [...ask.text, error, h('div', { class: 'row wrap vouch-actions' }, go, h('a', { class: 'button', href: '#/' }, ask.no))]));
}

/** The page for an answer to a request this node made: runs `finish`, then `done` fills in the result or the error shows. */
async function answerPage<T>(root: HTMLElement, heading: string, working: string, finish: () => Promise<T>, done: (result: T, status: HTMLElement) => void, back = { href: '#/', text: 'back to projects' }) {
  clear(root);
  const status = h('p', { class: 'muted', role: 'status' }, working);
  root.append(h('div', { class: 'page-head' }, h('h1', null, heading)), windowBox(heading, [status]));
  try {
    done(await finish(), status);
  } catch (err) {
    status.className = 'error';
    status.textContent = errorText(err);
    status.after(h('a', { class: 'button', href: back.href }, back.text));
  }
}

/** Back at the node that asked, with the home node's agreement that it is the person's own: finish pairing. */
export async function sameAccountView(root: HTMLElement, assertion: string) {
  let peer = '';
  try { peer = sessionStorage.getItem('stemma:same-account-peer') || ''; sessionStorage.removeItem('stemma:same-account-peer'); } catch { /* none */ }
  await answerPage(root, 'pair your own node', 'pairing…', async () => {
    if (!peer) throw new FormError('this page does not know which node was being paired. start again from the node\u2019s page.');
    return post<{ person: string }>(`/api/nodes/${encodeURIComponent(peer)}/same-account/finish`, { assertion });
  }, (r, status) => {
    status.textContent = `${peer} is now your own node. you appear here as ${r.person}; sync to bring your projects and access over.`;
    status.after(h('a', { class: 'button primary', href: '#/sync/nodes' }, 'back to nodes'));
  }, { href: '#/sync/nodes', text: 'back to nodes' });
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
    status.textContent = errorText(err);
    status.after(h('a', { class: 'button', href: '#/login' }, 'back to sign in'));
  }
}

type Moved = { node: string; offered: string[]; skipped: string[] };
const moved = new Map<string, Promise<Moved>>();

/** Finishes the move once per answer, so a redraw of the page does not ask again. */
export async function moveHomeView(root: HTMLElement, assertion: string) {
  await answerPage(root, 'move your account', 'moving…', () => {
    if (!moved.has(assertion)) moved.set(assertion, post<Moved>('/api/account/move/finish', { assertion }));
    return moved.get(assertion)!;
  }, (r, status) => {
    status.textContent = `done. this account now signs in through ${r.node}.`;
    const list = (names: string[]) => h('ul', null, names.map((n) => h('li', null, n)));
    if (r.offered.length) status.after(h('p', null, `${r.node} can now bring in the projects you administer here:`), list(r.offered));
    if (r.skipped.length) status.after(h('p', { class: 'muted' }, `this node\u2019s admin has cloning off for ${r.node}, so these were not offered:`), list(r.skipped));
    status.after(h('a', { class: 'button primary', href: '#/login' }, `sign in through ${r.node}`));
  });
}
