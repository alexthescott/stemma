// Which kind of page this is, asked once at start (`/api/instance`, see src/server/locality.rs):
//  host   - a node, opened on the node's own computer: its admin can manage that computer's folders
//  client - this computer's own sync-only server, in front of a node: its folders always
//  remote - a node opened from another device (a phone, the tailnet address): no folder sync here
import { get } from './api.js';
import type { Instance, Role } from './model.js';

// Answered by every server this page ships with, so a failure means the node is unreachable (a
// phone's service worker answered): the folders, which live on the node's computer, are out too.
const UNKNOWN: Instance = { kind: 'remote', store: true, local_folders: false };
let current: Instance | null = null;

export async function loadInstance(): Promise<Instance> {
  if (!current) current = await get<Instance>('/api/instance').catch(() => UNKNOWN);
  return current;
}

/** Valid after `loadInstance` (the app awaits it before any page renders). */
export function instance(): Instance {
  return current ?? UNKNOWN;
}

/** An admin at the node's own computer: the only place the node's accounts, trusted nodes, storage
 * and transfers can be changed (they need a passkey made for `localhost`). An admin who opens the
 * node from another device, or through a tunnel, is an admin there for reading, not for these. */
export function machineAdmin(role: Role | string | null | undefined): boolean {
  return role === 'admin' && instance().kind === 'host';
}

/** This page can show and change the folders on the computer it runs on. */
export function localFolders(): boolean {
  return instance().local_folders;
}
