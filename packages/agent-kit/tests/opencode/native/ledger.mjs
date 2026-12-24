// An Effect service in the same location as the Promise plugin.
import { appendFile } from "node:fs/promises"
import { Plugin } from "@opencode/plugin/effect"
import { Rpc } from "@opencode/plugin/rpc"
import { Effect } from "effect"
import definition from "./rpc.mjs"

export const ledger = Rpc.define({ ...definition, id: "ledger" })

export default Plugin.define({
  id: ledger.id,
  effect: ctx => Effect.gen(function* () {
    yield* Effect.addFinalizer(() => Effect.promise(() => appendFile("ledger-closed", "x")))
    const store = ctx.storage
    const prefix = "records/"
    yield* ctx.rpc.register(ledger, {
      lookup: ({ name }) => Effect.gen(function* () {
        const saved = yield* store.get(prefix + "a")
        if (saved !== undefined && saved !== name) throw new Error("foreign value")
        yield* store.set(prefix + "a", name)
        yield* store.set(prefix + "b", { ok: true })
        const first = yield* store.scan({ prefix, limit: 1 })
        if (first.entries.length !== 1 || first.entries[0].key !== prefix + "a" ||
            first.entries[0].value !== name || !first.next) throw new Error("first page")
        const last = yield* store.scan({ prefix, after: first.next })
        if (last.entries.length !== 1 || last.entries[0].key !== prefix + "b" ||
            last.entries[0].value.ok !== true || last.next !== undefined) throw new Error("last page")
        yield* store.remove(prefix + "b")
        if ((yield* store.get(prefix + "b")) !== undefined) throw new Error("remove")
        return { name: saved === undefined ? "created" : "restored" }
      })
    })
  }).pipe(Effect.orDie)
})
