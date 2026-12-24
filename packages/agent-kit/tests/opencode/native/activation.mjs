// One isolated SDK process. The first call waits until its replacement
// has received a distinct call. No timer controls the ordering.
import { appendFileSync } from "node:fs"
import { Plugin } from "@opencode/plugin/effect"
import { Effect } from "effect"
import definition from "./rpc.mjs"

const mark = value => appendFileSync("activations", value + "\n")
const held = Promise.withResolvers()

export function revision(version) {
  const tail = version === "tail"
  return Plugin.define({
    id: tail ? "last" : "notes",
    effect: ctx => Effect.gen(function* () {
      mark("+" + version)
      if (version === "broken") return yield* Effect.die(Error("rejected test revision"))
      yield* Effect.addFinalizer(() => Effect.sync(() => mark("-" + version)))
      if (tail) return
      yield* ctx.rpc.register(definition, {
        lookup: ({ name }) => Effect.gen(function* () {
          if (name === "hold") {
            mark("held")
            yield* Effect.promise(() => held.promise)
          } else if (name === "release") {
            held.resolve()
          }
          return { name: version }
        })
      })
    }).pipe(Effect.orDie)
  })
}
