// Bind the installed tool to an isolated session tree with no job processes.
import assert from "node:assert/strict"
import { Effect } from "effect"
import { Service as Flags } from "@opencode/core/flag"
import { Service as Jobs } from "@opencode/core/job"
import { Service as Sessions } from "@opencode/core/session"
import { Plugin } from "@opencode/core/tool/plugin/cancel"

const input = JSON.parse(await Bun.stdin.text())
const stopped = []
let tool
const session = {
  get: id => Effect.succeed(input.children.find(row => row.id === id)),
  active: Effect.succeed(new Set()),
  inbox: id => Effect.succeed(id === input.caller ? input.inbox : []),
  list: () => Effect.succeed({ data: [] }),
}
const jobs = {
  backgroundJobs: Effect.succeed(input.jobs),
  runningBackground: Effect.succeed([]),
  get: () => Effect.succeed(undefined),
  cancel: (id, options) => Effect.sync(() => {
    stopped.push([id, options.quiet])
    return { quiet: true }
  }),
}
const ctx = { tool: { transform: edit => Effect.sync(() => {
  edit({ add(item) { tool = item } })
}) } }
await Effect.runPromise(Effect.gen(function* () {
  yield* Plugin.effect(ctx)
  assert.equal(tool.name, "cancel")
  assert.equal(tool.options.codemode, false)
  const { output } = yield* tool.execute({ ids: input.ids }, { sessionID: input.caller })
  const lines = output.split("\n")
  const unique = Array.from(new Set(input.ids))
  assert.equal(lines.length, unique.length)
  assert.deepEqual(lines.map((line, i) => {
    assert(line.includes(unique[i]))
    if (line.startsWith("Cancelled ")) return "cancelled"
    if (line.endsWith("finished.")) return "finished"
    if (line.endsWith("idle.")) return "idle"
    assert(line.startsWith("No running"))
    return "missing"
  }), input.expected)
  assert.deepEqual(stopped, [["job_active", true]])
}).pipe(
  Effect.provideService(Jobs, jobs),
  Effect.provideService(Sessions, session),
  Effect.provideService(Flags, { current: () => ({ full_codemode: { enabled: true } }) }),
  Effect.scoped,
))
console.log("complete")
