// Compare the installed plugin transform, updates and probe gates. No CLI
// adapter, account, filesystem store or network service is attached.
import assert from "node:assert/strict"
import { Deferred, Effect, Stream } from "effect"
import { ClaudeProvider } from "@opencode/core/plugin/provider/claude-agent/provider"
import { ClaudeProbe } from "@opencode/core/plugin/provider/claude-agent/claude/probe"

let stage = "claude-version"
const plain = value => JSON.parse(JSON.stringify(value))

function compare(input) {
  return Effect.gen(function* () {
    const { binding, events, catalog, stamp } = input
    const finished = yield* Deferred.make()
    let stored = input.saved
    let writes = 0
    let reloads = 0
    let refreshes = 0
    let transform
    const ctx = {
      integration: { connection: { active: () => Effect.succeed(binding ?? undefined) } },
      storage: {
        get: key => Effect.sync(() => {
          assert.equal(key, "models")
          return stored
        }),
        set: (key, value) => Effect.sync(() => {
          assert.equal(key, "models")
          stored = plain(value)
          writes++
        }),
      },
      provider: {
        get: () => Effect.succeed({ data: { settings: {} } }),
        transform: fn => Effect.sync(() => { transform = fn }),
        reload: () => Effect.sync(() => { reloads++ }),
      },
    }
    const status = {
      updates: Stream.concat(Stream.fromIterable(events), Stream.fromEffectDrain(Deferred.succeed(finished, true))),
      refresh: () => Effect.sync(() => { refreshes++ }),
    }
    const io = {
      env: () => input.endpoint ? { ANTHROPIC_BASE_URL: "https://example.invalid" } : {},
      which: () => "synthetic",
      stamp: async () => stamp,
    }
    stage = "claude-events"
    yield* ClaudeProvider.register(ctx, status, io)
    yield* Deferred.await(finished)
    yield* Effect.yieldNow
    assert.deepEqual([writes, reloads, refreshes], input.actions)
    assert.deepEqual(stored, input.snapshot)
    stage = "claude-inventory"
    let projected
    transform({
      get: source => ({ models: new Map(Object.entries(catalog[source] ?? {})) }),
      add: ({ models, ...provider }) => {
        projected = plain({ providers: [provider], models, active: binding ? [ClaudeProvider.ID] : [] })
      },
    })
    assert.deepEqual(projected, input.inventory)
  })
}

try {
  const input = JSON.parse(await Bun.stdin.text())
  for (const [version, allowed, windows] of input.versions) {
    assert.equal(!ClaudeProbe.versionError(version), allowed)
    assert.equal(ClaudeProbe.supportsContext(version), windows)
  }
  for (const test of input.cases) {
    await Effect.runPromise(compare(test).pipe(Effect.scoped, Effect.timeout("5 seconds")))
  }
} catch {
  console.log(stage)
  process.exit(1)
}
console.log("complete")
