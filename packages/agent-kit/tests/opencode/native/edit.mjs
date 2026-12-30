// Use the installed plugin for the behavior shared with the pinned release.
// No writes are permitted in this conflict-only comparison.
import assert from "node:assert/strict"
import path from "node:path"
import { Effect } from "effect"
import { Plugin } from "@opencode/core/tool/plugin/edit"
import { Service as Mutations } from "@opencode/core/file-mutation"
import { Service as Writes } from "@opencode/core/file-write"
import { Service as Permissions } from "@opencode/core/permission"
import { Service as Flags } from "@opencode/core/flag"

const cases = JSON.parse(await Bun.stdin.text())
const invocation = { sessionID: "ses_edit", agent: "build", messageID: "msg_edit", id: "edit-1" }
let tool, current, authorized, reads
const files = {
  read: file => Effect.sync(() => {
    assert.equal(file, path.resolve("file"))
    return { bytes: new TextEncoder().encode(current.source) }
  }),
}
const writes = {
  target: file => Effect.succeed({ absolute: path.resolve(file), resource: file, environment: { path, files } }),
  authorize: () => Effect.sync(() => { authorized = true }),
  commit() { assert.fail("unexpected write") },
}
const permissions = {
  allows: request => Effect.sync(() => {
    assert(authorized)
    assert.equal(request.action, "read")
    assert.deepEqual(request.resources, ["file"])
    reads++
    return current.allow
  }),
}
const registry = { transform: install => Effect.sync(() => {
  install({ add(item) { tool = item } })
}) }
await Effect.runPromise(Effect.gen(function* () {
  yield* Plugin.effect({ tool: registry })
  for (const test of cases) {
    current = test
    authorized = false
    reads = 0
    const failure = yield* Effect.flip(tool.execute(test.input, invocation))
    assert(authorized)
    const [summary, detail] = failure.message.split("\n\n")
    if (test.count) {
      assert(summary.includes(`${test.count} matches`))
    } else {
      assert.equal(reads, 1)
      assert(summary.includes("oldString"))
    }
    if (!test.hint) assert.equal(detail, undefined)
    else if (test.hint === "present") assert(detail.includes("already"))
    else assert.deepEqual(detail.split("\n").slice(1), test.hint)
  }
}).pipe(
  Effect.provideService(Flags, { current: () => ({ full_codemode: { enabled: false } }) }),
  Effect.provideService(Mutations, { withLock: () => effect => effect }),
  Effect.provideService(Writes, writes),
  Effect.provideService(Permissions, permissions),
  Effect.scoped,
))
console.log("complete")
