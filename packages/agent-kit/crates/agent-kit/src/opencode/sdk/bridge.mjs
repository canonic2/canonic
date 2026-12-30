// Private request/reply channel. Modules are trusted application code.
// Never serialize runtime exceptions, request options or stack traces.
import { createInterface } from "node:readline"
import { pathToFileURL } from "node:url"

const reply = process.stdout.write.bind(process.stdout)
console.log = console.info = console.debug = console.error
const active = new Map()
let client, capacity, embedded, runtime, proxy, tools

async function definition(path) {
  const module = await import(pathToFileURL(path).href)
  if (!module.default) throw new Error()
  return module.default
}

async function open({ module, options, embedded: local, capacity: limit, effect, proxyBytes }) {
  const sdk = await import(pathToFileURL(module).href)
  if (local) {
    const plugins = []
    for (const path of options.plugins) plugins.push(await definition(path))
    options = { ...options, plugins }
    if (Object.hasOwn(options, "instances")) {
      const instances = await definition(options.instances)
      if (typeof instances.key !== "function" || typeof instances.configure !== "function") throw new Error()
      options.instances = instances
    }
    if (Object.hasOwn(options, "workspaceProviders")) {
      const providers = await definition(options.workspaceProviders)
      if (!effect || typeof providers !== "object" || Array.isArray(providers)) throw new Error()
      const methods = ["create", "connect", "destroy", "suspendForIdle"]
      for (const [id, driver] of Object.entries(providers)) {
        if (!id || methods.some(method => typeof driver?.[method] !== "function")) throw new Error()
      }
      options.workspaceProviders = providers
    }
  } else {
    const url = new URL(options.baseUrl)
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password ||
        url.hash || url.search) throw new Error()
  }
  if (proxyBytes !== undefined) {
    if (!Number.isSafeInteger(proxyBytes) || proxyBytes <= 0 || Object.hasOwn(options, "fetch")) throw new Error()
    const { transport } = await import("./http.mjs")
    proxy = transport(limit, proxyBytes, local)
    options.fetch = proxy.fetch
  }
  if (!proxy && Object.hasOwn(options, "fetch")) {
    options.fetch = await definition(options.fetch)
    if (typeof options.fetch !== "function") throw new Error()
  }
  if (effect) {
    const { scoped } = await import("./effect.mjs")
    runtime = await scoped(sdk, local, options)
    client = runtime.client
  } else {
    client = local ? await sdk.OpenCode.create(options) : await sdk.OpenCode.make(options)
    if (!client || local && typeof client.close !== "function") throw new Error()
  }
  embedded = local
  capacity = limit
  proxy?.activate()
}

function resolve(root, name) {
  const segments = name.split(".")
  for (const [index, key] of segments.entries()) {
    if (!/^[a-z][a-z0-9_]*$/i.test(key) || key in Object.prototype ||
        ["prototype", "then"].includes(key)) throw new Error()
    // Embedded hosts attach the generated plugin operations to the
    // registration function. Never traverse Function.prototype.
    if (typeof root === "function" && !(index === 1 && segments.length === 2 &&
        segments[0] === "plugin" && ["list", "gui", "check", "update"].includes(key) &&
        Object.hasOwn(root, key))) throw new Error()
    const next = root[key]
    if (index === segments.length - 1 && typeof next === "function") return next.bind(root)
    root = next
  }
  throw new Error()
}

// The published V2 HTTP names differ from a few generated namespaces.
// Preserve literal client names for callers using the low-level surface.
const aliases = new Map([
  ...["read", "list", "find"].map(key => ["fs." + key, "file." + key]),
  ...["write", "watch", "unwatch"].map(key => ["experimental.fs." + key, "experimental.file." + key]),
  ...["create", "list", "get", "reply"].map(key => ["session.permission." + key, "permission." + key]),
  ["session.message.list", "message.list"]
])
const optionsOnly = new Set([
  "server.info", "server.pair", "location.reload", "experimental.voice.models",
  "experimental.persistentPty.shutdown", "experimental.persistentPty.handoff",
  "experimental.browser.tunnel", "experimental.machine.list", "experimental.push.get",
  "experimental.space.reset", "experimental.location.scratch", "experimental.migration.v1.status",
  "credential.list", "debug.location.list", "session.active", "voice.models",
  "migration.v1.status", "config.shells"
])

function lookup(name) {
  return aliases.get(name) ?? name
}

// The Effect client omits five binary methods from the Promise API.
const binary = new Set([
  "file.read", "experimental.file.write", "experimental.skill.file",
  "experimental.artifacts.view", "experimental.media.get"
])

function owner(name) {
  return runtime?.binary && binary.has(name) ? runtime.binary : client
}

function register(plugin, promise) {
  if (!runtime) return client.plugin(plugin)
  return promise ? runtime.promisePlugin(plugin) : runtime.plugin(plugin)
}

async function operation(request, signal) {
  const name = request.operation ? lookup(request.method) : request.method
  const api = request.definition ? client.rpc(await definition(request.definition)) : owner(name)
  signal.throwIfAborted()
  if (runtime && embedded && request.headers && !request.definition) throw new Error()
  const result = invoke(api, request, signal, name)
  return runtime && api !== runtime.binary ? runtime.evaluate(result, signal, request.headers) : result
}

