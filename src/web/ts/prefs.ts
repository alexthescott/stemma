// The signed-in user's theme and highlight color. /theme.js applies them before first paint;
// this module re-applies them after a sign-in (no reload) and when they change, and tells
// canvas-drawn parts (the waveform) to repaint with a `stemma-theme` event on window.
import { get, post } from './api.js';

interface PaletteSide { fill: string; text: string; on: string }
export interface PalettePreset { id: string; name: string; palette: { light: PaletteSide; dark: PaletteSide } }
export interface Prefs { theme: string; accent?: string; palette: { light: PaletteSide; dark: PaletteSide }; presets: PalettePreset[] }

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

/** Fetches and applies the user's preferences; returns them (null if they could not be read). */
export async function loadPrefs() {
  try { applyPrefs(await get<Prefs>('/api/me/prefs')); } catch { /* keep what /theme.js applied */ }
  return current;
}

/** Saves `{accent?, theme?}`; applies and returns the result. Throws ApiError if refused. */
export async function savePrefs(change: { accent?: string; theme?: string }) {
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
