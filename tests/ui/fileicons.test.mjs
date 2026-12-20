import test from 'node:test';
import assert from 'node:assert/strict';
import { fileIconName, glyphPath } from '../../src/web/assets/fileicons.js';

test('the server kinds and the music files a project holds each get their own icon', () => {
  assert.equal(fileIconName('dir', 'stems'), 'folder');
  assert.equal(fileIconName('audio', 'mix v3.wav'), 'audio');
  assert.equal(fileIconName('other', 'night drive.als'), 'session');
  assert.equal(fileIconName(undefined, 'drums.MID'), 'midi');
  assert.equal(fileIconName('other', 'old takes.zip'), 'archive');
  assert.equal(fileIconName('other', 'credits.rtf'), 'other');
  assert.equal(fileIconName('other', 'README'), 'other');
});

test('a glyph becomes whole-pixel runs, and the checker lights every other cell', () => {
  assert.equal(glyphPath(['##.#'], () => true), 'M0 0h2v1h-2zM3 0h1v1h-1z');
  assert.equal(glyphPath(['oooo', 'oooo'], () => true), 'M0 0h1v1h-1zM2 0h1v1h-1zM1 1h1v1h-1zM3 1h1v1h-1z');
  assert.equal(glyphPath(['####'], (x) => x > 1), 'M2 0h2v1h-2z');
});
