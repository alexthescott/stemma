// /theme.js applies these before first paint; this re-applies them after sign-in and on change,
// and fires `stemma-theme` on window so canvas-drawn parts repaint.
import { get, post } from './api.js';

interface PaletteSide { fill: string; text: string; on: string }
export interface PalettePreset { id: string; name: string; palette: { light: PaletteSide; dark: PaletteSide } }
export interface Prefs { theme: string; accent?: string; palette: { light: PaletteSide; dark: PaletteSide }; presets: PalettePreset[]; ui?: Record<string, string> }

let current: Prefs | null = null;

const cssVars = (p: Prefs['palette']) => ({
  '--sig-l': p.light.fill, '--sig-text-l': p.light.text, '--on-sig-l': p.light.on,
  '--sig-d': p.dark.fill, '--sig-text-d': p.dark.text, '--on-sig-d': p.dark.on,
});

export function applyPrefs(prefs: Prefs) {
  current = prefs;
  const root = document.documentElement;
  if (prefs.theme === 'system') root.removeAttribute('data-theme');
  else root.setAttribute('data-theme', prefs.theme);
  // CSSOM, not a style attribute: allowed under the page's CSP.
  for (const [k, v] of Object.entries(cssVars(prefs.palette))) root.style.setProperty(k, v);
  window.dispatchEvent(new Event('stemma-theme'));
}

export const currentPrefs = () => current;

/** null if they could not be read. */
export async function loadPrefs() {
  try { applyPrefs(await get<Prefs>('/api/me/prefs')); } catch { /* keep what /theme.js applied */ }
  return current;
}

export function resetPrefs() {
  current = null;
  window.dispatchEvent(new Event('stemma-theme'));
}

/** One of the server's UI_KEYS; `fallback` when unset or not one of `allowed`. */
export function uiPref<T extends string>(key: string, fallback: T, allowed: readonly T[]): T {
  const v = current?.ui?.[key] as T | undefined;
  return v && allowed.includes(v) ? v : fallback;
}

/** This page knows the new value straight away. */
export function saveUiPref(key: string, value: string) {
  if (current) current = { ...current, ui: { ...(current.ui || {}), [key]: value } };
  unsaved[key] = value;
  void flushUiPrefs();
}

// Choices the node has not heard yet. A failed save is kept and sent again when the node answers.
const unsaved: Record<string, string> = {};
let flushing = false;
async function flushUiPrefs() {
  if (flushing || !Object.keys(unsaved).length) return;
  flushing = true;
  const sending = { ...unsaved };
  try {
    await post('/api/me/prefs', { ui: sending });
    for (const [k, v] of Object.entries(sending)) if (unsaved[k] === v) delete unsaved[k];
  } catch { /* still unsaved: tried again on the next change or reconnect */ } finally { flushing = false; }
}
window.addEventListener('stemma:reconnected', () => { void flushUiPrefs(); });

let lastLook = 0;
/** On return to the page, so a change made on another device shows without a reload. */
export function refreshPrefsOnReturn() {
  const again = () => {
    if (document.visibilityState === 'hidden' || Date.now() - lastLook < 5000) return;
    lastLook = Date.now();
    void loadPrefs();
  };
  document.addEventListener('visibilitychange', again);
  window.addEventListener('focus', again);
}

/** Throws ApiError if refused. */
export async function savePrefs(change: { accent?: string; theme?: string; ui?: Record<string, string> }) {
  const prefs = await post<Prefs>('/api/me/prefs', change);
  applyPrefs(prefs);
  return prefs;
}

export function isDark() {
  const forced = document.documentElement.getAttribute('data-theme');
  return forced ? forced === 'dark' : window.matchMedia('(prefers-color-scheme: dark)').matches;
}

/** The top bar's quick switch: flips between light and dark (leaving "follow system"). */
export const toggleTheme = () => savePrefs({ theme: isDark() ? 'light' : 'dark' });

// Following the system: repaint canvases when the OS switches.
window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
  window.dispatchEvent(new Event('stemma-theme'));
});
