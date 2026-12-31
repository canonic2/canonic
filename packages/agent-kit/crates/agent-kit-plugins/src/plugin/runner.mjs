// One trusted plugin per process. All model and permission decisions
// belong to the parent. Keep ordinary console output off the reply stream.
import { createInterface } from "node:readline"
import { AsyncLocalStorage } from "node:async_hooks"
import { pathToFileURL } from "node:url"
import { registry } from "./rpc.mjs"
import { backends } from "./backends.mjs"
import { catalogs, commands, services } from "./catalog.mjs"
import { loadEffect } from "./effect.mjs"
import { events } from "./events.mjs"

const reply = process.stdout.write.bind(process.stdout)
console.log = console.info = console.debug = console.error
const hooks = new Map()
const tools = new Map()
const agentTransforms = new Set()
let cleanup
let ready = false
const transport = createInterface({input: process.stdin, crlfDelay: Infinity})
const lines = transport[Symbol.asyncIterator]()
let current
let controller
let early

// Interrupts can arrive while the plugin waits for a host service, or
// before an already-buffered request has reached its handler. One request
// owns the process. Only that exact sequence may interrupt it.
const interrupt = '{"abort":'
transport.on("line", line => {
  if (!line.startsWith(interrupt)) return
  const id = Number(line.slice(interrupt.length, -1))
  if (current === id) controller?.abort()
  else early = id
})

async function nextFrame() {
  for (;;) {
    const line = await lines.next()
    if (line.done) return
    if (!line.value.startsWith(interrupt)) return JSON.parse(line.value)
  }
}
const owner = new AsyncLocalStorage()
let validation = Promise.resolve()
function frame(fields) {
  if (current === undefined || current !== owner.getStore()) throw Error()
  reply(JSON.stringify({id: current, ...fields}) + "\n")
}
function exchange(check) {
  // A plugin may invoke several host methods with Promise.all. Only one
  // reader may own an interactive reply at a time.
  validation = validation.then(async () => {
    frame({ check })
    const result = await nextFrame()
    if (result.id !== current) throw Error()
    return result.result
  })
  return validation
}
const rpcs = registry(exchange, event => frame({ event }), () =>
  current === owner.getStore() ? controller?.signal : undefined
)
const command = commands()
const providers = backends()
let catalog
let publicEvents

function register(domain) {
  return async (name, handler) => {
    if (ready || typeof handler !== "function" || typeof name !== "string") throw Error()
    const key = domain + "." + name
    if (!hooks.has(key)) hooks.set(key, new Set())
    const list = hooks.get(key)
    list.add(handler)
    return { dispose: async () => { list.delete(handler) } }
  }
}

async function transform(edit) {
  if (ready) throw Error()
  const names = []
  await edit({
    add(tool) {
      if (tools.has(tool.name) || !tool.name || typeof tool.execute !== "function") throw Error()
      tools.set(tool.name, tool)
      names.push(tool.name)
    }
  })
  return { dispose: async () => { for (const name of names) tools.delete(name) } }
}

async function editAgents({ agents, defaultID }) {
  const entries = new Map()
  const valid = id => typeof id === "string" && id.trim().length > 0
  for (const agent of agents) {
    if (!valid(agent.id) || entries.has(agent.id)) throw Error()
    entries.set(agent.id, agent)
  }
  const editor = {
    list: () => structuredClone([...entries.values()]),
    get: id => structuredClone(entries.get(id)),
    default(id) { defaultID = id },
    remove(id) { entries.delete(id) },
    update(id, edit) {
      if (!valid(id)) throw Error()
      const agent = structuredClone(entries.get(id) ?? { id })
      edit(agent)
      if (agent.id !== id) throw Error()
      entries.set(id, agent)
    },
  }
  for (const apply of agentTransforms) await apply(editor)
  if (defaultID != null && !entries.has(defaultID)) throw Error()
  return { agents: [...entries.values()], defaultID: defaultID ?? null }
}

async function invoke({ action, payload }) {
  if (action === "open" && !ready) {
    const plugin = (await import(pathToFileURL(payload.entry).href)).default
    if (plugin?.id !== payload.id) throw Error()
    catalog = catalogs(payload.host.inventory ?? {})
    const ctx = {
      ...catalog.domain,
      ...providers.domain,
      command: command.domain,
      app: payload.host.app ?? {},
      options: payload.options,
      location: payload.location,
      rpc: rpcs.setup(payload.location, payload.host.capacity, payload.host.peers),
      agent: {
        async transform(edit) {
          if (ready || typeof edit !== "function") throw Error()
          agentTransforms.add(edit)
          return { dispose: async () => { agentTransforms.delete(edit) } }
        },
      },
      session: { hook: register("session") },
      permission: { hook: register("permission") },
      shell: { hook: register("shell") },
      tool: { hook: register("tool"), transform }
    }
    publicEvents = events(payload.host.capacity)
    if (payload.host.capacity) ctx.event = { subscribe: publicEvents.subscribe }
    services(ctx, exchange, payload.host.services)
    cleanup = payload.host.effect
      ? await loadEffect(payload.host.effect, plugin, ctx)
      : await plugin.setup(ctx)
    await new Promise(resolve => setImmediate(resolve))
    ready = true
    return {
      hooks: [...hooks.keys()],
      tools: [...tools.values()].map(({name, description, input, options}) => ({name, description, inputSchema: input, options}))
    }
  }
  if (!ready) throw Error()
  if (action === "event") return publicEvents.send(payload)
  if (action === "backends") return providers.inspect()
  if (action === "backend") return providers.dispatch(payload, controller.signal)
  if (action === "catalogs") {
    const value = payload.source ? catalog.replace(payload.source) : catalog.snapshot()
    return { ...value, commands: command.list() }
  }
  if (action === "commands") return command.review()
  if (action === "command") return command.execute(payload)
  if (action === "rpc") return rpcs.call(payload, controller.signal)
  if (action === "rpcEvent") return rpcs.deliver(payload)
  if (action === "agents") return editAgents(payload)
  if (action === "hook") {
    const handlers = hooks.get(payload.name)
    if (!handlers) throw Error()
    for (const handle of handlers) await handle(payload.event)
    return payload.event
  }
  if (action === "execute") {
    const tool = tools.get(payload.name)
    if (!tool) throw Error()
    const progress = []
    const result = await tool.execute(payload.input, {
      signal: controller.signal,
      async progress(value) { progress.push(value) }
    })
    return { result, progress }
  }
  if (action === "close") {
    publicEvents.close()
    if (typeof cleanup === "function") await cleanup()
    rpcs.close()
    return {}
  }
  throw Error()
}

for (;;) {
  try {
    const request = await nextFrame()
    if (!request) break
    current = request.id
    const cancellable = ["rpc", "execute", "backend"].includes(request.action)
    controller = cancellable ? new AbortController() : undefined
    if (early === current) controller?.abort()
    early = undefined
    await owner.run(current, async () => {
      let value
      try {
        if (!controller?.signal.aborted) value = await invoke(request)
      } catch (error) {
        if (!controller?.signal.aborted) throw error
      }
      await validation
      const result = controller?.signal.aborted ? { interrupted: true } : { value }
      frame({ ...result, rpcs: rpcs.methods() })
    })
    controller = undefined
    current = undefined
    if (request.action === "close") break
  } catch {
    publicEvents?.close()
    rpcs.close()
    reply('{"failed":true}\n')
    break
  }
}
