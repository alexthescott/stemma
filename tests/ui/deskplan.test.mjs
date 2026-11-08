import test from 'node:test';
import assert from 'node:assert/strict';
import { buildTree, applyAll } from '../../src/web/assets/editmodel.js';
import {
  buildListing, planPaste, planDuplicate, planMove, rangeBetween, navIndex, typedSoFar,
} from '../../src/web/assets/deskplan.js';

const entry = (path, size = 10, kind = 'audio') => ({ path, size, kind, file_hash: `h-${path}` });

const tree = () => buildTree([
  entry('a.wav', 30),
  entry('b.txt', 5, 'text'),
  entry('beats/kick.wav', 40),
  entry('beats/snare.wav', 20),
  entry('notes/readme.txt', 1, 'text'),
]);

const names = (items) => items.map((i) => i.name);

test('lists folders first, then files, in the chosen order', () => {
  const t = tree();
  assert.deepEqual(names(buildListing(t, '', null, 'name')), ['beats', 'notes', 'a.wav', 'b.txt']);
  assert.deepEqual(names(buildListing(t, '', null, 'size')), ['beats', 'notes', 'a.wav', 'b.txt']);
  assert.deepEqual(names(buildListing(t, 'beats', null, 'size')), ['kick.wav', 'snare.wav']);
  assert.deepEqual(names(buildListing(t, '', null, 'kind')), ['beats', 'notes', 'a.wav', 'b.txt']);
});

test('names sort naturally, so track 2 comes before track 10', () => {
  const t = buildTree([entry('track 10.wav'), entry('track 2.wav')]);
  assert.deepEqual(names(buildListing(t, '', null, 'name')), ['track 2.wav', 'track 10.wav']);
});

test('marks what changed since the saved version', () => {
  const base = tree();
  const staged = applyAll(base, [
    { op: 'write', path: 'b.txt', content: 'hi' },
    { op: 'write', path: 'fresh.txt', content: 'x' },
    { op: 'move', from: 'a.wav', to: 'c.wav' },
  ]);
  const state = Object.fromEntries(buildListing(staged, '', base.allDirs(), 'name').map((i) => [i.name, i.state]));
  assert.deepEqual(state, { beats: '', notes: '', 'b.txt': 'edited', 'fresh.txt': 'new', 'c.wav': 'moved' });
});

test('paste: copy picks a free name, cut moves, and both skip what is gone', () => {
  const t = tree();
  assert.deepEqual(planPaste(t, { mode: 'copy', paths: ['a.wav'] }, '').ops, [{ op: 'copy', from: 'a.wav', to: 'a copy.wav' }]);
  assert.deepEqual(planPaste(t, { mode: 'cut', paths: ['a.wav'] }, 'notes').ops, [{ op: 'move', from: 'a.wav', to: 'notes/a.wav' }]);
  assert.deepEqual(planPaste(t, { mode: 'cut', paths: ['a.wav'] }, '').ops, [], 'already there');
  assert.deepEqual(planPaste(t, { mode: 'copy', paths: ['missing.wav'] }, '').ops, []);
});

test('paste: later items see the earlier ones, and a folder cannot go into itself', () => {
  const t = tree();
  const twice = planPaste(t, { mode: 'copy', paths: ['a.wav', 'a.wav'] }, '');
  assert.deepEqual(twice.ops.map((o) => o.to), ['a copy.wav', 'a copy 2.wav']);
  const into = planPaste(t, { mode: 'cut', paths: ['beats'] }, 'beats');
  assert.equal(into.error, 'A folder can’t be pasted into itself.');
  assert.equal(planPaste(t, { mode: 'copy', paths: ['beats'] }, 'beats/deeper').error, 'A folder can’t be pasted into itself.');
});

test('a move the model refuses comes back as the error, with nothing staged', () => {
  const clash = planMove(buildTree([entry('a.wav'), entry('d/a.wav')]), ['a.wav'], 'd');
  assert.equal(clash.ops, undefined);
  assert.match(clash.error, /already exists/);
});

test('duplicate puts each copy next to its original', () => {
  const t = tree();
  assert.deepEqual(planDuplicate(t, ['beats/kick.wav', 'a.wav']).ops, [
    { op: 'copy', from: 'beats/kick.wav', to: 'beats/kick copy.wav' },
    { op: 'copy', from: 'a.wav', to: 'a copy.wav' },
  ]);
});

test('move skips items already in the folder and refuses nesting', () => {
  const t = tree();
  assert.deepEqual(planMove(t, ['beats/kick.wav', 'a.wav'], 'beats').ops, [{ op: 'move', from: 'a.wav', to: 'beats/a.wav' }]);
  assert.equal(planMove(t, ['beats'], 'beats').error, 'A folder can’t go inside itself.');
  assert.equal(planMove(t, ['beats'], 'beats/x').error, 'A folder can’t go inside itself.');
});

test('range selection works from either end', () => {
  const items = ['a', 'b', 'c', 'd'].map((path) => ({ path }));
  assert.deepEqual(rangeBetween(items, 'b', 'd'), ['b', 'c', 'd']);
  assert.deepEqual(rangeBetween(items, 'd', 'b'), ['b', 'c', 'd']);
  assert.deepEqual(rangeBetween(items, 'c', 'c'), ['c']);
});

test('arrow keys move by one in icons, by a row vertically, and not sideways in a list', () => {
  const columns = () => 4;
  const at = (key, over = {}) => navIndex(key, { at: 5, view: 'icons', count: 20, columns, ...over });
  assert.equal(at('ArrowDown'), 9);
  assert.equal(at('ArrowUp'), 1);
  assert.equal(at('ArrowRight'), 6);
  assert.equal(at('ArrowLeft'), 4);
  assert.equal(at('Home'), 0);
  assert.equal(at('End'), 19);
  assert.equal(at('ArrowRight', { view: 'list' }), null);
  assert.equal(at('ArrowDown', { at: -1 }), 0, 'nothing current yet: start at the top');
  assert.equal(at('x'), null);
});

test('typed letters pile up until a pause', () => {
  assert.equal(typedSoFar('', 0, 'K', 1000), 'k');
  assert.equal(typedSoFar('k', 1000, 'i', 1300), 'ki');
  assert.equal(typedSoFar('ki', 1300, 'c', 2100), 'c', 'more than 700 ms later starts over');
});
