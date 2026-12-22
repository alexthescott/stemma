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
export function rememberName(name) {
    const next = [name, ...knownNames().filter((n) => n !== name)].slice(0, MAX);
    try {
        localStorage.setItem(KEY, JSON.stringify(next));
    }
    catch { }
    return next;
}
