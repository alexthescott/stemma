"use strict";
// The page a share link opens (`/s/<token>`): a password, then the shared files to play. It is not
// the app: it asks the node for nothing but this link, and keeps no sign-in.
// A chat app can cut or mangle a link; a stray `%` makes decodeURIComponent throw and left a blank page.
const token = (() => { const raw = location.pathname.split('/')[2] || ''; try {
    return decodeURIComponent(raw);
}
catch {
    return raw;
} })();
const root = document.getElementById('share');
const api = (rest) => `/s/${encodeURIComponent(token)}/${rest}`;
function el(tag, attrs = {}, ...kids) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) {
        if (v === true)
            e.setAttribute(k, '');
        else if (v !== false)
            e.setAttribute(k, String(v));
    }
    e.append(...kids);
    return e;
}
function gate(note = '') {
    const pw = el('input', { type: 'password', autocomplete: 'current-password', 'aria-label': 'Password', placeholder: 'password' });
    const msg = el('p', { class: 'error', role: 'alert' }, note);
    const form = el('form', { class: 'stack' }, el('h1', {}, 'a shared track'), el('p', { class: 'muted' }, 'enter the password you were given.'), pw, el('button', { type: 'submit', class: 'button primary' }, 'open'), msg);
    form.addEventListener('submit', async (e) => {
        e.preventDefault();
        const res = await fetch(api('unlock'), { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: pw.value }) }).catch(() => null);
        if (!res) {
            msg.textContent = 'the node can’t be reached.';
            return;
        }
        if (res.status === 429) {
            msg.textContent = 'too many tries. wait a little and try again.';
            return;
        }
        if (res.status >= 500) {
            msg.textContent = 'the node had a problem. try again in a moment.';
            return;
        }
        if (!res.ok) {
            msg.textContent = 'that link or password is not valid.';
            return;
        }
        const body = await res.json().catch(() => null);
        if (!body?.unlock) {
            msg.textContent = 'the node’s answer was not understood.';
            return;
        }
        await show(body.unlock);
    });
    root.replaceChildren(form);
    pw.focus();
}
async function show(u) {
    const res = await fetch(`${api('info')}?u=${encodeURIComponent(u)}`).catch(() => null);
    if (!res) {
        gate('the node can’t be reached.');
        return;
    }
    if (res.status >= 500) {
        gate('the node had a problem. try again in a moment.');
        return;
    }
    if (!res.ok) {
        gate('that link has ended or the password was refused.');
        return;
    }
    const info = await res.json().catch(() => null);
    if (!info) {
        gate('the node’s answer was not understood.');
        return;
    }
    const url = (path, extra = '') => `${api('file')}?u=${encodeURIComponent(u)}&path=${encodeURIComponent(path)}${extra}`;
    const items = info.files.map((f) => {
        const name = f.path.split('/').pop();
        const media = f.kind === 'audio' ? el('audio', { controls: true, preload: 'metadata', src: url(f.path) })
            : f.kind === 'image' ? el('img', { src: url(f.path), alt: name, class: 'share-image' }) : null;
        const dl = info.allow_download ? el('a', { class: 'button small', href: url(f.path, '&download=1') }, 'download') : null;
        // The unlock lasts an hour: a player that stops working sends the visitor back to the password.
        media?.addEventListener('error', () => {
            void fetch(`${api('info')}?u=${encodeURIComponent(u)}`).then((r) => { if (r.status === 401)
                gate('this page timed out or the link has ended. enter the password again.'); }, () => { });
        }, { once: true });
        return el('li', { class: 'share-item' }, el('strong', {}, name), media ?? el('span', { class: 'muted' }, ' (no preview)'), dl ?? '');
    });
    root.replaceChildren(el('h1', {}, 'shared with you'), el('ul', { class: 'share-list' }, ...items), el('p', { class: 'muted' }, `this link works until ${new Date(info.expires_at * 1000).toLocaleDateString()}.`));
}
gate();
