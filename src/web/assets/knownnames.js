// The names that have signed in on this browser, so switching between your own accounts is one tap
// on the login page. Names only: no password, token or anything that opens an account.
const KEY = 'stemma-known-names';
const MAX = 4;
export function knownNames() {
    try {
        const v = JSON.parse(localStorage.getItem(KEY) || '[]');
        return Array.isArray(v) ? v.filter((n) => typeof n === 'string').slice(0, MAX) : [];
    }
    catch {
        return [];
    }
}
/** Most recent first, no repeats, at most four. */
export function rememberName(name) {
    const next = [name, ...knownNames().filter((n) => n !== name)].slice(0, MAX);
    try {
        localStorage.setItem(KEY, JSON.stringify(next));
    }
    catch { /* private window: forgets */ }
    return next;
}
