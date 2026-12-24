import assert from 'node:assert/strict';
import test from 'node:test';

import { followRun } from './github.mjs';

const reply = (status, { body = '{}', headers = {} } = {}) => ({
  ok: status === 200, head: `HTTP/2.0 ${status} Status`, headers: new Headers(headers), body, error: `HTTP ${status}`,
});
const running = reply(200, { body: '{"status":"in_progress"}' });
const done = reply(200, { body: '{"status":"completed","conclusion":"success"}' });

/** Follows a run through `replies`, repeating the last one; counts the waits. */
function follow(...replies) {
  const waits = [];
  const read = () => (replies.length > 1 ? replies.shift() : replies[0]);
  return { waits, result: () => followRun(4242, { read, wait: delay => waits.push(delay) }) };
}

test('a run GitHub does not show yet is waited for', () => {
  const run = follow(reply(404), reply(404), running, done);
  assert.equal(run.result().conclusion, 'success');
  assert.deepEqual(run.waits, [30000, 30000, 30000]);
});

test('a run that stays missing fails after a bounded wait', () => {
  const run = follow(reply(404));
  assert.throws(run.result, /Cannot monitor run 4242: HTTP 404/);
  assert.equal(run.waits.length, 4);
  // A rate limit on the last allowed read postpones the failure, no more.
  const limited = reply(404, { headers: { 'retry-after': '65' } });
  const late = follow(reply(404), reply(404), reply(404), reply(404), limited, reply(404));
  assert.throws(late.result, /HTTP 404/);
  assert.equal(late.waits.length, 5);
});

test('rate limits are waited out and other failures stop at once', () => {
  const limited = follow(reply(429), reply(403, { headers: { 'retry-after': '65' } }), done);
  assert.equal(limited.result().status, 'completed');
  assert.deepEqual(limited.waits, [30000, 65000]);
  const refused = follow(reply(401));
  assert.throws(refused.result, /HTTP 401/);
  assert.equal(refused.waits.length, 0);
});
