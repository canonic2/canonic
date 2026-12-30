// No worker is started. Record binding changes and isolate file operations
// in the native memory driver.
import { makeMemoryDriver } from "@opencode/core/environment/memory"
import { WorkspaceDriver } from "@opencode/sdk/effect"
import { Effect } from "effect"
import { appendFileSync } from "node:fs"

const fixture = WorkspaceDriver.make({
  create({ workspaceID }) {
    return Effect.sync(() => {
      appendFileSync("provisioned", workspaceID + "\n")
      return { binding: { resource: workspaceID } }
    })
  },
  connect() { return Effect.die(Error("unexpected connection")) },
  suspendForIdle() { return Effect.die(Error("no idle resource")) },
  destroy({ workspaceID, binding }) {
    return Effect.sync(() => {
      if (binding?.resource !== "new") throw Error("wrong resource")
      appendFileSync("destroyed", workspaceID + "\n")
    })
  }
})

const files = WorkspaceDriver.make({
  options: { home: Effect.succeed("/home/demo") },
  create({ workspaceID }) {
    return Effect.succeed({ binding: { resource: workspaceID } })
  },
  connect({ workspaceID, binding }) {
    return Effect.gen(function* () {
      if (binding.resource !== workspaceID) throw Error("wrong resource")
      const driver = makeMemoryDriver()
      yield* driver.overrides.write("/home/demo/out/a + b.bin", Uint8Array.of(0, 42, 255))
      yield* driver.overrides.mkdir("/home/demo/out/sub")
      return driver
    })
  },
  suspendForIdle() { return Effect.void },
  destroy() { return Effect.void }
})

export default { fixture, other: fixture, files }
