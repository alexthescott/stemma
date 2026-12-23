// The server validates every value (repo/prefs.rs) and computes text shades for custom colors.
import { machineAdmin } from './instance.js';
import { h, clear, windowBox, ditherBand, tabStrip, hold } from './dom.js';
import { storageView } from './storage.js';
import { get, post } from './api.js';
import { moveHomeDialog, passwordDialog, nameDialog, passkeysDialog, devicesDialog } from './accounts.js';
import { loadPrefs, savePrefs, currentPrefs } from './prefs.js';
import { avatarEditor } from './avatar.js';
import type { Role, ServerStatus, UpdateCheck } from './model.js';
import type { Prefs } from './prefs.js';
import { errorText } from './util.js';

const THEMES = [['light', 'light'], ['dark', 'dark'], ['system', 'follow system']];

const sections = (current: 'look' | 'storage') => tabStrip('settings', [
  { href: '#/settings', label: 'look & account', current: current === 'look' },
  { href: '#/settings/storage', label: 'storage', current: current === 'storage' },
]);

export async function settingsView(root: HTMLElement, user: string, role: Role = 'member', section = '') {
  if (section === 'storage') {
    const body = h('div', { class: 'hub-body' });
    clear(root);
    root.append(
      h('div', { class: 'page-head' }, h('h1', null, 'settings'),
        h('span', { class: 'muted' }, machineAdmin(role) ? 'this node’s drive, its preview cache and every project on it' : 'the projects you can open')),
      sections('storage'), body);
    await storageView(body, role);
    return;
  }
  const prefs = (await loadPrefs()) || currentPrefs();
  if (!prefs) throw new Error('could not load your settings.');
  clear(root);

  const msg = h('p', { class: 'settings-msg', role: 'status', 'aria-live': 'polite' });
  const say = (text: string, isError: boolean) => { msg.textContent = text; msg.classList.toggle('error', isError); };
  const save = async (change: { accent?: string; theme?: string }, said: string) => {
    say('', false);
    try { paint(await savePrefs(change)); say(`saved \u00b7 ${said}`, false); } catch (err) {
      say(errorText(err, 'could not save. is the server running?'), true);
    }
  };

  const picks = prefs.presets.map((p) => {
    const light = h('span');
    light.style.background = p.palette.light.fill;
    const dot = h('span');
    dot.style.backgroundColor = p.palette.dark.fill;
    const btn = h('button', {
      type: 'button', class: 'accent-pick', 'aria-pressed': 'false',
      onclick: () => save({ accent: p.id }, `highlight: ${p.name}`),
    },
      h('span', { class: 'accent-chip', 'aria-hidden': 'true' }, light, h('span', { class: 'dark-half' }, dot)),
      h('span', { class: 'accent-name' }, p.name),
      h('span', { class: 'muted' }, p.palette.light.fill));
    return { id: p.id, btn };
  });

  const hex = h('input', { type: 'text', id: 'custom-accent', placeholder: '#3fd0c9', spellcheck: 'false', autocomplete: 'off', maxlength: '7' });
  const wheel = h('input', { type: 'color', value: '#3fd0c9', 'aria-label': 'Pick a custom color', oninput: () => { hex.value = wheel.value; } });
  hex.addEventListener('input', () => { if (/^#[0-9a-f]{6}$/i.test(hex.value)) wheel.value = hex.value.toLowerCase(); });
  const custom = h('form', { class: 'custom-accent', onsubmit: (e) => {
    e.preventDefault();
    const v = hex.value.trim();
    save({ accent: v.startsWith('#') ? v : `#${v}` }, `highlight: ${v}`);
  } },
    h('label', { for: 'custom-accent' }, '> custom color', hex),
    wheel,
    h('button', { type: 'submit', class: 'button' }, 'use this color'),
    h('button', { type: 'button', class: 'button small', onclick: () => save({ accent: 'signal' }, 'highlight: signal') }, 'reset to signal'));

  const highlight = windowBox('highlight color', [
    h('p', { class: 'tagline' }, 'the one color in the interface: primary buttons, the played part of a waveform, the current version, change marks. everything else stays ink on paper.'),
    h('div', { class: 'accent-grid', role: 'group', 'aria-label': 'Highlight presets' }, picks.map((p) => p.btn)),
    custom,
    h('p', { class: 'muted' }, 'small text uses a darker or lighter shade of your color so it stays readable (4.5:1) in both themes. a color too close to either background is refused, with a note.'),
  ]);

  const themeBtns = THEMES.map(([id, label]) => ({
    id,
    btn: h('button', { type: 'button', class: 'button', 'aria-pressed': 'false', onclick: () => save({ theme: id }, `theme: ${label}`) }, label),
  }));
  const theme = windowBox('theme', [
    h('div', { class: 'theme-picks', role: 'group', 'aria-label': 'Theme' }, themeBtns.map((t) => t.btn)),
    h('p', { class: 'muted' }, 'the ◐ button in the top bar switches between light and dark at any time.'),
  ]);

  const account = windowBox('account', [
    avatarEditor(user),
    h('p', { class: 'tagline' }, `signed in as ${user}.`),
    h('div', { class: 'theme-picks' },
      h('button', { type: 'button', class: 'button', onclick: () => nameDialog(user) }, 'change name'),
      h('button', { type: 'button', class: 'button', onclick: () => passwordDialog() }, 'change password'),
      h('button', { type: 'button', class: 'button', title: 'sign in with touch id, face id or your phone', onclick: () => passkeysDialog() }, 'passkeys'),
      h('button', { type: 'button', class: 'button', title: 'computers signed in with the stemma command', onclick: () => devicesDialog() }, 'devices'),
      role === 'admin' ? '' : h('button', { type: 'button', class: 'button', title: 'make a node of your own the place you sign in', onclick: () => moveHomeDialog() }, 'move to my node')),
  ]);

  const about = await aboutBox(role);

  root.append(
    h('div', { class: 'page-head' }, h('h1', null, 'settings'),
      h('span', { class: 'muted' }, `${user} · saved on this node · applies to every page`)),
    sections('look'),
    h('div', { class: 'settings-layout' },
      h('div', null, highlight, msg, theme, account, about),
      h('div', { 'aria-label': 'Preview', role: 'region' }, previewPane('light'), previewPane('dark'))));

  function paint(p: Prefs) {
    for (const { id, btn } of picks) btn.setAttribute('aria-pressed', String(p.accent === id));
    for (const { id, btn } of themeBtns) btn.setAttribute('aria-pressed', String(p.theme === id));
    if (p.accent!.startsWith('#')) { hex.value = p.accent!; wheel.value = p.accent!; }
  }
  paint(prefs);
}

// A small, inert sample of the interface pinned to one theme, so both read side by side.
function previewPane(theme: string) {
  const bars = Array.from({ length: 56 }, (_, i) => {
    const bar = h('span', { class: i < 21 ? 'played' : '' });
    const level = 0.3 + 0.4 * Math.abs(Math.sin(i * 0.9)) + 0.3 * Math.abs(Math.cos(i * 0.31));
    bar.style.height = `${Math.round(level * 90)}%`;
    return bar;
  });
  return h('section', { class: `preview-pane force-${theme}` },
    h('span', { class: 'pane-title' }, `┤ preview · ${theme} ├`),
    h('div', { class: 'stack', inert: true },
      h('div', { class: 'row wrap' },
        h('button', { type: 'button', class: 'button primary' }, 'save version'),
        h('button', { type: 'button', class: 'button' }, 'fork')),
      h('div', { class: 'mini-wave', 'aria-hidden': 'true' }, bars),
      h('div', { class: 'row wrap' },
        h('span', { class: 'badge line' }, 'main'), h('span', { class: 'badge' }, 'faster'),
        h('span', null, h('span', { class: 'sig-text' }, '~'), ' vox_lead.wav  ', h('span', { class: 'sig-text' }, '+'), ' keys.flac')),
      h('p', { class: 'ascii-bar' }, 'ingest [', h('span', { class: 'sig-text' }, '██████▓▒░'), '░░░░] 52%'),
      ditherBand(25)));
}

// Nothing is checked until the button is pressed, and nothing is downloaded or installed: the
// answer links to the release page.
/** What a newer release brings and which file fits this computer. Stemma downloads nothing: the
 *  links are github.com addresses the browser opens. The notes are shown as plain text. */
function newerRelease(r: UpdateCheck): Array<HTMLElement | string> {
  const link = (href: string, text: string) => /^https:\/\/github\.com\//.test(href)
    ? h('a', { href, target: '_blank', rel: 'noopener noreferrer' }, text) : null;
  const kids: Array<HTMLElement | string> = [h('span', null, `stemma ${r.latest} is out (this is ${r.current}). `)];
  const page = link(r.page, 'release page');
  if (page) kids.push(page);
  if (r.notes) kids.push(h('pre', { class: 'release-notes' }, r.notes));
  const file = r.download && link(r.download.url, `download ${r.download.name}`);
  if (file) kids.push(h('p', null, 'for this computer: ', file, '. install it, then open stemma again.'));
  return kids;
}

async function aboutBox(role: Role) {
  const status = await get<ServerStatus>('/api/status').catch(() => null);
  const result = h('p', { class: 'muted', role: 'status', 'aria-live': 'polite' });
  const version = status?.version ?? '';
  const kids: Array<HTMLElement> = [h('p', null, `stemma ${version}`.trim())];
  // AGPL-3.0 §13: a network service offers its users the source of the version they are using.
  const source = status?.source ?? '';
  if (/^https:\/\/github\.com\//.test(source)) {
    const tag = version ? `v${version}` : 'main';
    kids.push(h('p', { class: 'muted' }, 'free software under the ',
      h('a', { href: `${source}/blob/${tag}/LICENSE`, target: '_blank', rel: 'noopener noreferrer' }, 'GNU AGPL 3.0'),
      '. ', h('a', { href: `${source}/tree/${tag}`, target: '_blank', rel: 'noopener noreferrer' }, 'the source code'),
      ' of this exact version is yours to read, change and share.'));
  }
  if (role === 'admin') {
    const btn = h('button', { type: 'button', class: 'button' }, 'check for updates');
    btn.addEventListener('click', async () => {
      const release = hold(btn);
      result.textContent = 'asking github…';
      try {
        const r = await post<UpdateCheck>('/api/update-check');
        result.replaceChildren(...(r.newer ? newerRelease(r) : [`you have the newest release (${r.current}).`]));
      } catch (err) {
        result.textContent = errorText(err, 'could not reach the release list.');
      } finally { release(); }
    });
    kids.push(h('p', { class: 'tagline' }, 'stemma never looks for updates by itself. this asks github.com once, now, and sends nothing about you or this node.'), btn);
  }
  kids.push(result);
  return windowBox('about', kids);
}
