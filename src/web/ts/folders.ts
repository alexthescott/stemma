// Folders: this computer's folders and the node they follow, inside the main app.
//
// The browser talks only to the Stemma on this computer (/api/local/*). That one holds the
// device token, reads the folders and talks to the node. Nothing here moves data by itself: every
// push, bring-in, stash and reconcile is a button, and anything that changes files shows a plan
// first. app.js routes `#/folders...` here; this module owns no page chrome and no router.
import { setRedraw } from './folderkit.js';
import { overviewView } from './folderoverview.js';
import { folderView } from './folderone.js';
import { planView } from './folderplan.js';
import { bringView, setupView } from './foldersetup.js';

// Draws the folders page for `#/folders/<sub>?<params>` into `root`. `again` redraws the same
// route (after a push, say). `params` is a plain object of the query string.
export async function foldersView(root: HTMLElement, sub: string, params: Record<string, string>, again: () => unknown) {
  setRedraw(again);
  const q = new URLSearchParams(params);
  if (sub === 'setup') await setupView(root, q);
  else if (sub === 'bring') await bringView(root, q.get('project') || '');
  else if (sub === 'folder') await folderView(root, q.get('dir') || '');
  else if (sub === 'plan') await planView(root, q.get('dir') || '', q.get('kind'));
  else await overviewView(root);
}
