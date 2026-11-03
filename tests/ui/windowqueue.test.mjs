import test from 'node:test';
import assert from 'node:assert/strict';
import { WindowLoader } from '../../src/web/assets/windowqueue.js';

// A load function whose requests the test finishes by hand.
function harness(opts = {}) {
  const started = [];   // keys, in the order they began
  const pending = new Map();
  let live = 0, peakLive = 0;
  const load = (ctx, signal) => new Promise((resolve, reject) => {
    started.push(ctx.key);
    live++; peakLive = Math.max(peakLive, live);
    const done = () => { live--; };
    signal.addEventListener('abort', () => { done(); reject(new DOMException('aborted', 'AbortError')); });
    pending.set(ctx.key, {
      ok: (v) => { done(); resolve(v ?? `v:${ctx.key}`); },
      fail: () => { done(); reject(new Error('boom')); },
    });
  });
  const loader = new WindowLoader({ load, ...opts });
  const want = (spec) => loader.setWanted(spec.map(([key, distance]) => ({ key, ctx: { key }, distance })));
  const tick = () => new Promise((r) => setImmediate(r));
  return { loader, want, started, pending, tick, live: () => live, peakLive: () => peakLive };
}

test('only a couple of requests run at once, nearest first', async () => {
  const t = harness({ concurrency: 2 });
  t.want([['far', 900], ['mid', 300], ['near', 10], ['next', 50]]);
  assert.deepEqual(t.started, ['near', 'next']);
  t.pending.get('near').ok();
  await t.tick();
  assert.deepEqual(t.started, ['near', 'next', 'mid'], 'the next nearest starts as one finishes');
  assert.equal(t.peakLive(), 2);
});

test('finished results are kept and never loaded twice', async () => {
  const t = harness();
  t.want([['a', 1]]);
  t.pending.get('a').ok('wave-a');
  await t.tick();
  assert.equal(t.loader.peek('a'), 'wave-a');
  t.want([['a', 5], ['b', 1]]);
  assert.deepEqual(t.started, ['a', 'b'], 'a is not fetched again');
});

test('what scrolls out of the window is cancelled and not cached', async () => {
  const t = harness({ concurrency: 2 });
  t.want([['a', 1], ['b', 2]]);
  assert.equal(t.live(), 2);
  // Scrolled away: neither is wanted any more.
  t.want([['c', 1]]);
  await t.tick();
  assert.equal(t.live(), 1, 'a and b were aborted; only c is running');
  assert.equal(t.loader.peek('a'), undefined);
  assert.equal(t.loader.peek('b'), undefined);
  // An aborted request that "finishes" later cannot sneak into the cache.
  t.pending.get('a').ok('late');
  await t.tick();
  assert.equal(t.loader.peek('a'), undefined);
});

test('a failure is not retried while the window stays on it', async () => {
  const t = harness();
  t.want([['bad', 1]]);
  t.pending.get('bad').fail();
  await t.tick();
  t.want([['bad', 1]]);
  t.want([['bad', 2]]);
  assert.deepEqual(t.started, ['bad']);
});

test('the cache stays within capacity and keeps what the window wants', async () => {
  const t = harness({ concurrency: 4, capacity: 3 });
  for (const k of ['a', 'b', 'c', 'd']) {
    t.want([[k, 1]]);
    t.pending.get(k).ok();
    await t.tick();
  }
  const kept = ['a', 'b', 'c', 'd'].filter((k) => t.loader.peek(k) !== undefined);
  assert.equal(kept.length, 3);
  assert.deepEqual(kept, ['b', 'c', 'd'], 'the oldest went');
  // What the window wants is never the one evicted.
  t.want([['b', 1]]);
  t.loader.remember('e', 1);
  t.loader.remember('f', 1);
  assert.notEqual(t.loader.peek('b'), undefined);
});

test('scrolling through a thousand items stays bounded', async () => {
  const t = harness({ concurrency: 2, capacity: 48 });
  const all = Array.from({ length: 1000 }, (_, i) => `s${i}`);
  // A window of 40 rows slides down the list, a few rows at a time, finishing some requests as it goes.
  for (let top = 0; top + 40 <= 1000; top += 7) {
    t.want(all.slice(top, top + 40).map((k, i) => [k, Math.abs(i - 20)]));
    for (const [k, p] of [...t.pending]) {
      if (t.loader.inflight.has(k)) { p.ok(); t.pending.delete(k); }
    }
    await t.tick();
    assert.ok(t.live() <= 2, 'never more than two in flight');
    assert.ok(t.loader.cache.size <= 48, 'cache is bounded');
  }
  assert.ok(t.started.length < 1000, `${t.started.length} loads started for 1000 rows, not all of them`);
  assert.ok(t.peakLive() <= 2);
});

test('stop cancels everything and forgets the window', async () => {
  const t = harness({ concurrency: 2 });
  t.want([['a', 1], ['b', 2], ['c', 3]]);
  t.loader.stop();
  await t.tick();
  assert.equal(t.live(), 0);
  t.pending.get('a')?.ok();
  await t.tick();
  assert.equal(t.loader.peek('a'), undefined);
  assert.deepEqual(t.started, ['a', 'b'], 'nothing new starts after stop');
});
