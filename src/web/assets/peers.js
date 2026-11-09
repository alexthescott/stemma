// Lines copied from other nodes ("main@bob"): how each compares with your line of the same
// name, and the safe next step. Nothing here changes a line without a click.
import { h } from './dom.js';
import { get, post, urls, ApiError } from './api.js';
import { openMergeDialog } from './merge.js';
const message = (err) => (err instanceof ApiError ? err.message : 'Something went wrong');
export const remoteOf = (detail, line) => detail.lines.find((l) => l.name === line)?.remote || null;
// What a person needs to know, in words, for each state.
function describe(remote, line) {
    const who = remote.peer || 'another node';
    const mine = remote.local;
    switch (remote.state) {
        case 'in_sync': return `This is ${who}\u2019s \u201c${remote.line}\u201d, and your \u201c${mine}\u201d is exactly the same.`;
        case 'fast_forward': return `${who} has newer versions of \u201c${remote.line}\u201d. Your \u201c${mine}\u201d has nothing they lack, so it can simply move forward.`;
        case 'ahead': return `Your \u201c${mine}\u201d is ahead of this copy of ${who}\u2019s \u201c${remote.line}\u201d. They get your work when they pull from you.`;
        case 'diverged': return `${who} and you both added versions to \u201c${remote.line}\u201d. Nothing has been changed; merge them, or keep both as separate lines.`;
        case 'new': return `${who} has a line \u201c${remote.line}\u201d that you don\u2019t have yet.`;
        default: return `This is a copy of a line from ${who}. It can\u2019t be edited here; fork it to work on it.`;
    }
}
export function peerBanner({ project, detail, line, lineNames, me, onDone }) {
    const remote = remoteOf(detail, line);
    if (!remote)
        return null;
    const error = h('p', { class: 'error', role: 'alert' });
    const mayMerge = remote.local && (detail.access === 'owner' || (detail.access === 'editor' && remote.local === me));
    const actions = [];
    if (remote.state === 'fast_forward' || remote.state === 'diverged') {
        const label = remote.state === 'fast_forward' ? `Move \u201c${remote.local}\u201d forward\u2026` : 'Merge\u2026';
        if (mayMerge) {
            actions.push(h('button', { class: 'button primary', onclick: () => openMergeDialog({ project, into: remote.local, from: line, lines: lineNames, onDone: () => onDone(remote.local) }) }, label));
        }
        else {
            actions.push(h('span', { class: 'muted' }, `Only an owner can change \u201c${remote.local}\u201d. You can fork this line to work on it yourself.`));
        }
    }
    if (remote.state === 'new' && (detail.access === 'owner' || detail.access === 'editor')) {
        actions.push(h('button', {
            class: 'button primary',
            onclick: async () => {
                error.textContent = '';
                try {
                    await post(urls.forkLine(project), { from: line, line: remote.line });
                    onDone(remote.line);
                }
                catch (err) {
                    error.textContent = message(err);
                }
            },
        }, `Make a line \u201c${remote.line}\u201d from this`));
    }
    return h('div', { class: 'peer-note' }, h('p', null, h('span', { class: 'badge' }, `@${remote.peer || 'peer'}`), ' ', describe(remote, line)), h('div', { class: 'row wrap' }, actions), error);
}
// "Sync now": pull from the nodes this project was copied from, then refresh.
export async function syncNowButton(project, detail, onDone) {
    if (!detail.lines.some((l) => l.remote))
        return null;
    if (detail.access !== 'owner' && detail.access !== 'editor')
        return null;
    let status;
    try {
        status = await get(urls.peerSync(project));
    }
    catch {
        return null;
    }
    if (!status.available)
        return null;
    const note = h('span', { class: 'muted', role: 'status' });
    const btn = h('button', { class: 'button', onclick: start }, 'sync now');
    async function poll() {
        for (let i = 0; i < 600; i++) {
            await new Promise((r) => setTimeout(r, 1500));
            const s = await get(urls.peerSync(project));
            if (!s.running)
                return s;
        }
        return null;
    }
    async function start() {
        btn.disabled = true;
        note.textContent = 'Syncing\u2026';
        try {
            await post(urls.peerSync(project), {});
            const s = await poll();
            if (s && s.error) {
                note.textContent = `Sync failed: ${s.error}`;
                btn.disabled = false;
                return;
            }
            onDone();
        }
        catch (err) {
            note.textContent = message(err);
            btn.disabled = false;
        }
    }
    if (status.running) {
        btn.disabled = true;
        note.textContent = 'Syncing\u2026';
        poll().then(() => onDone());
    }
    return h('span', { class: 'row' }, btn, note);
}
