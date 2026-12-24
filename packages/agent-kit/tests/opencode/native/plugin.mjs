// Disposable SDK plugin. Nothing is read from the project or the network.
import { Plugin } from "@opencode/plugin"
import { appendFile } from "node:fs/promises"
import { ledger } from "./ledger.mjs"
import definition from "./rpc.mjs"

export default Plugin.define({
  id: "notes",
  async setup(ctx) {
    const registration = await ctx.rpc.register(definition, {
      async lookup({ name }, { error, signal }) {
        if (name === "absent") return error("missing", "private detail", 7)
        if (name === "ledger") {
          const { location, data } = await ctx.plugin.list()
          if (location.directory !== ctx.location.directory ||
              !data.some(p => p.id === ledger.id && p.state.status === "active")) throw new Error()
          await ctx.storage.set("records/a", "local")
          const reply = await ctx.rpc(ledger).lookup({ name }, { signal })
          if (await ctx.storage.get("records/a") !== "local") throw new Error("namespace")
          return reply
        }
        if (name === "notify") await registration.events.emit("edited", { name })
        return { name: name.toUpperCase() }
      }
    })
    return () => appendFile("notes-closed", "x")
  }
})
