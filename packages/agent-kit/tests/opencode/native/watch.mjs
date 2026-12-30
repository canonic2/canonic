// Exercise compiled watch planning and policy transforms in a private directory.
import assert from "node:assert/strict"
import { realpathSync } from "node:fs"
import { Effect, Stream } from "effect"
import { FSUtil } from "@opencode/util/fs-util"
import { ConfigWatch } from "@opencode/core/config/watch"
import { Plugin } from "@opencode/core/config/plugin/policy"
import { Service as Bus } from "@opencode/core/bus"
import { Service as Config } from "@opencode/core/config"
import { Service as Credential } from "@opencode/core/credential"
import { Service as WebSearch } from "@opencode/core/websearch"

const { files, cases } = JSON.parse(await Bun.stdin.text())
const references = new Set(files.references)
const real = await Effect.runPromise(ConfigWatch.targets(references).pipe(
  Effect.provideService(FSUtil.Service, { realPath: file => Effect.sync(() => realpathSync(file)) }),
))
assert.deepEqual(real, files.targets)
const matches = ConfigWatch.inputs(files.sources, references, real)
for (const [file, expected] of files.events) assert.equal(matches(file), expected)
const selected = ConfigWatch.plan(files.sources, [...references, ...real])
const watches = Array.from(selected.values(), ({ ignore, ...rest }) => rest)
assert.deepEqual(new Set(watches), new Set(files.selected))

const channel = { reload: () => Effect.void, transform: () => Effect.void }
const events = { subscribe: () => Stream.empty }
let documents = []
let filter
const ctx = {
  event: events,
  provider: channel,
  skill: channel,
  mcp: { ...channel, transform: apply => Effect.sync(() => { filter = apply }) },
}
await Effect.runPromise(Effect.gen(function* () {
  yield* Plugin.effect(ctx)
  for (const { info, names } of cases) {
    // The MCP observer runs first. The policy observer has not seen this event.
    documents = [{ type: "document", info }]
    const servers = new Map(Object.entries(info.mcp.servers))
    filter({ list: () => Array.from(servers), remove: name => servers.delete(name) })
    assert.deepEqual(Array.from(servers.keys()).sort(), names.sort())
  }
}).pipe(
  Effect.provideService(Config, { entries: () => Effect.sync(() => documents) }),
  Effect.provideService(Credential, { all: () => Effect.succeed([]) }),
  Effect.provideService(WebSearch, channel),
  Effect.provideService(Bus, events),
  Effect.scoped,
))
console.log("complete")
