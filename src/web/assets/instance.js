// Which kind of page this is, asked once at start (`/api/instance`, see src/server/locality.rs):
//  host   - a node, opened on the node's own computer: its admin can manage that computer's folders
//  client - this computer's own sync-only server, in front of a node: its folders always
//  remote - a node opened from another device (a phone, the tailnet address): no folder sync here
import { get } from './api.js';
// Answered by every server this page ships with, so a failure means the node is unreachable (a
// phone's service worker answered): the folders, which live on the node's computer, are out too.
const UNKNOWN = { kind: 'remote', store: true, local_folders: false };
let current = null;
export async function loadInstance() {
    if (!current)
        current = await get('/api/instance').catch(() => UNKNOWN);
    return current;
}
/** Valid after `loadInstance` (the app awaits it before any page renders). */
export function instance() {
    return current ?? UNKNOWN;
}
/** This page can show and change the folders on the computer it runs on. */
export function localFolders() {
    return instance().local_folders;
}
