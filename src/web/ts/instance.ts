// `kind`: host = a node on its own computer; client = this computer's sync-only server in front of a
// node; remote = a node opened from another device (no folder sync there).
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

/** Only an admin at the node's own computer may change its accounts, trusted nodes, storage and
  *  transfers (they need a passkey made for `localhost`); elsewhere an admin only reads them. */
export function machineAdmin(role: Role | string | null | undefined): boolean {
  return role === 'admin' && instance().kind === 'host';
}

export function localFolders(): boolean {
  return instance().local_folders;
}
