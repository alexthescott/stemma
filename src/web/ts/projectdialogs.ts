import { formDialog } from './formdialog.js';
import { h, shortId } from './dom.js';
import { post, del, urls, deleteProjectUrl } from './api.js';

import { hashFor } from './projecttypes.js';

// Hides the project and makes it read-only; nothing is removed.
export function archiveDialog(name: string) {
  formDialog({
    title: `archive \u201C${name}\u201D?`, ok: 'archive project',
    body: [
      h('p', null, 'it disappears from the project list and becomes read-only (no uploads or syncing) for everyone. all of its history and files are kept on this node.'),
      h('p', { class: 'muted' }, 'folders on your computers that are linked to it are not touched. you can restore it from \u201CArchived\u201D on the project list at any time.')],
    submit: async (close) => {
      await post(urls.archive(name));
      close();
      location.hash = '#/';
    },
  });
}

// Removes the project from this node's history and frees its files; the name must be typed back
// (the server checks it too).
export function deleteDialog(name: string, onDone: () => void = () => { location.hash = '#/'; }) {
  const input = h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Project name', placeholder: name });
  const d = formDialog({
    title: `delete \u201C${name}\u201D permanently?`, ok: 'delete permanently', okClass: 'button danger solid', focus: input,
    canSubmit: () => input.value === name,
    body: [
      h('p', null, 'this removes the project and its whole version history from this node, for everyone, and frees the files only it used. it can\u2019t be undone.'),
      h('p', { class: 'muted' }, 'want to keep the history? use \u201CArchive\u201D instead. folders on your computers that were synced to it are not touched.'),
      h('label', null, `type \u201C${name}\u201D to confirm`, input)],
    submit: async (close) => {
      await del(deleteProjectUrl(name));
      close();
      onDone();
    },
  });
  input.addEventListener('input', d.refresh);
}

export function forkDialog(project: string, snapshotId: string) {
  const nameInput = h('input', { type: 'text', required: true, name: 'name', autocomplete: 'off', placeholder: 'new line name' });
  formDialog({
    title: `new line from ${shortId(snapshotId)}`, ok: 'new line', focus: nameInput,
    body: [
      h('p', { class: 'muted' }, 'a line is a named branch of this project. nothing is copied: it shares all data with the others.'),
      h('label', null, 'name', nameInput)],
    submit: async (close) => {
      const line = nameInput.value.trim();
      await post(urls.forkLine(project), { from: snapshotId, line });
      close();
      // Compared before assigning (after, it is always equal, and a reload stops playback and uploads).
      const target = hashFor(project, { line });
      if (location.hash === target) window.dispatchEvent(new HashChangeEvent('hashchange'));
      else location.hash = target;
    },
  });
}
