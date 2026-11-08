import test from 'node:test';
import assert from 'node:assert/strict';
import { ApiError } from '../../src/web/assets/api.js';
import { isRetryable, backoffMs } from '../../src/web/assets/uploadtransfer.js';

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
