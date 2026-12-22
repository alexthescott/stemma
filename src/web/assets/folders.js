import { folderView } from './folderone.js';
import { planView } from './folderplan.js';
import { bringView, setupView } from './foldersetup.js';
export async function foldersView(root, sub, params, again, isStale) {
    const redo = () => { void again(); };
    const q = new URLSearchParams(params);
    if (sub === 'setup')
        await setupView(root, q, redo);
    else if (sub === 'bring')
        await bringView(root, q.get('project') || '', redo);
    else if (sub === 'folder')
        await folderView(root, q.get('dir') || '', redo, isStale);
    else if (sub === 'plan')
        await planView(root, q.get('dir') || '', q.get('kind'));
    else
        location.replace('#/sync/folders');
}
