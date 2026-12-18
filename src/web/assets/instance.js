// `kind`: host = a node on its own computer; client = this computer's sync-only server in front of a
// node; remote = a node opened from another device (no folder sync there).
import { get } from './api.js';
// Answered by every server this page ships with, so a failure means the node is unreachable (a
// phone's service worker answered): the folders, which live on the node's computer, are out too.
const UNKNOWN = { kind: 'remote', store: true, local_folders: false };
let current = null;
/** Only an answer is kept: a failure (a restart, a dropped connection) is asked again next time,
 *  or it would hide the admin's pages and the folders until a reload. */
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
// The app re-renders on reconnecting; ask again first if the last try failed.
window.addEventListener('stemma:reconnected', () => { if (!current)
    void loadInstance(); });
/** Valid after `loadInstance` (the app awaits it before any page renders). */
export function instance() {
    return current ?? UNKNOWN;
}
/** Only an admin at the node's own computer may change its accounts, trusted nodes, storage and
  *  transfers (they need a passkey made for `localhost`); elsewhere an admin only reads them. */
export function machineAdmin(role) {
    return role === 'admin' && instance().kind === 'host';
}
export function localFolders() {
    return instance().local_folders;
}
