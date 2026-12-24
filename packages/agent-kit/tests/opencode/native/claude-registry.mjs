// Exercise the installed session registry before any CLI or SDK launch.
import assert from "node:assert/strict"
import { Effect } from "effect"
import { TestClock } from "effect/testing"
import { ClaudeSessions } from "@opencode/core/plugin/provider/claude-agent/claude/sessions"

let stage = "claude-registry"
try {
  const input = JSON.parse(await Bun.stdin.text())
  assert.equal(ClaudeSessions.IDLE_MS, input.idle)
  assert.equal(ClaudeSessions.HANDOVER_MS, input.handover)
  const seen = []
  const run = Effect.gen(function* () {
    const registry = ClaudeSessions.registry()
    const sessions = yield* registry.attach({
      directory: "missing",
      storage: {
        get: key => Effect.sync(() => { seen.push(["get", key]) }),
        remove: key => Effect.sync(() => { seen.push(["remove", key]) }),
        scan: ({ prefix }) => Effect.sync(() => {
          seen.push(["scan", prefix])
          return { entries: [{ key: input.profileKey }] }
        }),
      },
      io: {
        env: () => ({}),
        which: () => "unavailable",
        directoryExists: async path => {
          seen.push(["directory", path])
          return false
        },
      },
    })
    stage = "claude-missing"
    const error = yield* Effect.flip(sessions.run({
      sessionID: input.session,
      connection: { CLAUDE_CONFIG_DIR: input.profile },
      prompt: [{ role: "user", content: [{ type: "text", text: "offline" }] }],
      tools: [], model: "synthetic", emit: () => assert.fail(),
    }))
    assert.match(error.message, /directory.*no longer exists/)
    yield* sessions.idle(input.session)
    yield* sessions.retire(input.session)
    yield* sessions.remove(input.session)
    yield* registry.close()
    // A failed open arms a detached idle timer before evicting its entry.
    // Advance the installed registry's clock to drain that final task.
    yield* TestClock.adjust(input.idle)
  })
  await Effect.runPromise(run.pipe(Effect.scoped, Effect.provide(TestClock.layer()), Effect.timeout("5 seconds")))
  stage = "claude-keys"
  assert.deepEqual(seen, input.events)
} catch {
  console.log(stage)
  process.exit(1)
}
console.log("complete")
