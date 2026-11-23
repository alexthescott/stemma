// The signed-in user's theme and highlight color. /theme.js applies them before first paint;
// this module re-applies them after a sign-in (no reload) and when they change, and tells
// canvas-drawn parts (the waveform) to repaint with a `stemma-theme` event on window.
import { get, post } from './api.js';
let current = null;
const cssVars = (p) => ({
    '--sig-l': p.light.fill, '--sig-text-l': p.light.text, '--on-sig-l': p.light.on,
    '--sig-d': p.dark.fill, '--sig-text-d': p.dark.text, '--on-sig-d': p.dark.on,
});
export function applyPrefs(prefs) {
    current = prefs;
    const root = document.documentElement;
    if (prefs.theme === 'system')
        root.removeAttribute('data-theme');
    else
        root.setAttribute('data-theme', prefs.theme);
    // CSSOM, not a style attribute: allowed under the page's CSP.
    for (const [k, v] of Object.entries(cssVars(prefs.palette)))
        root.style.setProperty(k, v);
    window.dispatchEvent(new Event('stemma-theme'));
}
export const currentPrefs = () => current;
/** Fetches and applies the user's preferences; returns them (null if they could not be read). */
export async function loadPrefs() {
    try {
        applyPrefs(await get('/api/me/prefs'));
    }
    catch { /* keep what /theme.js applied */ }
    return current;
}
/** Back to nothing chosen (after sign-out), so the next person does not see these. */
export function resetPrefs() {
    current = null;
    window.dispatchEvent(new Event('stemma-theme'));
}
/**
 * A device-independent setting (one of the server's UI_KEYS) as this account chose it, or the
 * fallback when nothing is chosen yet or the value is not one of `allowed`.
 */
export function uiPref(key, fallback, allowed) {
    const v = current?.ui?.[key];
    return v && allowed.includes(v) ? v : fallback;
}
/** Saves one device-independent setting for the account; this page knows it straight away. */
export function saveUiPref(key, value) {
    if (current)
        current = { ...current, ui: { ...(current.ui || {}), [key]: value } };
    unsaved[key] = value;
    void flushUiPrefs();
}
// Choices the node has not heard yet. A failed save is kept and sent again when the node answers.
const unsaved = {};
let flushing = false;
async function flushUiPrefs() {
    if (flushing || !Object.keys(unsaved).length)
        return;
    flushing = true;
    const sending = { ...unsaved };
    try {
        await post('/api/me/prefs', { ui: sending });
        for (const [k, v] of Object.entries(sending))
            if (unsaved[k] === v)
                delete unsaved[k];
    }
    catch { /* still unsaved: tried again on the next change or reconnect */ }
    finally {
        flushing = false;
    }
}
window.addEventListener('stemma:reconnected', () => { void flushUiPrefs(); });
let lastLook = 0;
/**
 * Look at the account's settings again when the page comes back into view, so a change made on
 * another device shows up without a reload.
 */
export function refreshPrefsOnReturn() {
    const again = () => {
        if (document.visibilityState === 'hidden' || Date.now() - lastLook < 5000)
            return;
        lastLook = Date.now();
        void loadPrefs();
    };
    document.addEventListener('visibilitychange', again);
    window.addEventListener('focus', again);
}
/** Saves `{accent?, theme?, ui?}`; applies and returns the result. Throws ApiError if refused. */
export async function savePrefs(change) {
    const prefs = await post('/api/me/prefs', change);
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
