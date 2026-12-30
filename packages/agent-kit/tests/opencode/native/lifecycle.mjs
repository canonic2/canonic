// Use the installed lifecycle and compare its complete storage projection.
import assert from "node:assert/strict"
import { Result, DateTime, Cron, Option } from "effect"
import { calendar } from "./calendar.mjs"
import { AutomationLifecycle as L } from "@opencode/core/automation/lifecycle"

const { timers, watches } = JSON.parse(await Bun.stdin.text())
function compare(record, expected) {
  assert.deepEqual(L.encode(record), expected)
  return record
}
function reopen(row) {
  const decoded = L.decode(row)
  assert(Result.isSuccess(decoded))
  return compare(decoded.success, row)
}
function defer(record, now, retry, expected) {
  return compare(L.defer(record, record.history.runCount, retry, { lastOutcome: "disabled" }, now), expected)
}

const timer = reopen(timers[0])
const scheduled = L.claim(timer, L.ScheduledRun.make({ now: 160000 }))
assert.equal(160000 - scheduled.due, L.LATE_AFTER)
const fired = compare(L.settle(timer, scheduled, {
  ended: 161011, ran: 160000, updated: 161011, state: { count: 1 }, failures: "reset",
  note: { lastOutcome: "late", lastOutput: "observed" },
}), timers[1])
const paused = compare(L.pause(fired, 161500), timers[2])
const active = compare(L.resume(paused, 162500), timers[3])
const manual = L.claim(active, L.ManualRun.make({}))
const delivered = compare(L.settle(active, manual, {
  ended: 162600, ran: 162600, updated: 162600, state: null, note: { lastOutcome: "fired" },
}), timers[4])
const deferred = defer(delivered, 162900, 170000, timers[5])
assert.equal(L.claim(deferred, L.ScheduledRun.make({ now: 163000 })), undefined)
const watch = reopen(watches[0])
const event = L.claim(watch, L.EventRun.make({ cursor: "p1" }))
const advanced = compare(L.settle(watch, event, { ended: 11 }), watches[1])
const waiting = compare(L.pause(advanced, 12), watches[2])
const connected = compare(L.resume(waiting, 15), watches[3])
const retry = defer(connected, 16, 17, watches[4])
compare(L.expire(retry, 1000), watches[5])
const clock = calendar({ DateTime, Cron, Option, Result, lifecycle: L })
const zone = "America/Toronto"
const now = Date.parse("2028-01-01T00:00:00Z")
const iso = text => new Date(clock.time(text, zone, now)).toISOString()
for (const input of ["2028-02-29T09:00", "2028-02-29T09:00-0500", "2028-02-29 14:00:00Z"]) {
  assert.equal(iso(input), "2028-02-29T14:00:00.000Z")
}
assert.equal(iso("2028-07-30 09:30:15.12398"), "2028-07-30T13:30:15.123Z")
for (const value of ["2029-02-29T12:00Z", "2028-02-29T12:00-01:60", "2028-01-02 14:30:00 Z",
  "2028-02-29T24:00", "2028-02-29", "last Friday", "in 0 seconds"]) {
  assert.throws(() => iso(value), RangeError)
}
const at = { trigger: { type: "at", at: "in 3 minutes" }, expires: "in 4 minutes" }
assert.equal(clock.resolve(at, now, zone).trigger.at, "2028-01-01T00:03:00.000Z")
assert.equal(at.trigger.at, "in 3 minutes")
const repeat = { trigger: { type: "every", every: "15 seconds" }, action: { type: "code" }, timeout: "1 minute" }
assert.equal(clock.resolve(repeat, now, zone, 15000).timeoutMs, 60000)
assert.throws(() => clock.resolve(repeat, now, zone, 60000), RangeError)
assert.equal(clock.following(repeat.trigger, zone, now, now + 16000), now + 30000)
assert.equal(clock.following({ type: "cron", cron: "0 9 * * *" }, zone, now, now), now + 14 * 3600000)
console.log("complete")
