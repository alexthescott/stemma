// "Push": send lines of your own to a node that has allowed pushes for the project. They arrive
// there as copies named line@you; nothing of theirs moves, and the people there merge. A preview
// comes first and sends nothing.
import { machineAdmin } from './instance.js';
import { h, whenClosed, fmtBytes } from './dom.js';
import { get } from './api.js';
import { runJob, getNodes, nodeUrls, plural } from './jobs.js';
import { enc, errorText } from './util.js';
async function pushTargets(project) {
    const { peers } = await getNodes();
    const checked = await Promise.all(peers.map(async (p) => {
        try {
            const r = await get(nodeUrls.remote(p.name));
            const ok = r.reachable && (r.may_push || []).some((x) => x.name === project);
            return { name: p.name, ok, why: r.reachable ? '' : r.error };
        }
        catch (err) {
            return { name: p.name, ok: false, why: errorText(err) };
        }
    }));
    return checked;
}
/** Opens the push dialog. `peer` and `lines` are optional starting choices. */
export function openPushDialog({ project, peer = null, lines = null, onDone }) {
    const body = h('div', { class: 'stack' }, h('p', { class: 'muted' }, 'looking for nodes that accept pushes…'));
    const dialog = h('dialog', { class: 'push-dialog' }, h('h2', null, `Push “${project}”`), body);
    whenClosed(dialog);
    document.body.append(dialog);
    dialog.showModal();
    const close = h('button', { type: 'button', class: 'button', onclick: () => dialog.close() }, 'close');
    const error = h('p', { class: 'error', role: 'alert' });
    (async () => {
        let targets = [];
        let detail;
        try {
            [targets, detail] = await Promise.all([pushTargets(project), get(`/api/projects/${enc(project)}`)]);
        }
        catch (err) {
            body.replaceChildren(h('p', { class: 'error' }, errorText(err)), close);
            return;
        }
        const own = detail.lines.filter((l) => !l.remote && l.head).map((l) => l.name);
        const open = targets.filter((t) => t.ok);
        if (!own.length) {
            body.replaceChildren(h('p', null, 'this project has no versions of your own to push yet.'), close);
            return;
        }
        if (!open.length) {
            body.replaceChildren(h('p', null, 'no linked node accepts pushes to this project yet.'), h('p', { class: 'muted' }, 'on the other node, open sync ▸ nodes, find this node, and allow pushes for “' + project + '”. (Pushing never changes their lines; what you send arrives as copies they can merge.)'), ...targets.filter((t) => t.why).map((t) => h('p', { class: 'muted' }, `${t.name}: ${t.why}`)), close);
            return;
        }
        choose(open.map((t) => t.name), own);
    })();
    function choose(peers, own) {
        const who = h('select', { 'aria-label': 'Node' }, peers.map((n) => h('option', { value: n, selected: n === peer }, n)));
        const boxes = own.map((n) => h('label', { class: 'check' }, h('input', { type: 'checkbox', value: n, checked: !lines || lines.includes(n) }), ' ', n));
        const out = h('div', { class: 'push-out', role: 'status', 'aria-live': 'polite' });
        const previewBtn = h('button', { type: 'button', class: 'button', onclick: () => preview() }, 'preview');
        const sendBtn = h('button', { type: 'button', class: 'button primary', disabled: true, onclick: () => send() }, 'push');
        const picked = () => boxes.map((b) => b.querySelector('input')).filter((i) => i.checked).map((i) => i.value);
        const reset = () => { sendBtn.disabled = true; out.replaceChildren(); error.textContent = ''; };
        who.addEventListener('change', reset);
        boxes.forEach((b) => b.addEventListener('change', reset));
        async function preview() {
            const chosen = picked();
            if (!chosen.length) {
                error.textContent = 'choose at least one line.';
                return;
            }
            reset();
            previewBtn.disabled = true;
            out.textContent = `asking ${who.value} what it already has…`;
            try {
                const job = await runJob(who.value, { action: 'push-preview', project, lines: chosen });
                if (job.state === 'failed') {
                    out.replaceChildren();
                    error.textContent = job.error;
                    return;
                }
                const p = job.result;
                const n = p.snapshots.length;
                out.replaceChildren(h('p', null, n === 0 ? `${who.value} already has everything on ${plural(chosen.length, 'line')}. Nothing to send.`
                    : `${plural(n, 'version')} (${plural(p.chunks, 'piece')}, about ${fmtBytes(p.est_bytes)}) would be sent. On ${who.value} ${chosen.length === 1 ? 'it arrives' : 'they arrive'} as copies named line@(your name there); their own lines don’t move.`));
                if (p.room != null && p.est_bytes > p.room) {
                    error.textContent = `${who.value} can only take ${fmtBytes(p.room)} more under its storage limit.`;
                }
                else if (n > 0 || chosen.length) {
                    sendBtn.disabled = false;
                }
            }
            catch (err) {
                out.replaceChildren();
                error.textContent = errorText(err);
            }
            finally {
                previewBtn.disabled = false;
            }
        }
        async function send() {
            sendBtn.disabled = true;
            previewBtn.disabled = true;
            error.textContent = '';
            out.textContent = `pushing to ${who.value}…`;
            try {
                const job = await runJob(who.value, { action: 'push', project, lines: picked() });
                if (job.state === 'failed') {
                    out.replaceChildren();
                    error.textContent = job.error;
                    previewBtn.disabled = false;
                    return;
                }
                const r = job.result.report;
                out.replaceChildren(h('p', null, `pushed ${plural(r.snapshots, 'version')} (${fmtBytes(r.bytes)}). on ${who.value}: ${r.lines.join(', ') || 'no new lines'}. the people there can now merge it.`));
                onDone?.();
            }
            catch (err) {
                out.replaceChildren();
                error.textContent = errorText(err);
                previewBtn.disabled = false;
            }
        }
        body.replaceChildren(h('p', { class: 'muted' }, 'pushing sends whole versions. it adds copies on the other node and never moves or merges anything there.'), h('label', null, 'send to', who), h('fieldset', { class: 'lines-pick' }, h('legend', null, 'lines'), ...boxes), out, error, h('div', { class: 'row end' }, close, previewBtn, sendBtn));
    }
}
/** The "push…" button for a project page, for an admin at the node's computer only (node actions are theirs). */
export async function pushButton(project, onDone, line = null) {
    let me;
    try {
        me = await get('/api/me');
    }
    catch {
        return null;
    }
    if (!machineAdmin(me.role))
        return null;
    return h('button', { class: 'button', type: 'button', title: 'Send your lines to a linked node', onclick: () => openPushDialog({ project, lines: line ? [line] : null, onDone }) }, 'push…');
}
