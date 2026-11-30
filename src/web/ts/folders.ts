// The browser talks only to the Stemma on this computer (/api/local/*), which holds the device
// token and talks to the node. Anything that changes files shows a plan first.
import { setRedraw } from './folderkit.js';
import { overviewView } from './folderoverview.js';
import { folderView } from './folderone.js';
import { planView } from './folderplan.js';
import { bringView, setupView } from './foldersetup.js';

// `again` redraws the same route; `params` is the query string as a plain object.
export async function foldersView(root: HTMLElement, sub: string, params: Record<string, string>, again: () => unknown) {
  setRedraw(again);
  const q = new URLSearchParams(params);
  if (sub === 'setup') await setupView(root, q);
  else if (sub === 'bring') await bringView(root, q.get('project') || '');
  else if (sub === 'folder') await folderView(root, q.get('dir') || '');
  else if (sub === 'plan') await planView(root, q.get('dir') || '', q.get('kind'));
  else await overviewView(root);
}
