import test from 'node:test';
import assert from 'node:assert/strict';
import { ApiError, get, post } from '../../src/web/assets/api.js';
import { isRetryable, backoffMs, withRetry, finishPart } from '../../src/web/assets/uploadtransfer.js';

globalThis.window ??= { dispatchEvent() {} };

test('dropped connections and server errors are retried', () => {
  assert.ok(isRetryable(new TypeError('Failed to fetch')));
  assert.ok(isRetryable(new ApiError(0, 'offline')));
  assert.ok(isRetryable(new ApiError(500, 'oops')));
  assert.ok(isRetryable(new ApiError(503, 'busy')));
});

test('a refused request is not retried', () => {
  for (const status of [400, 403, 404, 409, 422]) assert.equal(isRetryable(new ApiError(status, 'no')), false, String(status));
});

test('timeouts and throttling only count for requests that carry data', () => {
  for (const status of [408, 429]) {
    assert.equal(isRetryable(new ApiError(status, 'slow')), false);
    assert.equal(isRetryable(new ApiError(status, 'slow'), { throttled: true }), true);
  }
});

test('the wait doubles from one second and stops growing at fifteen', () => {
  assert.deepEqual([1, 2, 3, 4, 5, 6].map(backoffMs), [1000, 2000, 4000, 8000, 15000, 15000]);
});

test('a dropped connection is waited out and the request sent again', async () => {
  let tries = 0;
  const notes = [];
  const result = await withRetry(async () => {
    if (++tries < 3) throw new ApiError(0, 'network error during upload');
    return 'ok';
  }, { onRetry: (t) => notes.push(t) }, { throttled: true }, async () => {});
  assert.equal(result, 'ok');
  assert.equal(tries, 3);
  assert.equal(notes.length, 2, 'the person is told about each wait');
});

test('a refusal is sent once, and a node that never comes back is given up on', async () => {
  let tries = 0;
  await assert.rejects(withRetry(async () => { tries++; throw new ApiError(404, 'gone'); }, { onRetry() {} }, {}, async () => {}), /gone/);
  assert.equal(tries, 1);
  tries = 0;
  await assert.rejects(withRetry(async () => { tries++; throw new ApiError(503, 'down'); }, { onRetry() {} }, {}, async () => {}), /down/);
  assert.equal(tries, 7, 'six retries after the first try');
});

const reply = (status, body) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

async function finishWith(replies) {
  const realFetch = globalThis.fetch;
  let asked = 0;
  globalThis.fetch = async () => { const r = replies[asked++]; if (r instanceof Error) throw r; return r; };
  try { await finishPart('u', 'p', 100, { isAborted: () => false, onRetry() {} }, async () => {}); } finally { globalThis.fetch = realFetch; }
  return asked;
}

test('finishing waits while the server is still storing the file', async () => {
  const busy = () => reply(409, { error: 'still writing', offset: 100 });
  assert.equal(await finishWith([new TypeError('dropped'), ...Array.from({ length: 20 }, busy), reply(200, {})]), 22);
});

test('a part that is gone after a dropped connection is an error, not a finished file', async () => {
  await assert.rejects(finishWith([new TypeError('dropped'), reply(404, { error: 'no such partial upload' })]), /no such/);
  await assert.rejects(finishWith([reply(409, { error: 'arrived different' })]), /different/);
});

test('a slow change is never cut off, a slow read is', async () => {
  const realFetch = globalThis.fetch;
  const realTimeout = globalThis.setTimeout;
  const limits = [];
  globalThis.fetch = async () => reply(200, {});
  globalThis.setTimeout = (fn, ms) => { limits.push(ms); return realTimeout(() => {}, 0); };
  try {
    await post('/api/uploads/u/commit', {});
    assert.deepEqual(limits, []);
    await get('/api/projects');
    await post('/api/login', {});
    assert.deepEqual(limits, [20000, 20000]);
  } finally { globalThis.fetch = realFetch; globalThis.setTimeout = realTimeout; }
});
