// Launch only the supplied offline peer inside the disposable project.
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { McpClient } from "@opencode/core/mcp/client"
import { Environment } from "@opencode/core/environment/index"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { ChildProcessSpawner } from "effect/process"
import { Effect } from "effect"

async function exercise(mode) {
  const command = process.execPath
  const args = [resolve("peer.mjs"), mode]
  const pinned = mode === "pinned"
  const classic = mode === "dual" || mode === "exit"
  const protocol = pinned ? "2026-07-28" : "auto"
  const config = {
    type: "local", command: [command, ...args], protocol, timeout: { startup: pinned ? 2000 : 8000 },
  }
  const action = Effect.gen(function* () {
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
    const connection = yield* McpClient.connect({
      server: "local", directory: process.cwd(), target: { type: "local", command, args, config },
    }).pipe(
      Effect.provideService(Environment.Service, Environment.local(spawner)),
      Effect.provideService(McpClient.ProbeTimeout, 50),
    )
    assert.equal(connection.modern, !classic)
  })
  await Effect.runPromise(action.pipe(
    Effect.scoped, Effect.timeout("18 seconds"), Effect.provide(AppNodeBuilder.build(CrossSpawnSpawner.node)),
  ))
  const rows = readFileSync(mode + ".log", "utf8").trim().split("\n").map(line => JSON.parse(line))
  const final = classic ? "initialize" : "server/discover"
  assert.deepEqual(rows.map(row => row.method),
    pinned || mode === "exit" ? ["server/discover", final] : ["server/discover", "initialize", final])
  assert.notEqual(rows[0].id, rows.at(-1).id)
}
for (const mode of ["slow", "dual", "pinned", "exit"]) {
  try {
    await exercise(mode)
  } catch {
    console.log("startup-" + mode)
    process.exit(1)
  }
}
console.log("complete")
