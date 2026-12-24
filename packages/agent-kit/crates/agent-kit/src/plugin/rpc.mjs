// The child handles executable Standard Schemas. Plain JSON schemas go to
// the same offline validator the host uses for tool arguments.
import { randomUUID } from "node:crypto"
import { events as eventQueue } from "./events.mjs"

const record = value => value !== null && typeof value === "object" && !Array.isArray(value)
const validName = name => typeof name === "string" && name.trim().length > 0
const declared = Symbol("declared")

function failure(type) {
  const internal = type === "rpc.internal" || type === "rpc.invalid_output"
  return {
    status: internal ? 500 : 400,
    body: { _tag: internal ? "RpcInternalError" : "RpcError", type, message: "RPC failed" }
  }
}

export function registry(exchange, publish, activeSignal = () => undefined) {
  const registered = new Map()
  const listeners = new Map()
  const peers = new Map()
  let directory
  let streams

  async function validator(schema, allowVoid = false) {
    if (typeof schema?.["~standard"]?.validate === "function") {
      return async value => {
        if (!allowVoid && value === undefined) throw Error()
        const result = await schema["~standard"].validate(value)
        if (result.issues || !Object.hasOwn(result, "value") || (!allowVoid && result.value === undefined)) throw Error()
        return result.value
      }
    }
    if (!record(schema)) throw Error()
    const key = await exchange({ schema })
    if (!Number.isSafeInteger(key)) throw Error()
    return async value => {
      if (value === undefined) throw Error()
      const copy = JSON.parse(JSON.stringify(value))
      if (await exchange({ key, value: copy }) !== true) throw Error()
      return copy
    }
  }

  async function register(definition, handlers) {
    const { id, methods, events } = definition
    if (!validName(id) || !record(methods) || !record(events) || registered.has(id) || peers.has(id)) throw Error()
    const calls = new Map()
    const emissions = new Map()
    for (const [name, method] of Object.entries(methods)) {
      if (!validName(name) || !Object.hasOwn(handlers, name) || typeof handlers[name] !== "function") throw Error()
      if (method.errors !== undefined && !record(method.errors)) throw Error()
      const errors = new Map()
      for (const [type, schema] of Object.entries(method.errors ?? {})) {
        if (!validName(type) || type.startsWith("rpc.")) throw Error()
        errors.set(type, await validator(schema))
      }
      calls.set(name, {
        handle: handlers[name], errors,
        input: await validator(method.input, true),
        output: await validator(method.output, true)
      })
    }
    for (const [name, event] of Object.entries(events)) {
      if (!validName(name)) throw Error()
      emissions.set(name, await validator(event.schema))
    }
    if (registered.has(id)) throw Error()
    registered.set(id, calls)
    return {
      async dispose() {
        if (registered.get(id) === calls) registered.delete(id)
      },
      events: {
        async emit(name, value) {
          const data = await emissions.get(name)(value)
          if (!record(data) || registered.get(id) !== calls || !validName(directory)) throw Error()
          const type = "rpc." + id + "." + name
          const event = { id: "evt_" + randomUUID(), type, created: Date.now(), location: { directory }, data }
          const sent = await deliver(event, () => publish(event))
          if (sent.full) throw Error()
        }
      }
    }
  }

  async function deliver(event, commit) {
    let delivered = 0
    if (streams) {
      const sent = await streams.send(event, commit)
      if (sent.full) return sent
      delivered = sent.delivered
    } else commit?.()
    const observers = listeners.get(event.type)
    for (const handle of [...(observers ?? [])]) {
      try {
        await handle(structuredClone(event))
        delivered++
      } catch { observers.delete(handle) }
    }
    return { delivered }
  }

  async function call({ id, method, input }, signal = new AbortController().signal) {
    const methods = registered.get(id)
    const entry = methods?.get(method)
    if (!entry) return failure(methods || peers.has(id) ? "rpc.method_not_found" : "rpc.unavailable")
    let argument
    try { argument = await entry.input(input) }
    catch { return failure("rpc.invalid_input") }
    signal.throwIfAborted()
    const context = {
      signal,
      error(type, message, data) { return { [declared]: true, type, message, data } }
    }
    let result
    try { result = await entry.handle(argument, context) }
    catch (error) {
      if (!error?.[declared]) return failure("rpc.internal")
      result = error
    }
    if (result?.[declared]) {
      const { type, message } = result
      if (typeof message !== "string" || !entry.errors.has(type)) return failure("rpc.internal")
      try {
        const data = await entry.errors.get(type)(result.data)
        return { status: 400, body: { _tag: "RpcError", type, message, data } }
      } catch { return failure("rpc.internal") }
    }
    try { return { status: 200, body: { output: await entry.output(result) } } }
    catch { return failure("rpc.invalid_output") }
  }

  function rpc(definition) {
    const { id } = definition
    const client = Object.create(null)
    for (const method of Object.keys(definition.methods)) {
      client[method] = async (input, options = {}) => {
        const signals = [activeSignal(), options.signal].filter(Boolean)
        const signal = AbortSignal.any(signals)
        signal.throwIfAborted()
        if (peers.get(id)?.has(method)) {
          const result = await exchange({ peer: id, method, input })
          signal.throwIfAborted()
          if (Object.hasOwn(result, "output")) return result.output
          if (result.void === true) return undefined
          const error = result.denied ? failure("rpc.unavailable").body : result
          throw Object.assign(new Error(error.message), error)
        }
        const { status, body } = await call({ id, method, input }, signal)
        signal.throwIfAborted()
        if (status === 200) return body.output
        throw Object.assign(new Error(body.message), body)
      }
    }
    client.events = {
      subscribe(name) {
        if (!streams || !Object.hasOwn(definition.events, name)) throw Error()
        return streams.subscribe({ types: ["rpc." + id + "." + name] })
      },
      on(name, handle) {
        if (!Object.hasOwn(definition.events, name) || typeof handle !== "function") throw Error()
        const type = "rpc." + id + "." + name
        if (!listeners.has(type)) listeners.set(type, new Set())
        listeners.get(type).add(handle)
        return () => { listeners.get(type).delete(handle) }
      }
    }
    return client
  }
  rpc.register = register

  return {
    call, deliver,
    setup(location, capacity, routes = []) {
      directory = location.directory
      for (const [id, method] of routes) {
        if (!peers.has(id)) peers.set(id, new Set())
        peers.get(id).add(method)
      }
      if (capacity) streams = eventQueue(capacity)
      return rpc
    },
    close() {
      streams?.close()
      listeners.clear()
      peers.clear()
      registered.clear()
    },
    methods: () => Object.fromEntries([...registered].map(([id, calls]) => [id, [...calls.keys()]]))
  }
}
