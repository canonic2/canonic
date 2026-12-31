// One client-hosted MCP connection per approved endpoint and location.
// The application owns credentials, transport limits and tool authority.
const identifier = /^[a-zA-Z0-9_-]+$/
const unavailable = () => ({ isError: true, content: [{ type: "text", text: "Tool unavailable" }] })

function snapshot(value) {
  const copy = structuredClone(value)
  function lock(item) {
    if (!item || typeof item !== "object" || Object.isFrozen(item)) return
    Object.freeze(item)
    for (const child of Object.values(item)) lock(child)
  }
  lock(copy)
  return copy
}

function result(value) {
  const { content, isError = false } = value
  if (!Array.isArray(content) || typeof isError !== "boolean") throw new Error()
  return {
    isError,
    content: content.map(({ type, text, data, mimeType }) => {
      if (type === "text" && typeof text === "string") return { type, text }
      if (type === "image" && typeof data === "string" && typeof mimeType === "string") {
        return { type, data, mimeType }
      }
      throw new Error()
    })
  }
}

// Supply connectClientMcp from @opencode/client/mcp. Register only tools
// which the server may discover. Validate each call in review, including
// its actual session, arguments and source identity.
export function attach(options) {
  return prepare(options).connect()
}

// The host authorizes the server, sends one authenticated, non-redirecting
// request and returns the scoped JSON reply. Never log the socket address.
export async function attachWithTicket(options, issue) {
  if (typeof issue !== "function") throw new TypeError("Missing client MCP issuer")
  const { connect, request, directory } = prepare(options)
  const start = performance.now()
  let reply
  try {
    reply = await issue(request)
  } catch {
    throw new Error("Client MCP ticket request failed")
  }
  const { ticket, expires_in: seconds } = reply?.data ?? {}
  if (reply?.location?.directory !== directory || typeof ticket !== "string" || !ticket.trim() ||
      !Number.isSafeInteger(seconds) || seconds < 1) throw new Error("Invalid client MCP ticket")
  return connect(target => {
    if (performance.now() - start >= seconds * 1000) throw new Error("Expired client MCP ticket")
    target.searchParams.set("ticket", ticket)
  })
}

function prepare({ connectClientMcp, url, directory, name, tools, open, current, review, capacity }) {
  const base = new URL(url)
  if (!["http:", "https:"].includes(base.protocol) || base.pathname !== "/" ||
      base.username || base.password || base.search || base.hash ||
      typeof name !== "string" || !identifier.test(name) ||
      typeof directory !== "string" || !directory.trim() ||
      !Number.isSafeInteger(capacity) || capacity < 1 || !Array.isArray(tools) ||
      [connectClientMcp, current, review, open].some(fn => typeof fn !== "function")) {
    throw new TypeError("Invalid client MCP settings")
  }
  const controller = new AbortController()
  const { signal } = controller
  let connection, socket, closing
  let pending = 0
  let attempted = false
  let authorize
  function live() {
    return !signal.aborted && current() === true
  }
  function close() {
    if (!closing) {
      closing = Promise.resolve().then(() => connection?.close())
      controller.abort()
    }
    return closing
  }
  const names = new Set()
  function bind({ name: tool, description, inputSchema, handler }) {
    if (typeof tool !== "string" || !identifier.test(tool) || names.has(tool) ||
        typeof handler !== "function") throw new TypeError("Invalid client MCP tool")
    names.add(tool)
    const schema = snapshot({ ...inputSchema, type: "object" })
    return {
      name: tool, description, inputSchema: structuredClone(schema),
      async handler(args, { sessionID }) {
        if (pending >= capacity) return unavailable()
        pending++
        try {
          if (!live() || !args || typeof args !== "object" || Array.isArray(args)) return unavailable()
          const call = Object.freeze({
            server: name, directory, tool, sessionID, signal,
            schema, arguments: snapshot(args)
          })
          if (await review(call) !== true || !live()) return unavailable()
          const reply = await handler(call.arguments, call)
          return live() ? result(reply) : unavailable()
        } catch {
          return unavailable()
        } finally {
          pending--
        }
      }
    }
  }

  // The upstream helper may reconnect. Never reopen a socket or replay a
  // credential. On disconnect retire the helper and require fresh admission.
  class ApprovedSocket {
    static OPEN = 1
    constructor(address) {
      try {
        const target = new URL(address)
        const params = target.searchParams
        if (attempted || !live() || target.protocol !== (base.protocol === "https:" ? "wss:" : "ws:") ||
            target.host !== base.host || target.username || target.password || target.hash ||
            target.pathname !== "/api/experimental/client-mcp" || params.size !== 2 ||
            params.get("name") !== name || params.get("location[directory]") !== directory) throw new Error()
        attempted = true
        authorize?.(target)
        authorize = undefined
        socket = open(target, signal)
        socket.addEventListener("close", () => { close().catch(() => {}) }, { once: true })
        return socket
      } catch {
        close().catch(() => {})
        throw new Error("Client MCP connection refused")
      }
    }
  }

  if (!live()) throw new Error("Client MCP registration refused")
  const definitions = tools.map(bind)
  const endpoint = new URL("/api/experimental/client-mcp/token", base)
  endpoint.searchParams.set("location[directory]", directory)
  endpoint.searchParams.set("name", name)
  const request = { method: "POST", url: endpoint.href, headers: { "x-opencode-ticket": "1" } }
  function connect(approve) {
    if (!live()) throw new Error("Client MCP registration refused")
    authorize = approve
    try {
      connection = connectClientMcp({
        url: base.href, name, directory, tools: definitions, WebSocket: ApprovedSocket
      })
    } catch {
      controller.abort()
      socket?.close()
      throw new Error("Client MCP startup failed")
    }
    return { signal, close }
  }
  return { request, directory, connect }
}
