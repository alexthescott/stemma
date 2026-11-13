import test from 'node:test';
import assert from 'node:assert/strict';
import { layoutGraph, edgePath } from '../../src/web/assets/graphlayout.js';

const v = (id, ...parents) => ({ id, parents });
const cols = (g) => g.rows.map((r) => r.col);

test('a straight history stays in one column', () => {
  const g = layoutGraph([v('c', 'b'), v('b', 'a'), v('a')]);
  assert.deepEqual(cols(g), [0, 0, 0]);
  assert.equal(g.lanes, 1);
  assert.deepEqual(g.edges.map((e) => [e.from, e.to]), [[0, 1], [1, 2]]);
});

test('a fork opens a second column that closes where the branches share an ancestor', () => {
  // main: m -> base, alt: a -> base
  const g = layoutGraph([v('m', 'base'), v('a', 'base'), v('base')]);
  assert.deepEqual(cols(g), [0, 1, 0]);
  assert.equal(g.lanes, 2);
  const altEdge = g.edges.find((e) => e.from === 1);
  assert.equal(altEdge.fromCol, 1);
  assert.equal(altEdge.toCol, 0, 'it ends in the parent column');
});

test('a merge draws two edges and the second parent keeps its own column', () => {
  // merge has parents (main work, alt work); both come from base
  const g = layoutGraph([v('mg', 'm', 'a'), v('m', 'base'), v('a', 'base'), v('base')]);
  assert.deepEqual(cols(g), [0, 0, 1, 0]);
  assert.equal(g.edges.filter((e) => e.from === 0).length, 2);
  assert.equal(g.lanes, 2);
});

test('two heads with no shared history stay in separate columns', () => {
  const g = layoutGraph([v('x1', 'x0'), v('y1', 'y0'), v('x0'), v('y0')]);
  assert.deepEqual(cols(g), [0, 1, 0, 1]);
});

test('a parent missing from the list lets the line run off the bottom', () => {
  const g = layoutGraph([v('b', 'gone'), v('a')]);
  assert.equal(g.edges[0].to, null);
  assert.match(edgePath(g.edges[0], { colW: 14, rowH: 40 }), /^M/);
});

test('freed columns are reused, so the graph does not widen forever', () => {
  // three short branches that merge back one after another
  const g = layoutGraph([
    v('m3', 'm2', 'c'), v('c', 'm2'), v('m2', 'm1', 'b'), v('b', 'm1'), v('m1', 'm0', 'a'), v('a', 'm0'), v('m0'),
  ]);
  assert.ok(g.lanes <= 2, `used ${g.lanes} columns`);
});

test('every edge goes from a child row to a later row and every id is placed once', () => {
  const g = layoutGraph([v('z', 'y', 'q'), v('y', 'x'), v('q', 'x'), v('x', 'w'), v('w')]);
  assert.equal(new Set(g.rows.map((r) => r.id)).size, 5);
  for (const e of g.edges) assert.ok(e.to === null || e.to > e.from);
});

test('paths are well formed for straight, bending and adjacent edges', () => {
  const g = layoutGraph([v('m', 'base'), v('a', 'base'), v('base')]);
  for (const e of g.edges) {
    const d = edgePath(e, { colW: 14, rowH: 40 });
    assert.match(d, /^M[\d. ]+( [LC][\d. ]+)+$/, d);
    assert.ok(!d.includes('NaN'));
  }
});

test('a folder\'s history keeps only its versions and joins them through the ones left out', async () => {
  const { simplifyHistory } = await import('../../src/web/assets/graphlayout.js');
  const ids = (vs) => vs.map((x) => [x.id, ...x.parents].join('<'));
  // d <- c <- b <- a; the folder changed in a and c only.
  const line = [v('d', 'c'), v('c', 'b'), v('b', 'a'), v('a')];
  assert.deepEqual(ids(simplifyHistory(line, new Set(['c', 'a']))), ['c<a', 'a']);
  // Changed only in the first version: one version, no parents.
  assert.deepEqual(ids(simplifyHistory(line, new Set(['a']))), ['a']);
  // A merge whose sides both skip back to the same kept version joins it once.
  const merged = [v('m', 'x', 'y'), v('x', 'a'), v('y', 'a'), v('a')];
  assert.deepEqual(ids(simplifyHistory(merged, new Set(['m', 'a']))), ['m<a', 'a']);
  // Two lines that each changed the folder still meet at their shared kept ancestor.
  const forked = [v('p', 'q'), v('r', 's'), v('q', 'a'), v('s', 'a'), v('a')];
  assert.deepEqual(ids(simplifyHistory(forked, new Set(['p', 'r', 'a']))), ['p<a', 'r<a', 'a']);
  // A parent that was never loaded is passed through: history goes on beyond the list.
  assert.deepEqual(ids(simplifyHistory([v('b', 'a'), v('a', 'older')], new Set(['b']))), ['b<older']);
  assert.ok(layoutGraph(simplifyHistory(forked, new Set(['p', 'r', 'a'])) ));
});
