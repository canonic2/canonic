// Offline integration used only inside a disposable SDK process.
import { Plugin } from "@opencode/plugin"
import definition from "./rpc.mjs"

const integrationID = "example"
const issue = expires => ({
  type: "oauth", methodID: "interactive", expires,
  refresh: "synthetic", access: "synthetic", metadata: { renewed: expires > 1 }
})

export default Plugin.define({
  id: "notes",
  async setup(ctx) {
    await ctx.integration.transform(editor => {
      editor.update(integrationID, item => { item.name = "Offline example" })
      for (const method of [
        { type: "key", label: "Local" },
        { type: "external", id: "outside", label: "External" },
        { type: "command", id: "fast", label: "Issue", command: ["/bin/echo", "synthetic"] },
        { type: "command", id: "slow", label: "Wait", command: ["/bin/sleep", "15"] }
      ]) editor.method.update({ integrationID, method })
      editor.method.update({
        integrationID, method: { type: "oauth", id: "interactive", label: "Interactive" },
        async authorize() {
          return {
            url: "https://example.invalid/login",
            instructions: "Provide the example input.",
            mode: "code",
            async callback(code) {
              if (code !== "example") throw Error("Rejected example")
              return issue(1)
            }
          }
        },
        async refresh(value) {
          if (value.methodID !== "interactive") throw Error("Wrong method")
          return issue(Date.now() + 3600000)
        }
      })
    })
    await ctx.rpc.register(definition, {
      async lookup() {
        const connection = await ctx.integration.connection.active(integrationID)
        const value = connection && await ctx.integration.connection.resolve(connection)
        return { name: value?.metadata?.renewed === true ? "renewed" : "missing" }
      }
    })
  }
})
