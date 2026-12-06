import { test } from 'node:test';
import assert from 'node:assert/strict';
import { asciiBar, describeCheck } from '../../src/web/assets/jobs.js';
import { ago } from '../../src/web/assets/ago.js';
import { plural } from '../../src/web/assets/dom.js';
import { fmtBytes } from '../../src/web/assets/dom.js';

test('sizes read the way drives are sold, so a 500 GB limit says 500 GB', () => {
  assert.equal(fmtBytes(500e9), '500 GB');
  assert.equal(fmtBytes(1.5e6), '1.5 MB');
  assert.equal(fmtBytes(999), '999 B');
  assert.equal(fmtBytes(0), '0 B');
});

test('the bar is a fixed width and clamps nonsense', () => {
  assert.equal(asciiBar(0, 10), '\u2591'.repeat(10));
  assert.equal(asciiBar(1, 10), '\u2588'.repeat(10));
  assert.equal(asciiBar(0.5, 10).length, 10);
  assert.equal(asciiBar(7, 10), '\u2588'.repeat(10), 'over 100% still fits');
  assert.equal(asciiBar(-1, 10), '\u2591'.repeat(10));
  assert.equal(asciiBar(NaN, 10), '\u2591'.repeat(10));
});

test('times are said plainly', () => {
  const now = 1_000_000;
  assert.equal(ago(null, now), 'never');
  assert.equal(ago(now - 10, now), 'just now');
  assert.equal(ago(now - 600, now), '10 min ago');
  assert.equal(ago(now - 7200, now), '2 h ago');
  assert.equal(ago(now - 3 * 86400, now), '3 d ago');
});

test('a check result becomes one sentence per project, and "nothing new" is recognised', () => {
  const rows = describeCheck({ projects: [
    { project: 'Sketches', new_project: true, snapshots: 2, chunks: 5, est_bytes: 3.1e6, lines: [{ line: 'main', change: 'new' }] },
    { project: 'Album', new_project: false, snapshots: 0, chunks: 0, est_bytes: 0, lines: [{ line: 'main', change: 'same' }] },
    { project: 'Demo', new_project: false, snapshots: 1, chunks: 1, est_bytes: 1000, lines: [{ line: 'main', change: 'updated' }, { line: 'alt', change: 'same' }] },
  ] }, fmtBytes);
  assert.match(rows[0].text, /new to you/);
  assert.match(rows[0].text, /2 versions/);
  assert.match(rows[0].text, /about 3\.1 MB/);
  assert.equal(rows[1].nothing, true);
  assert.equal(rows[1].text, 'nothing new');
  assert.equal(rows[2].nothing, false);
  assert.deepEqual(rows[2].lines, ['main (updated)'], 'only what changed is listed');
});

test('plural', () => {
  assert.equal(plural(1, 'version'), '1 version');
  assert.equal(plural(0, 'version'), '0 versions');
});
