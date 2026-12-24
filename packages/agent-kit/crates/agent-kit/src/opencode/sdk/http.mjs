// A fetch transport with no network fallback. The parent chooses which
// requests to answer and owns the lifetime of every response stream.
import { AsyncLocalStorage } from "node:async_hooks"

async function upload(request, signal, limit) {
  if (!request.body) return null
  const parts = []
  let size = 0
  const reader = request.body.getReader()
  const cancel = () => { reader.cancel().catch(() => {}) }
  signal.addEventListener("abort", cancel, { once: true })
  try {
    while (true) {
      const { done, value } = await reader.read()
      if (done) break
      size += value.byteLength
      if (size > limit) {
        cancel()
        throw new Error()
      }
      parts.push(Buffer.from(value))
    }
  } finally {
    signal.removeEventListener("abort", cancel)
    reader.releaseLock()
  }
  return Buffer.concat(parts).toString("base64")
}

export function transport(capacity, maxBytes, embedded = false) {
  const scope = new AsyncLocalStorage()
  // An embedded model turn can outlive the prompt's acknowledgement.
  // Its account boundary is the host, never the most recent ticket.
  const lifetime = embedded ? new AbortController() : undefined
  let session
  const pending = new Map()
  let sequence = 0n
  let waiter
  let subscriptions
  // The generated SDK multiplexes event filters on a single fetch.
  // Its originating ticket can go away before the last subscriber.
  function subscribe(id, signal) {
    if (embedded) return
    subscriptions ??= { members: new Set(), stop: new AbortController() }
    const group = subscriptions
    group.members.add(id)
    signal.addEventListener("abort", () => {
      group.members.delete(id)
      if (group.members.size === 0) {
        subscriptions = undefined
        group.stop.abort()
      }
    }, { once: true })
  }
  function finish(item, fail = false) {
    if (!pending.delete(item.id)) return
    item.signal.removeEventListener("abort", item.abort)
    if (fail) {
      const failure = new Error("HTTP exchange ended")
      if (item.stream) item.stream.error(failure)
      else item.reject(failure)
    }
  }
  async function fetch(input, init) {
    const call = embedded ? session : scope.getStore()
    if (!call || pending.size >= capacity) throw new Error()
    const request = new Request(input, init)
    const signal = AbortSignal.any([call.signal, request.signal])
    signal.throwIfAborted()
    const item = { id: String(++sequence), call, signal }
    const response = new Promise((resolve, reject) => {
      Object.assign(item, { resolve, reject, abort: () => finish(item, true) })
      pending.set(item.id, item)
      signal.addEventListener("abort", item.abort, { once: true })
    })
    // A stalled upload must not prevent cancellation of the operation.
    upload(request, signal, maxBytes).then(body => {
      if (!pending.has(item.id)) return
      const message = {
        id: item.id, url: request.url, method: request.method,
        headers: Object.fromEntries(request.headers), body,
      }
      if (Buffer.byteLength(JSON.stringify(message)) > maxBytes) throw new Error()
      item.message = message
      if (waiter?.ticket === call.id) waiter.wake()
    }).catch(item.abort)
    return response
  }
  function ready(ticket) {
    for (const item of pending.values()) {
      if (item.call.id !== ticket || !item.message) continue
      const message = item.message
      item.message = undefined
      item.claimed = true
      return message
    }
    return null
  }
  async function take(ticket, wait) {
    if ((ticket === null) !== embedded) throw new Error()
    const request = ready(ticket)
    if (request || !wait) return request
    await new Promise(resolve => {
      const timer = setTimeout(resolve, wait)
      waiter = { ticket, wake() { clearTimeout(timer); resolve() } }
    })
    waiter = undefined
    return ready(ticket)
  }
  function answer({ id, action, status, headers, body }) {
    const item = pending.get(id)
    if (!item?.claimed) throw new Error()
    if (action === "fail") {
      finish(item, true)
      return true
    }
    if (action === "chunk" || action === "end") {
      if (!item.stream) throw new Error()
      if (action === "chunk" || body != null) {
        if (item.stream.desiredSize <= 0) return false
        item.stream.enqueue(Buffer.from(body, "base64"))
      }
      if (action === "end") {
        item.stream.close()
        finish(item)
      }
      return true
    }
    if (item.stream || !["response", "stream"].includes(action)) throw new Error()
    let controller
    const data = action === "stream" ? new ReadableStream({
      start(value) { controller = value },
      cancel() { finish(item) },
    }) : body == null ? null : Buffer.from(body, "base64")
    const response = new Response(data, { status, headers })
    item.stream = controller
    item.resolve(response)
    if (!controller) finish(item)
    return true
  }
  return {
    fetch, take, answer, subscribe,
    activate() {
      if (embedded) session = { id: null, signal: lifetime.signal }
    },
    close() { lifetime?.abort() },
    run(id, signal, fn) {
      if (embedded) return fn()
      const group = subscriptions
      if (!group?.members.has(id)) return scope.run({ id, signal }, fn)
      return scope.run({
        get id() { return group.members.values().next().value },
        signal: group.stop.signal,
      }, fn)
    },
  }
}
