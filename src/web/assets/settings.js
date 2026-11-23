// Settings: the highlight color and theme, per user (this node). Changes save and apply at once;
// there is no separate save step. The server validates every value (see repo/prefs.rs) and
// computes readable text shades for custom colors, so this page only shows and sends choices.
import { machineAdmin } from './instance.js';
import { h, clear, windowBox, ditherBand, tabStrip } from './dom.js';
import { storageView } from './storage.js';
import { ApiError, get, post } from './api.js';
import { passwordDialog, nameDialog, passkeysDialog, devicesDialog } from './accounts.js';
import { loadPrefs, savePrefs, currentPrefs } from './prefs.js';
import { avatarEditor } from './avatar.js';
const THEMES = [['light', 'light'], ['dark', 'dark'], ['system', 'follow system']];
const sections = (current) => tabStrip('Settings', [
    { href: '#/settings', label: 'look & account', current: current === 'look' },
    { href: '#/settings/storage', label: 'storage', current: current === 'storage' },
]);
export async function settingsView(root, user, role = 'member', section = '') {
    if (section === 'storage') {
        const body = h('div', { class: 'hub-body' });
        clear(root);
        root.append(h('div', { class: 'page-head' }, h('h1', null, 'settings'), h('span', { class: 'muted' }, machineAdmin(role) ? 'this node’s drive, its preview cache and every project on it' : 'the projects you can open')), sections('storage'), body);
        await storageView(body, role);
        return;
    }
    const prefs = (await loadPrefs()) || currentPrefs();
    if (!prefs)
        throw new Error('Could not load your settings.');
    clear(root);
    // One message line under the choices: what was saved, or why it was refused. Hidden when empty.
    const msg = h('p', { class: 'settings-msg', role: 'status', 'aria-live': 'polite' });
    const say = (text, isError) => { msg.textContent = text; msg.classList.toggle('error', isError); };
    const save = async (change, said) => {
        say('', false);
        try {
            paint(await savePrefs(change));
            say(`saved \u00b7 ${said}`, false);
        }
        catch (err) {
            say(err instanceof ApiError ? err.message : 'could not save. is the server running?', true);
        }
    };
    // ---- highlight ----
    const picks = prefs.presets.map((p) => {
        const light = h('span');
        light.style.background = p.palette.light.fill;
        const dot = h('span');
        dot.style.backgroundColor = p.palette.dark.fill;
        const btn = h('button', {
            type: 'button', class: 'accent-pick', 'aria-pressed': 'false',
            onclick: () => save({ accent: p.id }, `highlight: ${p.name}`),
        }, h('span', { class: 'accent-chip', 'aria-hidden': 'true' }, light, h('span', { class: 'dark-half' }, dot)), h('span', { class: 'accent-name' }, p.name), h('span', { class: 'muted' }, p.palette.light.fill));
        return { id: p.id, btn };
    });
    const hex = h('input', { type: 'text', id: 'custom-accent', placeholder: '#3fd0c9', spellcheck: 'false', autocomplete: 'off', maxlength: '7' });
    const wheel = h('input', { type: 'color', value: '#3fd0c9', 'aria-label': 'Pick a custom color', oninput: () => { hex.value = wheel.value; } });
    hex.addEventListener('input', () => { if (/^#[0-9a-f]{6}$/i.test(hex.value))
        wheel.value = hex.value.toLowerCase(); });
    const custom = h('form', { class: 'custom-accent', onsubmit: (e) => {
            e.preventDefault();
            const v = hex.value.trim();
            save({ accent: v.startsWith('#') ? v : `#${v}` }, `highlight: ${v}`);
        } }, h('label', { for: 'custom-accent' }, '> custom color', hex), wheel, h('button', { type: 'submit', class: 'button' }, 'use this color'), h('button', { type: 'button', class: 'button small', onclick: () => save({ accent: 'signal' }, 'highlight: signal') }, 'reset to signal'));
    const highlight = windowBox('highlight color', [
        h('p', { class: 'tagline' }, 'The one color in the interface: primary buttons, the played part of a waveform, the current version, change marks. Everything else stays ink on paper.'),
        h('div', { class: 'accent-grid', role: 'group', 'aria-label': 'Highlight presets' }, picks.map((p) => p.btn)),
        custom,
        h('p', { class: 'muted' }, 'small text uses a darker or lighter shade of your color so it stays readable (4.5:1) in both themes. a color too close to either background is refused, with a note.'),
    ]);
    // ---- theme ----
    const themeBtns = THEMES.map(([id, label]) => ({
        id,
        btn: h('button', { type: 'button', class: 'button', 'aria-pressed': 'false', onclick: () => save({ theme: id }, `theme: ${label}`) }, label),
    }));
    const theme = windowBox('theme', [
        h('div', { class: 'theme-picks', role: 'group', 'aria-label': 'Theme' }, themeBtns.map((t) => t.btn)),
        h('p', { class: 'muted' }, 'the ◐ button in the top bar switches between light and dark at any time.'),
    ]);
    // ---- account (moved here from the top bar) ----
    const account = windowBox('account', [
        avatarEditor(user),
        h('p', { class: 'tagline' }, `Signed in as ${user}.`),
        h('div', { class: 'theme-picks' }, h('button', { type: 'button', class: 'button', onclick: () => nameDialog(user) }, 'change name'), h('button', { type: 'button', class: 'button', onclick: () => passwordDialog() }, 'change password'), h('button', { type: 'button', class: 'button', title: 'Sign in with Touch ID, Face ID or your phone', onclick: () => passkeysDialog() }, 'passkeys'), h('button', { type: 'button', class: 'button', title: 'Computers signed in with the stemma command', onclick: () => devicesDialog() }, 'devices')),
    ]);
    const about = await aboutBox(role);
    root.append(h('div', { class: 'page-head' }, h('h1', null, 'settings'), h('span', { class: 'muted' }, `${user} · saved on this node · applies to every page`)), sections('look'), h('div', { class: 'settings-layout' }, h('div', null, highlight, msg, theme, account, about), h('div', { 'aria-label': 'Preview', role: 'region' }, previewPane('light'), previewPane('dark'))));
    function paint(p) {
        for (const { id, btn } of picks)
            btn.setAttribute('aria-pressed', String(p.accent === id));
        for (const { id, btn } of themeBtns)
            btn.setAttribute('aria-pressed', String(p.theme === id));
        if (p.accent.startsWith('#')) {
            hex.value = p.accent;
            wheel.value = p.accent;
        }
    }
    paint(prefs);
}
// A small, inert sample of the interface pinned to one theme, so both read side by side.
function previewPane(theme) {
    const bars = Array.from({ length: 56 }, (_, i) => {
        const bar = h('span', { class: i < 21 ? 'played' : '' });
        const level = 0.3 + 0.4 * Math.abs(Math.sin(i * 0.9)) + 0.3 * Math.abs(Math.cos(i * 0.31));
        bar.style.height = `${Math.round(level * 90)}%`;
        return bar;
    });
    return h('section', { class: `preview-pane force-${theme}` }, h('span', { class: 'pane-title' }, `┤ preview · ${theme} ├`), h('div', { class: 'stack', inert: true }, h('div', { class: 'row wrap' }, h('button', { type: 'button', class: 'button primary' }, 'save version'), h('button', { type: 'button', class: 'button' }, 'fork')), h('div', { class: 'mini-wave', 'aria-hidden': 'true' }, bars), h('div', { class: 'row wrap' }, h('span', { class: 'badge line' }, 'main'), h('span', { class: 'badge' }, 'faster'), h('span', null, h('span', { class: 'sig-text' }, '~'), ' vox_lead.wav  ', h('span', { class: 'sig-text' }, '+'), ' keys.flac')), h('p', { class: 'ascii-bar' }, 'ingest [', h('span', { class: 'sig-text' }, '██████▓▒░'), '░░░░] 52%'), ditherBand(25)));
}
// Which version this node runs, and (for an admin, when asked) whether a newer release exists.
// Nothing is checked until the button is pressed, and nothing is downloaded or installed: the
// answer links to the release page.
async function aboutBox(role) {
    const status = await get('/api/status').catch(() => null);
    const result = h('p', { class: 'muted', role: 'status', 'aria-live': 'polite' });
    const kids = [h('p', null, `stemma ${status?.version ?? ''}`.trim())];
    if (role === 'admin') {
        const btn = h('button', { type: 'button', class: 'button' }, 'check for updates');
        btn.addEventListener('click', async () => {
            btn.disabled = true;
            result.textContent = 'asking github…';
            try {
                const r = await post('/api/update-check');
                result.replaceChildren(r.newer
                    ? h('span', null, `${r.latest} is out. `, r.page ? h('a', { href: r.page, target: '_blank', rel: 'noopener noreferrer' }, 'release notes') : '')
                    : `you have the newest release (${r.current}).`);
            }
            catch (err) {
                result.textContent = err instanceof ApiError ? err.message : 'could not reach the release list.';
            }
            finally {
                btn.disabled = false;
            }
        });
        kids.push(h('p', { class: 'tagline' }, 'Stemma never looks for updates by itself. This asks github.com once, now, and sends nothing about you or this node.'), btn);
    }
    kids.push(result);
    return windowBox('about', kids);
}
