// Compare the installed plugin with the Rust calls using in-memory services.
import assert from "node:assert/strict"
import { DateTime, Effect, Result, Schema, Stream } from "effect"
import { CodeMode, Tool } from "@opencode/codemode"
import { prepare } from "@opencode/core/codemode/tool"
import { execute, inspect } from "./automation.mjs"
import { Service as Config } from "@opencode/core/config"
import { Service as Environment, localID } from "@opencode/core/environment/index"
import { Service as Sessions } from "@opencode/core/session"
import { Service as Automations } from "@opencode/core/automation"
import { Plugin } from "@opencode/core/tool/plugin/automation"

const { session, record, cases } = JSON.parse(await Bun.stdin.text())
const tools = new Map()
const caller = { sessionID: session.id, agent: "build", messageID: "msg_fixture", id: "call" }
const ctx = {
  event: { subscribe: () => Stream.empty },
  command: { reload: () => Effect.void, transform: edit => Effect.sync(() => {
    edit({ add(command) { assert.equal(command.name, "automation") } })
  }) },
  tool: { reload: () => Effect.void, transform: edit => Effect.sync(() => {
    edit({
      namespace(item) { assert.equal(item.name, "automation") },
      add(tool) { tools.set(tool.name, tool) },
    })
  }) },
}
const info = { ...record, nextDueAt: DateTime.makeUnsafe(record.nextDueAt) }
const verifyScope = scope => assert.deepEqual(scope, { projectID: session.projectID })
let received
const apply = (request, invocation) => Effect.sync(() => {
  assert.equal(invocation.sessionID, session.id)
  received = request
  return info
})
const byId = id => Effect.sync(() => {
  received = { id }
  return info
})
const service = {
  enabled: path => Effect.succeed(path === session.location.directory),
  get: (id, scope) => Effect.sync(() => {
    verifyScope(scope)
    assert.equal(id, record.id)
    return info
  }),
  list: scope => Effect.sync(() => {
    verifyScope(scope)
    received = {}
    return [info]
  }),
  create: apply,
  update: apply,
  pause: byId,
  resume: byId,
  remove: byId,
}
await Effect.runPromise(Effect.gen(function* () {
  yield* Plugin.effect(ctx)
  assert.equal(tools.size, cases.length)
  for (const test of cases) {
    received = undefined
    const tool = tools.get(test.name)
    assert.equal(tool.options.namespace, "automation")
    assert.equal(tool.options.codemode.idempotent ?? false, test.idempotent)
    const args = Schema.decodeUnknownSync(tool.input)(test.input)
    const { output } = yield* tool.execute(args, caller)
    assert.deepEqual(received, test.bound)
    const actual = JSON.parse(JSON.stringify(output))
    if (test.name === "list") {
      assert.equal(new Date(actual.now).toISOString(), actual.now)
      actual.now = test.view.now
    }
    assert.deepEqual(actual, test.view)
  }
}).pipe(
  Effect.provideService(Automations, service),
  Effect.provideService(Sessions, { get: id => Effect.sync(() => {
    assert.equal(id, session.id)
    return session
  }) }),
  Effect.provideService(Environment, { id: localID }),
  Effect.provideService(Config, { entries: () => Effect.succeed([]) }),
  Effect.scoped,
))

const scan = { CodeMode, Result, prepare }
const code = "const count = await tools.local.size({}); return {state: input.state + count, done: runs > 0, send: {prompt: event.data.text}}"
assert.deepEqual(inspect(scan, code).tools, ["local.size"])
for (const invalid of ["tools[name]({})", "const t = tools; t.x({})"]) {
  assert.throws(() => inspect(scan, invalid), { reason: "source" })
}
for (const path of ["automation.create", "automation.update", "automation.delete",
  "automation.pause", "automation.resume", "opencode.session.move"]) {
  assert.throws(() => inspect(scan, "tools." + path + "({})"), { reason: "forbidden" })
}
const access = inspect(scan, "await fetch('https://example.com'); await Bun.file('name').text()")
assert.deepEqual(access.uses.map(use => use.global).sort(), ["Bun", "fetch"])
let calls = 0
const size = Tool.make({
  description: "fixture", input: Schema.Struct({}), output: Schema.Number,
  execute: () => Effect.sync(() => ++calls),
})
const context = { state: 3, now: 1, args: null, runs: 2, event: { id: "row", timestamp: "2025-01-01T00:00:00Z", data: { text: "notice" } } }
const invocation = { code, operation: "sample", bindings: { ...context, input: context, sessionID: session.id } }
const settings = {
  ...scan, scope: session.id, revision: "v1", run: Effect.runPromise,
  current: () => true, limits: { timeoutMs: 8000, maxToolCalls: 2 },
  resolve: path => path === "local.size" ? { tool: size, action: "read" } : undefined,
  authorize: review => {
    assert.deepEqual(review.actions, ["execute", "read"])
    assert.deepEqual(review.tools, ["local.size"])
    assert.deepEqual(review.bindings, invocation.bindings)
    return true
  },
}
await assert.rejects(execute({ ...settings, resolve: () => undefined }, invocation), { reason: "unavailable" })
await assert.rejects(execute({ ...settings, authorize: () => false }, invocation), { reason: "declined" })
let live = true
await assert.rejects(execute({ ...settings, current: () => live, authorize: () => {
  live = false
  return true
} }, invocation), { reason: "revoked" })
assert.equal(calls, 0)
const result = await execute(settings, invocation)
assert.deepEqual(JSON.parse(JSON.stringify(result.value)), { state: 4, done: true, send: { prompt: "notice" } })
assert.equal(calls, 1)
console.log("complete")
