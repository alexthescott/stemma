// The "held on" row of a project page: which paired nodes hold this project, how each copy
// compares, and what the other nodes removed. Nothing here changes a line without a click.
import { h } from './dom.js';
import { get, post, urls } from './api.js';
import { openPushDialog } from './push.js';
import { errorText, poll } from './util.js';
const WORDS = {
    in_sync: 'in step', fast_forward: 'behind', ahead: 'ahead', diverged: 'diverged', new: 'new line',
};
/** One summary for a node: the worst state of its lines, in words. */
export function stateWords(n) {
    if (!n.has_copy)
        return n.may_read || n.may_push ? 'no copy here yet' : 'not shared';
    const states = n.lines.map((l) => l.state);
    for (const s of ['diverged', 'fast_forward', 'new', 'ahead'])
        if (states.includes(s))
            return WORDS[s];
    return WORDS.in_sync;
}
const removalText = (r) => {
    const what = r.kind === 'unshared' ? 'stopped sharing this project'
        : r.kind === 'history_rewritten' ? `rewrote the history of “${r.line}”`
            : `removed the line “${r.line}”`;
    return what;
};
/** The row, or null when no other node has anything to do with the project and you cannot grant. */
export async function heldRow(project, onDone) {
    let info;
    try {
        info = await get(urls.projectNodes(project));
    }
    catch {
        return null;
    }
    if (!info.nodes.length)
        return null;
    const owner = info.you === 'owner';
    const error = h('p', { class: 'error', role: 'alert' });
    const fail = (err) => { error.textContent = errorText(err); };
    const wrap = h('section', { class: 'held', 'aria-label': 'where this project is held' });
    wrap.append(h('h2', { class: 'held-title' }, 'held on'));
    const grant = async (n, body) => {
        error.textContent = '';
        try {
            await post(urls.projectNode(project, n.name), body);
            onDone();
        }
        catch (err) {
            fail(err);
        }
    };
    const pull = (n) => {
        const note = h('span', { class: 'muted', role: 'status' });
        const btn = h('button', { type: 'button', class: 'button small', onclick: async () => {
                btn.disabled = true;
                note.textContent = 'pulling…';
                try {
                    await post(urls.peerSync(project), {});
                    const s = await poll(() => get(urls.peerSync(project)), (x) => !x.running, { every: 1500, tries: 600 });
                    if (s?.error) {
                        note.textContent = `failed: ${s.error}`;
                        btn.disabled = false;
                        return;
                    }
                    onDone();
                }
                catch (err) {
                    note.textContent = errorText(err);
                    btn.disabled = false;
                }
            } }, 'pull');
        return h('span', { class: 'row' }, btn, note);
    };
    const keepAsLine = (n, r) => h('button', { type: 'button', class: 'button small', onclick: async () => {
            error.textContent = '';
            try {
                await post(urls.forkLine(project), { from: r.old_head, line: `${r.line || 'removed'}-kept` });
                await post(urls.dismissRemoval(project, r.id), {});
                onDone(`${r.line || 'removed'}-kept`);
            }
            catch (err) {
                fail(err);
            }
        } }, 'keep as a line');
    for (const n of info.nodes) {
        const state = stateWords(n);
        const behind = n.lines.some((l) => l.state === 'fast_forward' || l.state === 'diverged' || l.state === 'new');
        const ahead = n.lines.some((l) => l.state === 'ahead');
        const actions = [];
        if (behind && info.you !== 'viewer')
            actions.push(pull(n));
        if (ahead && n.may_push && info.you !== 'viewer') {
            actions.push(h('button', { type: 'button', class: 'button small', onclick: () => openPushDialog({ project, peer: n.name, onDone: () => onDone() }) }, 'push'));
        }
        const toggles = owner ? h('span', { class: 'row wrap held-grants' }, h('label', { class: 'row' }, h('input', { type: 'checkbox', checked: n.may_read, disabled: !n.cloning_allowed && !n.may_read,
            title: n.cloning_allowed ? '' : 'cloning is off for this node: its admin has to turn it on first',
            onchange: (e) => grant(n, { read: e.target.checked }) }), 'may read'), h('label', { class: 'row' }, h('input', { type: 'checkbox', checked: n.may_push,
            onchange: (e) => grant(n, { push: e.target.checked }) }), 'may push')) : null;
        const removals = n.removals.map((r) => h('li', { class: 'held-removal' }, h('span', { class: 'badge', 'data-removal': r.kind }, 'removed'), ` ${n.name} ${removalText(r)}. Nothing was deleted here.`, owner ? h('span', { class: 'row wrap' }, r.old_head && r.line && r.kind !== 'unshared' ? keepAsLine(n, r) : null, h('button', { type: 'button', class: 'button small', onclick: async () => {
                error.textContent = '';
                try {
                    await post(urls.dismissRemoval(project, r.id), {});
                    onDone();
                }
                catch (err) {
                    fail(err);
                }
            } }, 'dismiss')) : null));
        wrap.append(h('div', { class: 'held-node', 'data-node': n.name }, h('div', { class: 'row wrap center' }, h('strong', null, n.name), h('span', { class: 'badge' }, n.kind === 'same' ? 'same account' : 'other'), h('span', { class: 'muted held-state' }, state), ...actions), toggles, removals.length ? h('ul', { class: 'held-removals' }, removals) : null));
    }
    wrap.append(error);
    return wrap;
}
