import test from 'node:test';
import assert from 'node:assert/strict';
import { windowsProblem, fixComponent, planNames, isJunk } from '../../src/web/assets/names.js';

test('detects what Windows rejects', () => {
  for (const bad of ['a|b', 'what?', 'a:b', 'x*', 'trail.', 'trail ', 'CON', 'con.txt', 'Nul', 'COM3.wav', '。.・゜✭・.・✫・゜・。.']) {
    assert.ok(windowsProblem(bad), bad);
  }
  for (const ok of ['song.wav', 'Kick 01.wav', '.hidden', 'X♫X', 'ǫᴎoꙄ i⅃.mid', 'console.txt', 'a.b.c', 'communication']) {
    assert.equal(windowsProblem(ok), null, ok);
  }
});

test('fixes always produce valid names', () => {
  for (const bad of ['a|b', 'what?', 'trail.', 'trail. . ', 'CON', 'con.txt', '...', '|', 'a\u0001b']) {
    const f = fixComponent(bad);
    assert.equal(windowsProblem(f), null, `${bad} -> ${f}`);
    assert.ok(f.length > 0);
  }
  assert.equal(fixComponent('a|b'), 'a_b');
  assert.equal(fixComponent('trail.'), 'trail');
  assert.equal(fixComponent('con.txt'), '_con.txt');
});

test('plans the real-world case: trailing-dot folder and a pipe in a file name', () => {
  const dir = 'Others/7G/A. G. Data/。.・゜✭・.・✫・゜・。.';
  const items = [
    { path: `${dir}/FM ANGEL_0.wav` },
    { path: `${dir}/X♫X/Blood Shred.wav` },
    { path: 'Others/7G/A. G. Data/MIDI/ǫᴎoꙄ |i⅃.mid' },
    { path: 'Session/song.als' },
  ];
  const { bad, renames, fixed } = planNames(items);
  assert.equal(bad.length, 3);
  assert.equal(fixed.has('Session/song.als'), false);
  assert.equal(fixed.get(`${dir}/FM ANGEL_0.wav`), 'Others/7G/A. G. Data/。.・゜✭・.・✫・゜・。/FM ANGEL_0.wav');
  assert.equal(fixed.get(`${dir}/X♫X/Blood Shred.wav`), 'Others/7G/A. G. Data/。.・゜✭・.・✫・゜・。/X♫X/Blood Shred.wav');
  assert.equal(fixed.get('Others/7G/A. G. Data/MIDI/ǫᴎoꙄ |i⅃.mid'), 'Others/7G/A. G. Data/MIDI/ǫᴎoꙄ _i⅃.mid');
  // One rename entry per bad name, with how many files sit under it.
  const folder = renames.find((r) => r.from === dir);
  assert.equal(folder.files, 2);
  assert.equal(renames.length, 2);
  for (const safe of fixed.values()) for (const part of safe.split('/')) assert.equal(windowsProblem(part), null);
});

test('renames never collide with existing or other renamed files', () => {
  const items = [{ path: 'a/x_.wav' }, { path: 'a/x|.wav' }, { path: 'a/X?.wav' }, { path: 'a/x_ (2).wav' }];
  const { fixed } = planNames(items);
  const finals = [...items.filter((i) => !fixed.has(i.path)).map((i) => i.path), ...fixed.values()];
  assert.equal(new Set(finals.map((p) => p.toLowerCase())).size, finals.length, finals.join(' | '));
});

test('clean uploads need no plan', () => {
  const { bad, renames, fixed } = planNames([{ path: 'a/b.wav' }, { path: 'c.txt' }]);
  assert.deepEqual([bad.length, renames.length, fixed.size], [0, 0, 0]);
});

test('junk the server ignores is left alone, never renamed', () => {
  const items = [
    { path: 'Proj/Icon\r' },
    { path: 'Proj/._weird|name' },
    { path: 'Proj/Backup/take?1.als' },
    { path: 'Proj/scratch|1.tmp' },
    { path: 'Proj/real|name.wav' },
  ];
  assert.ok(items.slice(0, 4).every((i) => isJunk(i.path)));
  assert.ok(!isJunk('Proj/Backup'), 'a *file* named Backup is not the autosave folder');
  const { bad, fixed } = planNames(items);
  assert.deepEqual(bad.map((i) => i.path), ['Proj/real|name.wav']);
  assert.equal(fixed.get('Proj/real|name.wav'), 'Proj/real_name.wav');
  assert.equal(fixed.has('Proj/Icon\r'), false);
});
