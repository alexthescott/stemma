import test from 'node:test';
import assert from 'node:assert/strict';
import { parseNumber, orderQueue, neighbour, trackKey } from '../../src/web/assets/queue.js';

test('track and disc tags come as "3", "3/12" or junk', () => {
  assert.equal(parseNumber('3'), 3);
  assert.equal(parseNumber('03/12'), 3);
  assert.equal(parseNumber(' 7 '), 7);
  assert.equal(parseNumber('side A'), null);
  assert.equal(parseNumber(undefined), null);
});

test('without tags the order is by name, numbers counted as numbers', () => {
  const items = ['b 10.mp3', 'b 2.mp3', 'a.mp3'].map((path) => ({ path }));
  assert.deepEqual(orderQueue(items).map((i) => i.path), ['a.mp3', 'b 2.mp3', 'b 10.mp3']);
});

test('tags beat names; discs come before tracks; untagged files go last', () => {
  const items = ['a.mp3', 'b.mp3', 'c.mp3', 'd.mp3', 'extra.mp3'].map((path) => ({ path }));
  const tags = new Map([
    ['a.mp3', { track: '2/2', disc: '2/2' }],
    ['b.mp3', { track: '1/2', disc: '2/2' }],
    ['c.mp3', { track: '9/9' }],
    ['d.mp3', { track: '1' }],
  ]);
  assert.deepEqual(orderQueue(items, tags).map((i) => i.path), ['d.mp3', 'c.mp3', 'b.mp3', 'a.mp3', 'extra.mp3']);
});

test('equal tags fall back to the name', () => {
  const items = ['z.mp3', 'y.mp3'].map((path) => ({ path }));
  const tags = new Map([['z.mp3', { track: '1' }], ['y.mp3', { track: '1' }]]);
  assert.deepEqual(orderQueue(items, tags).map((i) => i.path), ['y.mp3', 'z.mp3']);
});

test('neighbour stops at both ends and ignores unknown keys', () => {
  const q = [{ key: 'a' }, { key: 'b' }, { key: 'c' }];
  assert.equal(neighbour(q, 'a', 1).key, 'b');
  assert.equal(neighbour(q, 'a', -1), null);
  assert.equal(neighbour(q, 'c', 1), null);
  assert.equal(neighbour(q, 'zzz', 1), null);
});

test('files with identical content are different tracks, so next never loops back', () => {
  const same = 'abc123';
  const queue = ['01.wav', '02.wav', '03.wav', '04.wav'].map((path) => ({ path, key: trackKey(same, path) }));
  let at = queue[0].key; const seen = [];
  for (let i = 0; i < 3; i++) { at = neighbour(queue, at, 1).key; seen.push(at); }
  assert.deepEqual(seen, queue.slice(1).map((q) => q.key));
  assert.equal(neighbour(queue, queue[3].key, 1), null);
  assert.equal(neighbour(queue, queue[2].key, -1).path, '02.wav');
});
