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
    for (const [k, v] of Object.entries(cssVars(prefs.palette)))
        root.style.setProperty(k, v);
    window.dispatchEvent(new Event('stemma-theme'));
}
export const currentPrefs = () => current;
export async function loadPrefs() {
    try {
        applyPrefs(await get('/api/me/prefs'));
    }
    catch { }
    return current;
}
export function resetPrefs() {
    current = null;
    window.dispatchEvent(new Event('stemma-theme'));
}
export function uiPref(key, fallback, allowed) {
    const v = current?.ui?.[key];
    return v && allowed.includes(v) ? v : fallback;
}
export function saveUiPref(key, value) {
    if (current)
        current = { ...current, ui: { ...(current.ui || {}), [key]: value } };
    unsaved[key] = value;
    void flushUiPrefs();
}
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
    catch { }
    finally {
        flushing = false;
    }
}
window.addEventListener('stemma:reconnected', () => { void flushUiPrefs(); });
let lastLook = 0;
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
export async function savePrefs(change) {
    const prefs = await post('/api/me/prefs', change);
    applyPrefs(prefs);
    return prefs;
}
export function isDark() {
    const forced = document.documentElement.getAttribute('data-theme');
    return forced ? forced === 'dark' : window.matchMedia('(prefers-color-scheme: dark)').matches;
}
export const toggleTheme = () => savePrefs({ theme: isDark() ? 'light' : 'dark' });
window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    window.dispatchEvent(new Event('stemma-theme'));
});
