// A host-selected, location-scoped Promise plugin. Only plain data ever
// crosses the pipe. Neither a session ID nor a tool name implies approval.
export function channel({ plugin, directory, workspace, tools, capacity, bytes }) {
  const pending = new Map()
  const lifetime = new AbortController()
  let wait
  let sequence = 0n
  const failure = () => new Error("Tool unavailable")

  function invoke(name, input, context, instance) {
    const signal = AbortSignal.any([lifetime.signal, instance, context.signal])
    if (signal.aborted || pending.size >= capacity) throw failure()
    const id = String(++sequence)
    const record = {
      id, name, input, directory, workspace, session: context.sessionID, agent: context.agent,
      message: context.messageID, call: context.id, codemode: context.codemode === true,
      automation: context.automation?.id,
    }
    if (input === undefined || [record.session, record.agent, record.message, record.call]
      .some(value => typeof value !== "string" || !value)) throw failure()
    if (record.automation !== undefined && typeof record.automation !== "string") throw failure()
    const json = JSON.stringify(record)
    if (Buffer.byteLength(json) > bytes) throw failure()
    return new Promise((resolve, reject) => {
      function settle(result) {
        if (!pending.delete(id)) return
        signal.removeEventListener("abort", abort)
        if (result === undefined) reject(failure())
        else resolve(result)
      }
      const abort = () => settle()
      pending.set(id, { json, settle, context })
      signal.addEventListener("abort", abort, { once: true })
      wait?.()
    })
  }

  function ready() {
    for (const item of pending.values()) {
      if (item.json === undefined) continue
      const result = JSON.parse(item.json)
      item.json = undefined
      return result
    }
    return null
  }

  const definition = {
    id: plugin,
    async setup(ctx) {
      if (ctx.location.directory !== directory || (ctx.location.workspaceID ?? null) !== workspace) return
      const instance = new AbortController()
      await ctx.tool.transform(editor => {
        for (const info of tools) {
          if (editor.get(info.name)) throw failure()
          editor.add({
            ...info,
            async execute(input, context) {
              return invoke(info.name, input, context, instance.signal)
            }
          })
        }
      })
      return () => instance.abort()
    }
  }
  return {
    definition,
    close() { lifetime.abort() },
    async take(timeout) {
      const record = ready()
      if (record || !timeout) return record
      await new Promise(resolve => {
        const timer = setTimeout(resolve, timeout)
        wait = () => { clearTimeout(timer); resolve() }
      })
      wait = undefined
      return ready()
    },
    async answer({ id, action, value }) {
      const item = pending.get(id)
      if (!item || item.json !== undefined) return false
      if (action === "active") return true
      if (action === "progress") await item.context.progress(value)
      else if (action === "complete") item.settle(value)
      else if (action === "reject") item.settle()
      else throw failure()
      return true
    },
  }
}
