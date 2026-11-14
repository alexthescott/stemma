// "Fetch": look at what a node has that you don't, then download it if you choose. Looking
// changes nothing; the download is a second, separate press. Used by the big Fetch button and
// by each node's own section.
import { h } from './dom.js';
import { runJob, describeCheck, plural, fmtSize as fmtBytes } from './jobs.js';
import { errorText } from './util.js';
/**
 * @param {string} peer      the node's name here
 * @param {string|null} project  the node's name for one project, or null for everything it shares
 * @param {() => void} onDone  called after a download so the page can refresh
 */
export function fetchPanel(peer, project, onDone) {
    const status = h('p', { class: 'muted', role: 'status', 'aria-live': 'polite' });
    const results = h('div', { class: 'fetch-results' });
    const actions = h('div', { class: 'row wrap' });
    const root = h('div', { class: 'fetch-panel' }, status, results, actions);
    let busy = false;
    const lookBtn = h('button', { class: 'button', type: 'button', onclick: () => check() }, project ? `check ${project}` : 'check');
    actions.append(lookBtn);
    async function check() {
        if (busy)
            return;
        busy = true;
        lookBtn.disabled = true;
        results.replaceChildren();
        status.className = 'muted';
        status.textContent = `asking ${peer} what’s new…`;
        try {
            const job = await runJob(peer, { action: 'check', ...(project ? { project } : {}) });
            if (job.state === 'failed') {
                fail(job.error);
                return;
            }
            offer(job.result);
        }
        catch (err) {
            fail(errorText(err));
        }
        busy = false;
        lookBtn.disabled = false;
    }
    function fail(text) {
        status.className = 'error';
        status.textContent = `could not check ${peer}: ${text}`;
        busy = false;
        lookBtn.disabled = false;
    }
    function offer(result) {
        const rows = describeCheck(result, fmtBytes);
        const anything = rows.some((r) => !r.nothing);
        status.className = 'muted';
        status.textContent = anything
            ? `${peer} has changes you don’t have yet. Nothing has been downloaded.`
            : `You’re up to date with ${peer}.`;
        results.replaceChildren(h('ul', { class: 'plain fetch-list' }, rows.map((r) => h('li', null, h('strong', null, r.project), ' — ', r.text, r.lines.length > 0 && h('div', { class: 'muted' }, `lines: ${r.lines.join(', ')}`)))));
        const old = actions.querySelector('.download');
        if (old)
            old.remove();
        if (!anything)
            return;
        const bytes = rows.reduce((n, r) => n + r.bytes, 0);
        const versions = rows.reduce((n, r) => n + r.snapshots, 0);
        const btn = h('button', { class: 'button primary download', type: 'button', onclick: () => download(btn) }, `download ${plural(versions, 'version')} (about ${fmtBytes(bytes)})`);
        actions.append(btn);
        if (result.room != null && bytes > result.room) {
            btn.disabled = true;
            status.className = 'error';
            status.textContent = `${peer}’s changes need about ${fmtBytes(bytes)} but only ${fmtBytes(result.room)} fits under this node’s storage limit. Raise the limit or free space under settings ▸ storage.`;
        }
    }
    async function download(btn) {
        btn.disabled = true;
        lookBtn.disabled = true;
        status.className = 'muted';
        status.textContent = `downloading from ${peer}… every piece is verified before it is stored.`;
        try {
            const job = await runJob(peer, { action: 'fetch', ...(project ? { project } : {}) });
            if (job.state === 'failed') {
                fail(job.error);
                btn.disabled = false;
                return;
            }
            const done = job.result.projects || [];
            const versions = done.reduce((n, p) => n + p.snapshots, 0);
            const bytes = done.reduce((n, p) => n + p.bytes, 0);
            status.className = 'muted';
            status.textContent = `done: ${plural(versions, 'version')}, ${fmtBytes(bytes)} from ${peer}. their lines are here as copies named line@${peer}; yours did not move.`;
            btn.remove();
            lookBtn.disabled = false;
            onDone?.();
        }
        catch (err) {
            fail(errorText(err));
            btn.disabled = false;
        }
    }
    root.check = check;
    return root;
}
