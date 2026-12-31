// Supply @opencode/protocol/simulation, its selected surface and Effect.
// The host owns framing, process isolation, admission, deadlines and cancellation.
const hello = "simulation.handshake"
const refused = () => new Error("Simulation operation refused")

function freeze(value) {
  if (value && typeof value === "object") {
    for (const child of Object.values(value)) freeze(child)
    Object.freeze(value)
  }
  return value
}

function channel({ protocol, surface, Schema, current, approve, limit }) {
  if (!Number.isSafeInteger(limit) || limit < 1 ||
      typeof current !== "function" || typeof approve !== "function") throw refused()
  const controller = new AbortController()
  const { signal } = controller
  const close = () => controller.abort()
  function check() {
    try {
      if (!signal.aborted && current() === true) return
    } catch {}
    close()
    throw refused()
  }
  function decode(schema, value) {
    return Schema.decodeUnknownSync(schema, { onExcessProperty: "error" })(value)
  }
  function copy(value) {
    const json = JSON.stringify(value)
    if (json.length > limit || new TextEncoder().encode(json).byteLength > limit) throw refused()
    return JSON.parse(json)
  }
  async function review(direction, message) {
    check()
    const snapshot = freeze(copy(message))
    if (await approve(direction, snapshot, signal) !== true) throw refused()
    check()
  }
  const handshake = value => decode(protocol.Handshake.Request, copy(value))
  function negotiated(params, answer) {
    const info = freeze(decode(protocol.Handshake.Response, copy(answer)))
    const ui = info.role === "ui"
    if (params.expectedRole !== info.role || !params.offeredVersions.includes(info.protocolVersion) ||
        (ui && protocol.Handshake.surfaceOf(info) !== surface?.Surface) ||
        (!ui && (surface || info.surface !== undefined))) throw refused()
    const offered = new Set([...params.requiredCapabilities, ...params.optionalCapabilities])
    const available = new Set(info.capabilities.filter(item => offered.has(item)))
    function requireCapability(value) {
      if (!available.has(value)) throw refused()
    }
    for (const item of params.requiredCapabilities) requireCapability(item)

    const group = ui ? protocol.UiRpcs : protocol.BackendRpcs
    function request(raw) {
      const message = decode(protocol.JsonRpc.Request, copy(raw))
      const { method, id } = message
      if (method === hello || id == null) throw refused()
      requireCapability(method)
      const rpc = group.requests.get(method) ?? surface?.Rpcs.requests.get(method)
      if (!rpc) throw refused()
      const params = decode(rpc.payloadSchema, message.params)
      if (method === "ui.click" && params.semantic) requireCapability("ui.click.semantic")
      if (method === "llm.chunk" && params.items.some(item =>
          item.type === "toolInputStart" || item.type === "toolInputDelta")) {
        requireCapability("llm.tool-input-delta")
      }
      return { message, params, result: value => decode(rpc.successSchema, copy(value)) }
    }

    function notification(raw) {
      check()
      if (ui) throw refused()
      const event = decode(protocol.Backend.Notification, copy(raw))
      requireCapability(event.method)
      return freeze(event)
    }
    return { info, request, notification, capabilities: Object.freeze([...available]) }
  }
  return { check, review, handshake, negotiated, copy, decode, close, signal }
}

// One channel per transport. Authentication must be complete before
// connect. A caller may keep exchanging unrelated requests concurrently.
export async function connect(options) {
  const { protocol, exchange, identify } = options
  const guard = channel(options)
  const { close, signal } = guard
  let sequence = 0
  function frame(method, params) {
    if (!Number.isSafeInteger(++sequence)) throw refused()
    return { jsonrpc: "2.0", id: sequence, method, params }
  }
  async function send(message) {
    await guard.review("send", message)
    const id = message.id
    let reply
    try {
      guard.check()
      const raw = await exchange(message, signal)
      guard.check()
      reply = guard.decode(protocol.JsonRpc.Response, guard.copy(raw))
      if (reply.id !== id) throw refused()
    } catch {
      close()
      throw refused()
    }
    if (reply.error) throw refused()
    return reply.result
  }
  try {
    const request = guard.handshake(frame(hello, options.params))
    const params = guard.copy(request.params)
    const link = guard.negotiated(params, await send(request))
    if (await identify(link.info, signal) !== true) throw refused()
    guard.check()
    async function call(method, params) {
      try {
        const operation = link.request(frame(method, params))
        const result = await send(operation.message)
        try { return operation.result(result) } catch { close() }
      } catch {}
      throw refused()
    }
    async function receive(raw) {
      try {
        const event = link.notification(raw)
        await guard.review("receive", event)
        return event
      } catch { throw refused() }
    }
    return Object.freeze({ info: link.info, capabilities: link.capabilities, call, receive, signal, close })
  } catch {
    close()
    throw refused()
  }
}

// Supply one server identity and capability list per approved connection.
// Call dispatch with a complete request and deliver the returned response
// exactly once. The application decides what each action actually does.
export function endpoint(options) {
  const { protocol, Effect, handle } = options
  const guard = channel(options)
  const action = freeze(guard.copy(options.action))
  let link
  let starting = false

  async function negotiate(message) {
    if (link || starting) throw refused()
    starting = true
    try {
      const request = guard.handshake(message)
      await guard.review("receive", request)
      const response = await Effect.runPromise(protocol.Handshake.dispatch(action, request.params),
        { signal: guard.signal })
      guard.check()
      const accepted = guard.negotiated(request.params, response)
      const reply = responseFor(message.id, accepted.info)
      link = accepted
      return reply
    } finally {
      starting = false
    }
  }
  function responseFor(id, result) {
    return guard.copy(protocol.JsonRpc.success(id, result))
  }
  async function dispatch(raw) {
    let id = null
    try {
      const message = guard.decode(protocol.JsonRpc.Request, guard.copy(raw))
      if (message.id == null) throw refused()
      id = message.id
      if (message.method === hello) return await negotiate(message)
      const operation = link.request(message)
      await guard.review("receive", operation.message)
      guard.check()
      const value = await handle(message.method, operation.params, guard.signal)
      guard.check()
      return responseFor(id, operation.result(value))
    } catch {
      try {
        return guard.copy({ jsonrpc: "2.0", id, error: { code: -32000, message: "Simulation operation refused" } })
      } catch {
        guard.close()
        throw refused()
      }
    }
  }
  async function notify(method, params) {
    try {
      const message = link.notification({ jsonrpc: "2.0", method, params })
      await guard.review("send", message)
      return message
    } catch { throw refused() }
  }
  return Object.freeze({ dispatch, notify, signal: guard.signal, close: guard.close })
}
