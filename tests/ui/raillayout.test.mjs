import test from 'node:test';
import assert from 'node:assert/strict';
import { lineOwners, shownLines, foldRail } from '../../src/web/assets/raillayout.js';

// Newest first, children before parents, like the server's whole-project log.
let t = 100;
const v = (id, ...parents) => ({ id, parents, timestamp: t-- });

// main: m3 -> m2 -> m1 -> m0
// club:   c2 -> c1 -> m1          (touched most recently)
// tide:   t1 -> c1                (a fork of club)
// alt:    a1 -> m0                (quiet)
// radio:  r1 -> m2
const history = () => {
  t = 100;
  return [v('c2', 'c1'), v('t1', 'c1'), v('m3', 'm2'), v('r1', 'm2'), v('c1', 'm1'), v('m2', 'm1'), v('a1', 'm0'), v('m1', 'm0'), v('m0')];
};
const lines = [
  { name: 'main', head: 'm3' }, { name: 'club', head: 'c2' }, { name: 'tide', head: 't1' },
  { name: 'alt', head: 'a1' }, { name: 'radio', head: 'r1' },
];

test('each line owns its head and first parents down to where another line already is', () => {
  const owner = lineOwners(history(), lines, 'main');
  assert.equal(owner.get('m1'), 'main', 'the line being viewed claims shared ancestors');
  assert.equal(owner.get('c1'), 'club');
  assert.equal(owner.get('t1'), 'tide');
  assert.equal(owner.get('a1'), 'alt');
});

test('the rail draws the current line and the two most recently touched others', () => {
  const shown = shownLines(history(), lines, 'main');
  assert.deepEqual([...shown].sort(), ['club', 'main', 'tide']);
});

test('a diverged copy of the current line is always drawn, on top of the recent ones', () => {
  const ls = [...lines, { name: 'main@bob', head: 'a1', remote: { local: 'main', state: 'diverged' } }];
  const shown = shownLines(history(), ls, 'main');
  assert.ok(shown.has('main@bob'));
  assert.ok(shown.has('club') && shown.has('tide'), 'the diverged copy does not take a recent slot');
});

test('folded lines leave out their versions and mark the version they branched from', () => {
  const vs = history();
  const owner = lineOwners(vs, lines, 'main');
  const rail = foldRail(vs, owner, new Set(['main', 'club']), lines);
  assert.deepEqual(rail.versions.map((x) => x.id), ['c2', 'm3', 'c1', 'm2', 'm1', 'm0']);
  assert.deepEqual(rail.stubs.get('m2'), ['radio']);
  assert.deepEqual(rail.stubs.get('c1'), ['tide'], 'a fork of a drawn line is marked on that line');
  assert.deepEqual(rail.stubs.get('m0'), ['alt']);
  assert.deepEqual(rail.folded, ['tide', 'radio', 'alt'], 'newest first');
});

test('a fork of a folded line hangs its marker on the nearest drawn version', () => {
  const vs = history();
  const owner = lineOwners(vs, lines, 'main');
  const rail = foldRail(vs, owner, new Set(['main']), lines);
  assert.deepEqual(rail.versions.map((x) => x.id), ['m3', 'm2', 'm1', 'm0']);
  assert.deepEqual(rail.stubs.get('m1').sort(), ['club', 'tide'], 'tide branched off club, which branched off m1');
});

test('a line with one line draws everything and folds nothing', () => {
  t = 100;
  const vs = [v('b', 'a'), v('a')];
  const ls = [{ name: 'main', head: 'b' }];
  const rail = foldRail(vs, lineOwners(vs, ls, 'main'), shownLines(vs, ls, 'main'), ls);
  assert.deepEqual(rail.versions.map((x) => x.id), ['b', 'a']);
  assert.equal(rail.stubs.size, 0);
  assert.deepEqual(rail.folded, []);
});
