import test from 'node:test';
import assert from 'node:assert/strict';
import { maxZoom, clampWindow, zoomWindow, visibleBars } from '../../src/web/assets/wavemath.js';

test('bars follow the width of the window, not the length of the audio', () => {
  // A short hit with 2000 peaks fills a 500-bar canvas with 500 bars...
  const hit = Array.from({ length: 2000 }, (_, i) => (i % 7) / 7);
  assert.equal(visibleBars(hit, 0, 1, 500).length, 500);
  // ...and so does a long track with 16000 peaks. Same count: the window decides.
  const long = Array.from({ length: 16000 }, (_, i) => (i % 7) / 7);
  assert.equal(visibleBars(long, 0, 1, 500).length, 500);
});

test('there are never more bars than peaks to show', () => {
  const few = [0.2, 0.9, 0.4];
  assert.deepEqual(visibleBars(few, 0, 1, 500), [0.2, 0.9, 0.4]);
  assert.deepEqual(visibleBars([], 0, 1, 500), []);
});

test('a bar is the loudest peak in its slice, so a transient survives', () => {
  const peaks = new Array(1000).fill(0.05);
  peaks[437] = 1;
  const bars = visibleBars(peaks, 0, 1, 100);
  assert.equal(bars.length, 100);
  assert.equal(Math.max(...bars), 1);
  assert.equal(bars.filter((b) => b === 1).length, 1);
  assert.equal(bars[43], 1); // 437 / 10
});

test('zooming shows only the peaks inside the window', () => {
  // Peak i has height i / 1000, so the visible range is easy to read off.
  const peaks = Array.from({ length: 1000 }, (_, i) => i / 1000);
  const bars = visibleBars(peaks, 0.5, 0.1, 100); // peaks 500..600
  assert.equal(bars.length, 100);
  assert.ok(bars[0] >= 0.5 && bars[0] < 0.51);
  assert.ok(bars[99] > 0.59 && bars[99] <= 0.6);
  assert.ok(bars.every((b, i) => i === 0 || b >= bars[i - 1]), 'in order');
});

test('zoom has a limit: about one peak per bar', () => {
  assert.equal(maxZoom(16000, 500), 32);
  assert.equal(maxZoom(200, 500), 1, 'too little data to zoom into');
  assert.equal(maxZoom(0, 500), 1);
  const w = clampWindow(0, 0.0001, 32);
  assert.equal(w.len, 1 / 32);
});

test('a window stays inside the file', () => {
  assert.deepEqual(clampWindow(-0.5, 0.25, 8), { start: 0, len: 0.25 });
  assert.deepEqual(clampWindow(0.9, 0.25, 8), { start: 0.75, len: 0.25 });
  assert.deepEqual(clampWindow(0.3, 5, 8), { start: 0, len: 1 });
});

test('zooming keeps the point under the pointer where it was', () => {
  const win = { start: 0, len: 1 };
  // Zoom in 4x on the point 0.6 of the way through the file, which sits 60% across the canvas.
  const z = zoomWindow(win, 4, 0.6, 0.6, 32);
  assert.equal(z.len, 0.25);
  assert.ok(Math.abs(z.start + 0.6 * z.len - 0.6) < 1e-12);
  // Zoom back out around the same spot: it is still anchored.
  const out = zoomWindow(z, 0.5, 0.6, 0.6, 32);
  assert.equal(out.len, 0.5);
  assert.ok(Math.abs(out.start + 0.6 * out.len - 0.6) < 1e-12);
  // At the edge the window is pushed back inside rather than showing nothing.
  const edge = zoomWindow(win, 4, 1, 0.5, 32);
  assert.equal(edge.start + edge.len, 1);
});
