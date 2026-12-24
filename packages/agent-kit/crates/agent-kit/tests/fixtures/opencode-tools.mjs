// In-process client exercising the same callback ownership as an
// embedded plugin. Only the fixture controls the model's requests.
export const OpenCode = {
  async create({ directory, workspaceID }) {
    let stop
    let cleanup
    const tools = new Map()
    const reports = []
    return {
      async plugin(plugin) {
        cleanup = await plugin.setup({
          location: { directory, workspaceID },
          tool: {
            async transform(change) {
              change({ get: name => tools.get(name), add: info => tools.set(info.name, info) })
            }
          }
        })
      },
      session: {
        async invoke({ name, key }, { signal }) {
          const tool = tools.get(name)
          if (!tool) throw new Error()
          stop = new AbortController()
          return tool.execute({ key }, {
            signal: AbortSignal.any([signal, stop.signal]),
            id: "same", messageID: "msg_example", sessionID: "ses_test", agent: "build",
            codemode: true, automation: { id: "automation" },
            async progress(update) { reports.push(update) }
          })
        },
        async stop() { stop.abort() },
        async reports() { return reports },
        async unload() { cleanup?.() }
      },
      async close() { cleanup?.() }
    }
  }
}
