import { get } from './api.js';
const UNKNOWN = { kind: 'remote', store: true, local_folders: false };
let current = null;
export async function loadInstance() {
    if (!current) {
        try {
            current = await get('/api/instance');
        }
        catch {
            return UNKNOWN;
        }
    }
    return current;
}
window.addEventListener('stemma:reconnected', () => { if (!current)
    void loadInstance(); });
export function instance() {
    return current ?? UNKNOWN;
}
export function machineAdmin(role) {
    return role === 'admin' && instance().kind === 'host';
}
export function localFolders() {
    return instance().local_folders;
}
