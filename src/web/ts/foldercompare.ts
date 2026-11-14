// Compares a folder that is not followed yet with the node's line, and lets the person choose what to keep.
import { h, clear } from './dom.js';
import { get } from './api.js';
import { enc } from './util.js';
import type { CompareFile } from './model.js';
import type { Choices } from './folderkit.js';

type ComparePanel = ReturnType<typeof comparePanel>;

// Compares a folder that is not followed yet with the node's line, and lets the person choose what
// to keep where the two differ. Read-only until "bring in" is pressed.
const COMPARE_LABEL: Record<string, string> = { same: 'same', node_only: 'node only', downloaded: 'downloaded', local_only: 'this folder only', differs: 'differs' };

export function comparePanel(server: string, project: string, dirInput: { value: string }, line: string | null = null) {
  const box = h('div', { class: 'ls-compare' });
  const choices = new Map<string, string>();
  const statusCells = new Map<string, { el: HTMLElement; status: string }>(); // path -> { el, status } of each row's compared cell
  let differing: string[] = [];
  let noVersions = false; // the project has nothing saved yet: every file here is the folder's own
  const run = async () => {
    const dir = dirInput.value.trim();
    choices.clear();
    statusCells.clear();
    differing = [];
    if (!dir) { box.replaceChildren(h('p', { class: 'muted' }, 'choose a folder to compare it with the node.')); return; }
    box.replaceChildren(h('p', { class: 'muted' }, 'comparing…'));
    try {
      const lineQ = line ? `&line=${enc(line)}` : '';
      const c = await get<{ head: string | null; files: CompareFile[] }>(`/api/local/compare?server=${enc(server)}&project=${enc(project)}&dir=${enc(dir)}${lineQ}`);
      const counts: Record<CompareFile['status'], number> = { same: 0, node_only: 0, local_only: 0, differs: 0 };
      for (const f of c.files) counts[f.status] += 1;
      differing = c.files.filter((f) => f.status === 'differs').map((f) => f.path);
      noVersions = !c.head;
      const chip = (n: number, text: string) => h('span', { class: 'sync-chip' }, h('strong', null, String(n)), ' ', text);
      const rows = c.files.map((f) => {
        const cell = f.status === 'differs'
          ? h('select', { 'aria-label': `keep for ${f.path}`, onchange: (e) => choices.set(f.path, e.target.value) },
            h('option', { value: '' }, 'choose…'),
            h('option', { value: 'mine' }, 'keep this folder\u2019s'),
            h('option', { value: 'theirs' }, 'take the node\u2019s'),
            h('option', { value: 'both' }, 'keep both'))
          : null;
        const status = h('span', { class: `sync-state ls-${f.status === 'same' ? 'synced' : f.status === 'differs' ? 'diverged' : 'pending'}` }, COMPARE_LABEL[f.status]);
        statusCells.set(f.path, { el: status, status: f.status });
        return h('tr', null, h('td', null, f.path), h('td', null, status), h('td', null, cell));
      });
      box.replaceChildren(
        noVersions ? h('p', { class: 'muted' }, 'nothing has been saved to this project yet, so there is nothing to download. the folder follows it, and pushing its files makes the first version.') : '',
        h('div', { class: 'sync-summary' },
          chip(counts.node_only, 'to come in'), chip(counts.local_only, 'only in this folder (kept, ready to push)'),
          chip(counts.same, 'already the same'), chip(counts.differs, 'differ, choose')),
        c.files.length ? h('div', { class: 'sync-table-wrap' }, h('table', { class: 'sync-table' },
          h('thead', null, h('tr', null, ['file', 'compared', 'keep'].map((t) => h('th', null, t)))),
          h('tbody', null, rows))) : h('p', { class: 'muted' }, 'nothing in this folder and nothing on the node.'));
    } catch (e) {
      box.replaceChildren(h('p', { class: 'error' }, (e as Error).message));
    }
  };
  // The choices that the bring-in sends; null when a differing file still has no choice.
  const settled = () => {
    const out: Choices = {};
    for (const path of differing) {
      const v = choices.get(path);
      if (!v) return null;
      out[path] = v;
    }
    return out;
  };
  // Files the transfer has brought in show as downloaded, instead of "node only".
  const mark = (finished: string[]) => {
    for (const path of finished) {
      const c = statusCells.get(path);
      if (!c || c.status !== 'node_only') continue;
      c.status = 'downloaded';
      c.el.textContent = COMPARE_LABEL.downloaded;
      c.el.className = 'sync-state ls-synced';
    }
  };
  return { el: box, run, settled, mark, noVersions: () => noVersions };
}