function invoke(api, request, signal, name) {
  if (request.types) {
    const filter = request.types.length ? { types: request.types } : {}
    const events = embedded ? api.events ?? api.event : api.event
    return events.subscribe(runtime ? filter : { ...filter, signal })
  }
  if (request.event !== undefined) return api.events.subscribe(request.event, runtime ? undefined : { signal })
  const options = { signal }
  if (request.location != null) options.location = request.location
  if (request.headers) options.headers = request.headers
  if (request.upload) {
    const { field, data } = request.upload
    request.input[field] = new Uint8Array(Buffer.from(data, "base64"))
  }
  const call = resolve(api, name)
  if (!request.definition && optionsOnly.has(name)) {
    if (Object.hasOwn(request, "input")) throw new Error()
    return runtime ? call() : call(options)
  }
  return runtime && api === client ? call(runtime.input(name, request.input)) : call(request.input, options)
}

async function output(state, value) {
  if (value === undefined) return { state }
  if (typeof Blob !== "undefined" && value instanceof Blob) value = await value.arrayBuffer()
  if (value instanceof ArrayBuffer) value = new Uint8Array(value)
  if (ArrayBuffer.isView(value)) {
    const bytes = Buffer.from(value.buffer, value.byteOffset, value.byteLength)
    return { state, format: "binary", value: bytes.toString("base64") }
  }
  return { state, format: "json", value }
}

async function advance(slot) {
  if (!slot.iterator) {
    const result = await slot.source
    if (result.failed) throw result.error
    const source = result.value
    if (typeof source?.[Symbol.asyncIterator] !== "function") return output("complete", source)
    slot.iterator = source[Symbol.asyncIterator]()
  }
  const { done, value } = await slot.iterator.next()
  return output(done ? "complete" : "item", value)
}

function entry(id) {
  const slot = active.get(id)
  if (!slot) throw new Error()
  return slot
}

function dispatch(ticket, signal, task) {
  return proxy ? proxy.run(ticket, signal, task) : task()
}

async function poll({ ticket, wait, mapper }) {
  const slot = entry(ticket)
  if (!slot.reading) {
    slot.reading = true
    // At most one read and one waiter, even if an idle subscriber is
    // polled repeatedly. A timeout must never consume a delayed event.
    dispatch(ticket, slot.abort.signal, () => advance(slot)).catch(error => ({ state: "failed", error })).then(result => {
      slot.ready = result
      slot.wake?.()
    })
  }
  if (!slot.ready) {
    await new Promise(resolve => {
      const timer = setTimeout(resolve, wait)
      slot.wake = () => { clearTimeout(timer); resolve() }
    })
    slot.wake = undefined
    if (!slot.ready) return { state: "pending" }
  }
  const result = slot.ready
  slot.ready = undefined
  slot.reading = false
  if (result.state === "failed") {
    await cancel(ticket)
    if (!mapper) return { state: "failed" }
    const project = await definition(mapper)
    return { state: "failed", detail: await project(result.error) }
  } else if (result.state === "complete") {
    active.delete(ticket)
    if (proxy) slot.abort.abort()
  }
  return result
}

async function cancel(ticket) {
  const slot = entry(ticket)
  active.delete(ticket)
  slot.abort.abort()
  if (slot.iterator) await slot.iterator.return?.()
  else if (runtime) await slot.source
}

async function run({ id, action, payload }) {
  switch (action) {
    case "open": return open(payload)
    case "inspect": return payload.map(name => {
      try {
        if (name.startsWith("rpc.") || name === "events.subscribe") return null
        const method = lookup(name)
        resolve(owner(method), method)
        return method
      } catch { return null }
    })
    case "plugin":
      if (!embedded) throw new Error()
      if (runtime && payload.promise && !runtime.promisePlugin) throw new Error()
      await register(await definition(payload.module), payload.promise)
      return
    case "tools": {
      if (!embedded || tools) throw new Error()
      const { channel } = await import("./tools.mjs")
      const next = channel({ ...payload, capacity })
      try {
        await register(next.definition, true)
        tools = next
      } catch (error) {
        next.close()
        throw error
      }
      return
    }
    case "tool": return tools.take(payload)
    case "toolReply": return tools.answer(payload)
    case "request":
      if (payload.ticket !== null) entry(payload.ticket)
      return proxy.take(payload.ticket, payload.wait)
    case "answer": return proxy.answer(payload)
    case "start": {
      if (active.size >= capacity || active.has(id)) throw new Error()
      const abort = new AbortController()
      if (payload.types || payload.event !== undefined) proxy?.subscribe(id, abort.signal)
      const source = dispatch(id, abort.signal, () => operation(payload, abort.signal))
        .then(value => ({ value }), error => ({ failed: true, error }))
      active.set(id, { abort, source })
      return
    }
    case "poll": return poll(payload)
    case "cancel": return cancel(payload.ticket)
    case "close": {
      tools?.close()
      proxy?.close()
      const results = await Promise.allSettled([...active.keys()].map(cancel))
      if (runtime) await runtime.close()
      else if (embedded) await client.close()
      if (results.some(r => r.status === "rejected")) throw new Error()
      return
    }
    default: throw new Error()
  }
}

for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const frame = JSON.parse(line)
  const id = frame.id
  try {
    const result = await run(frame)
    reply(JSON.stringify({ id, ok: true, result }) + "\n")
  } catch {
    reply(JSON.stringify({ id, ok: false }) + "\n")
  }
  if (frame.action === "close") break
}
