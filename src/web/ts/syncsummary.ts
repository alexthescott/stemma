// What the project list says, in one line, about the folders on this computer that follow
// projects: all matching, or how many want a look. Pure (no page, no network) so it can be tested.
import type { FolderSummary } from './model.js';

export interface SyncSummary {
  /** Folders that follow a project here. */
  total: number;
  /** Folders whose state is not "in sync". */
  attention: number;
  text: string;
}

/** The states that need nothing from anyone. */
const QUIET = new Set(['synced']);

export function summarize(folders: FolderSummary[], checkedAt: number | null | undefined, now = Date.now() / 1000): SyncSummary {
  const total = folders.length;
  if (!total) return { total, attention: 0, text: '' };
  if (!checkedAt) return { total, attention: 0, text: 'looking at your folders…' };
  const needs = folders.filter((f) => !QUIET.has(f.state));
  const age = Math.max(0, Math.round(now - checkedAt));
  const when = age < 60 ? 'just now' : `${Math.floor(age / 60)} min ago`;
  const n = (k: number, w: string) => `${k} ${w}${k === 1 ? '' : 's'}`;
  if (!needs.length) return { total, attention: 0, text: `${n(total, 'folder')} on this computer, all matching their projects · checked ${when}` };
  const by = (s: string) => needs.filter((f) => f.state === s).length;
  const parts = [
    by('pending') && `${by('pending')} changed here`,
    by('behind') && `${by('behind')} behind the node`,
    by('diverged') && `${by('diverged')} diverged`,
  ].filter(Boolean) as string[];
  const other = needs.length - by('pending') - by('behind') - by('diverged');
  if (other) parts.push(`${other} to look at`);
  return { total, attention: needs.length, text: `${n(total, 'folder')} on this computer: ${parts.join(', ')} · checked ${when}` };
}
