/** The states that need nothing from anyone. */
const QUIET = new Set(['synced']);
export function summarize(folders, checkedAt, now = Date.now() / 1000) {
    const total = folders.length;
    if (!total)
        return { total, attention: 0, text: '' };
    if (!checkedAt)
        return { total, attention: 0, text: 'looking at your folders…' };
    const needs = folders.filter((f) => !QUIET.has(f.state));
    const age = Math.max(0, Math.round(now - checkedAt));
    const when = age < 60 ? 'just now' : `${Math.floor(age / 60)} min ago`;
    const n = (k, w) => `${k} ${w}${k === 1 ? '' : 's'}`;
    if (!needs.length)
        return { total, attention: 0, text: `${n(total, 'folder')} on this computer, all matching their projects · checked ${when}` };
    const by = (s) => needs.filter((f) => f.state === s).length;
    const parts = [
        by('pending') && `${by('pending')} changed here`,
        by('behind') && `${by('behind')} behind the node`,
        by('diverged') && `${by('diverged')} diverged`,
    ].filter(Boolean);
    const other = needs.length - by('pending') - by('behind') - by('diverged');
    if (other)
        parts.push(`${other} to look at`);
    return { total, attention: needs.length, text: `${n(total, 'folder')} on this computer: ${parts.join(', ')} · checked ${when}` };
}
