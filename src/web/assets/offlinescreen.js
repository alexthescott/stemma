import { h } from './dom.js';
import { onConn, retryNow } from './conn.js';
import { mouseStudy } from './mousestudy.js';
// Fullscreen while the node can't be reached (docs/hosting.md, "Phones and installed apps: offline
// use"). Not for a missing drive: the node answers then, and the banner says what to do.
let el = null;
/** `wanted` says whether this page has a node to miss (a sync-only server with none signed in doesn't). */
export function startOfflineScreen(wanted) {
    if (el)
        return;
    const when = h('span', { class: 'offline-when' });
    const retry = h('button', { type: 'button', class: 'button small offline-retry', onclick: retryNow }, 'retry now');
    const browse = h('button', { type: 'button', class: 'button small offline-browse', onclick: () => { dismissed = true; show(false); } }, 'browse what\u2019s kept');
    const canvas = h('canvas', { class: 'offline-sketch', 'aria-hidden': 'true' });
    el = h('div', { class: 'offline-screen', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'offline-title', hidden: true }, canvas, h('div', { class: 'offline-card' }, h('h1', { id: 'offline-title', class: 'offline-title' }, 'the node is unreachable'), h('p', null, 'listings and previews already seen here are kept; changes wait until it answers. ', when), h('div', { class: 'offline-actions' }, retry, browse), h('p', { class: 'offline-credit' }, 'mouse study 02')));
    el.addEventListener('keydown', (e) => { if (e.key === 'Escape')
        browse.click(); });
    document.body.append(el);
    let dismissed = false;
    let stop = null;
    let tick;
    const show = (on) => {
        if (on === !el.hidden)
            return;
        el.hidden = !on;
        document.documentElement.classList.toggle('offline-open', on);
        stop?.();
        stop = on ? mouseStudy(canvas) : null;
        if (on)
            retry.focus({ preventScroll: true });
    };
    const draw = (s) => {
        window.clearInterval(tick);
        if (!s.offline)
            dismissed = false;
        show(s.offline && !s.drive && !dismissed && wanted());
        if (el.hidden)
            return;
        retry.disabled = s.probing;
        const say = () => {
            if (s.probing) {
                when.textContent = 'trying now\u2026';
                return;
            }
            when.textContent = `trying again in ${Math.max(0, Math.ceil((s.nextAt - Date.now()) / 1000))}s.`;
        };
        say();
        if (!s.probing)
            tick = window.setInterval(say, 500);
    };
    onConn(draw);
}
