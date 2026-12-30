const providerID = "vendor"

export default {
  id: "inventory",
  async setup(ctx) {
    const connection = await ctx.integration.connection.active("vendor")
    const access = ctx.credential?.activate || ctx.integration.connection.resolve
    if (access || ctx.app.version !== "test") throw Error()
    await ctx.provider.transform(editor => {
      editor.add({
        info: {
          id: providerID, activation: "enabled", integrationID: "team",
          headers: { "x-route": "base" }, settings: { mode: 1 }
        },
        models: [{ id: "selected", providerID, enabled: false, limit: { context: 4096 },
          body: { option: 1 }, settings: { mode: 2 },
          variants: [{ id: "deep", settings: { mode: 3 }, headers: { "x-route": "v" } }] }],
        sourceConnection: connection
      })
      editor.models.update(providerID, "selected", model => { model.name = "candidate" })
      editor.get(providerID).models.clear()
    })
    await ctx.model.transform(editor => {
      if (!editor.get(providerID, "selected")) return
      if (editor.provider.get(providerID).models.get("selected").enabled) throw Error()
      editor.update(providerID, "selected", model => { model.enabled = true })
      editor.default.set(providerID, "selected")
    })
    await ctx.mcp.transform(editor => {
      editor.set("example", { type: "remote", url: "https://example.com/mcp" })
      editor.update("example", config => { config.disabled = true })
    })
    await ctx.reference.transform(editor => editor.add("intro", { type: "local", path: "README.md" }))
    await ctx.skill.transform(editor => {
      editor.add({ id: "new", name: "first" })
      editor.update("new", skill => { skill.name = "refreshed" })
    })
    await ctx.integration.transform(editor => {
      editor.update("team", integration => { integration.name = "team" })
      editor.method.update({ integrationID: "team", method: { id: "job", type: "command", command: ["sample"] } })
    })
    const disposable = await ctx.command.transform(editor => {
      editor.add({name: "retired", execute: async () => { throw Error() }})
    })
    await disposable.dispose()
    await ctx.command.transform(editor => {
      editor.add({
        name: "check", description: "Check attachments",
        async execute({ prompt, sessionID, delivery }) {
          await ctx.session.prompt({ ...prompt, sessionID, delivery })
        }
      })
    })
  }
}
