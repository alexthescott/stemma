// Who can reach this node: only this computer, devices on your tailnet, or anyone on the internet
// (through a tunnel or proxy you run). The same choice as `stemma install --reach`; see
// src/server/reach.rs. Stemma itself always stays on this computer's loopback address; the reach is
// what sits in front of it. Changing it is a change to this computer, so it asks for the passkey.
import { h, windowBox } from './dom.js';
import { get, post } from './api.js';
import { errorText } from './util.js';
const CHOICES = [
    { mode: 'local', title: 'only this computer', text: 'nothing leaves this computer. other computers can still pull from nodes they can reach, but none can reach this one.' },
    { mode: 'tailnet', title: 'my tailnet', text: 'devices signed in to your tailscale network, at home or away. stemma runs “tailscale serve” for you; nothing is open to the internet.' },
    { mode: 'public', title: 'the internet', text: 'anyone with the link and an account, through a tunnel or proxy you run (cloudflare tunnel, caddy). stemma checks the address leads here.' },
];
function tailscaleLine(s) {
    const t = s.tailscale;
    if (!t.installed)
        return 'tailscale is not installed on this computer. install it and sign in first.';
    if (!t.running)
        return 'tailscale is installed but not signed in. open it and sign in first.';
    return `tailscale is on · this computer is ${t.url ?? '(no name: turn on magicdns)'}${t.serving ? ' · already serving stemma' : ''}`;
}
/** Where the node answers now, widest first; "only here" when nowhere else. */
function addressesLine(s) {
    return s.addresses.length
        ? h('p', null, 'other computers reach this node at ', ...s.addresses.flatMap((a, i) => [i ? ', ' : '', h('span', { class: 'ls-path' }, a)]))
        : h('p', { class: 'muted' }, 'no other computer can reach this node.');
}
/** The reach window: the current choice, the three options, and one button to apply. */
export async function reachWindow() {
    const box = h('div');
    const err = h('p', { class: 'error', role: 'alert' });
    const note = h('p', { class: 'muted', role: 'status' });
    let state = await get('/api/reach');
    const draw = () => {
        let picked = state.mode;
        const url = h('input', { type: 'text', inputmode: 'url', id: 'reach-url', placeholder: 'https://node.example.com', value: state.public_url ?? '', autocomplete: 'off' });
        const header = h('input', { type: 'text', id: 'reach-header', placeholder: 'cf-connecting-ip (cloudflare) — optional', autocomplete: 'off' });
        const publicRow = h('div', { class: 'ls-form' }, h('label', { for: 'reach-url' }, 'public address'), url, h('label', { for: 'reach-header' }, 'visitor address header'), header);
        // `hidden` loses to the form's grid layout, so the row is shown and hidden by its style.
        const showPublic = () => { publicRow.style.display = picked === 'public' ? '' : 'none'; };
        const cards = CHOICES.map((c) => {
            const radio = h('input', { type: 'radio', name: 'reach', value: c.mode, checked: c.mode === picked ? true : null,
                onchange: () => { picked = c.mode; for (const el of cards)
                    el.classList.toggle('sel', !!el.querySelector('input:checked')); showPublic(); } });
            return h('label', { class: `ls-card${c.mode === picked ? ' sel' : ''}` }, radio, h('span', null, h('strong', null, c.title), h('br'), h('span', { class: 'muted' }, c.text)));
        });
        const go = h('button', { class: 'button primary', type: 'button', onclick: async () => {
                err.textContent = '';
                note.textContent = picked === 'tailnet' ? 'setting up tailscale serve…' : 'saving…';
                go.disabled = true;
                try {
                    const body = { mode: picked };
                    if (picked === 'public') {
                        body.public_url = url.value.trim();
                        if (header.value.trim())
                            body.client_ip_header = header.value.trim();
                    }
                    state = await post('/api/reach', body);
                    note.textContent = state.reaches === false
                        ? 'saved. the address answers, but not as this node yet: check where your tunnel points.'
                        : state.reaches === null || state.reaches === undefined ? 'saved.' : 'saved · checked: the address leads here.';
                    draw();
                }
                catch (e) {
                    note.textContent = '';
                    err.textContent = errorText(e);
                    go.disabled = false;
                }
            } }, 'use this');
        showPublic();
        box.replaceChildren(windowBox('who can reach this node', [
            h('div', { class: 'ls-cards' }, cards),
            publicRow,
            h('p', { class: 'muted' }, tailscaleLine(state)),
            addressesLine(state),
            h('div', { class: 'ls-row' }, go),
            note, err,
        ], 'reach-win'));
    };
    draw();
    return box;
}
