import test from 'node:test';
import assert from 'node:assert/strict';
import { Tree } from '../../src/web/assets/editmodel.js';
import { summarize } from '../../src/web/assets/fileinfo.js';

const tree = () => new Tree(new Map([
  ['notes.txt', { size: 10 }],
  ['art/cover.png', { size: 100 }],
  ['stems/drums/kick.wav', { size: 1000 }],
  ['stems/bass.wav', { size: 500 }],
]), new Set(['empty', 'stems/empty']));

test('the top level counts every folder, implied ones included', () => {
  // art, stems, stems/drums (implied by files), empty, stems/empty (on their own).
  assert.deepEqual(summarize(tree(), ''), { files: 4, folders: 5, size: 1610 });
});

test('a folder counts what is inside it, not itself', () => {
  assert.deepEqual(summarize(tree(), 'stems'), { files: 2, folders: 2, size: 1500 });
  assert.deepEqual(summarize(tree(), 'art'), { files: 1, folders: 0, size: 100 });
  assert.deepEqual(summarize(tree(), 'empty'), { files: 0, folders: 0, size: 0 });
});

test('a file is one file', () => {
  assert.deepEqual(summarize(tree(), 'stems/bass.wav'), { files: 1, folders: 0, size: 500 });
});

test('a folder name that prefixes a sibling does not count the sibling', () => {
  const t = new Tree(new Map([['a/x', { size: 1 }], ['ab/y', { size: 2 }]]));
  assert.deepEqual(summarize(t, 'a'), { files: 1, folders: 0, size: 1 });
});
