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

test('a folder shows when its first file arrived and its latest change, and sorts by them', async () => {
  const { buildListing: list } = await import('../../src/web/assets/deskplan.js');
  const t = tree();
  const dates = new Map([
    ['a.wav', { added: 100, changed: 500, by: 'ana' }],
    ['b.txt', { added: 100, changed: 100, by: 'ana' }],
    ['beats/kick.wav', { added: 200, changed: 300, by: 'ben' }],
    ['beats/snare.wav', { added: 150, changed: 900, by: 'cy' }],
  ]);
  const items = list(t, '', null, 'changed', { dates, plays: (h) => (h === 'h-beats/kick.wav' ? 3 : 0) });
  const beats = items.find((i) => i.name === 'beats');
  assert.deepEqual([beats.added, beats.changed, beats.by, beats.plays], [150, 900, 'cy', 3]);
  // Folders first, newest change first; a folder with no dates yet goes last among folders.
  assert.deepEqual(names(items), ['beats', 'notes', 'a.wav', 'b.txt']);
  // An edited file has no saved dates.
  const edited = applyAll(t, [{ op: 'write', path: 'a.wav', content: 'x' }]);
  assert.equal(list(edited, '', null, 'name', { dates }).find((i) => i.name === 'a.wav').changed, undefined);
});

test('the shown columns come from the setting, in drawing order, or the default', async () => {
  const { parseColumns, DEFAULT_COLUMNS } = await import('../../src/web/assets/deskplan.js');
  assert.deepEqual(parseColumns(undefined), DEFAULT_COLUMNS);
  assert.deepEqual(parseColumns(''), []);
  assert.deepEqual(parseColumns('changed,kind'), ['kind', 'changed']);
  assert.deepEqual(parseColumns('kind,bogus'), DEFAULT_COLUMNS);
});

test('dates read as time ago within the week, then as a day', async () => {
  const { shortWhen } = await import('../../src/web/assets/deskplan.js');
  const now = Date.UTC(2026, 11, 20, 12) / 1000;
  assert.equal(shortWhen(undefined, now), '–');
  assert.equal(shortWhen(now - 4 * 3600, now), '4 h ago');
  assert.equal(shortWhen(now - 2 * 86400, now), '2 d ago');
  assert.match(shortWhen(Date.UTC(2026, 10, 12, 12) / 1000, now), /^1[12] nov$/);
  assert.match(shortWhen(Date.UTC(2025, 10, 12, 12) / 1000, now), /nov 2025$/);
});

test('every date is written the same lowercase way', async () => {
  const { fmtDate, fmtDay } = await import('../../src/web/assets/dom.js');
  const now = new Date(2026, 11, 20, 12).getTime() / 1000;
  const at = new Date(2026, 11, 20, 11, 31).getTime() / 1000;
  assert.equal(fmtDay(at, now), '20 dec');
  assert.equal(fmtDay(new Date(2025, 10, 12).getTime() / 1000, now), '12 nov 2025');
  assert.match(fmtDate(at, now), /^20 dec, 11:31( am)?$/);
});
