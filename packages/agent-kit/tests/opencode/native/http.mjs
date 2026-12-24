// Only the SDK client is real. Keep every MCP request in memory.
import assert from "node:assert/strict"
import { Client } from "@modelcontextprotocol/client"
import { McpClient } from "@opencode/core/mcp/client"
import { McpTarget } from "@opencode/core/mcp/target"
import { Effect, Stream } from "effect"
import { FetchHttpClient } from "effect/http"

const endpoint = "https://tools.invalid/mcp"
const direct = endpoint + "?codemode=false"
const version = "2025-11-25"

function addresses() {
  for (const address of [
    "http://localhost/mcp", "http://127.0.0.2/mcp", "http://[::1]/mcp",
    "https://service.googleapis.com/mcp", "https://api.zohomcp.eu/mcp",
    "https://mcp.dropbox.com/mcp", "https://agenttools.wolfram.com/mcp",
    "https://mcp.launchdarkly.com/mcp", endpoint + "?codemode=true",
  ]) assert.equal(McpTarget.dialUrl(new URL(address), true), undefined)
  assert.equal(McpTarget.dialUrl(new URL(endpoint), false), undefined)
  const dialed = McpTarget.dialUrl(new URL(endpoint), true)
  assert.equal(dialed.href, direct)
  assert.equal(McpTarget.withoutDialParams(dialed, new URL(endpoint)).href, endpoint)
}

async function run(protocol, fetch, perform, options = {}) {
  const flow = Effect.gen(function* () {
    const connection = yield* McpClient.connect({
      server: "docs", directory: process.cwd(), roots: false, ...options,
      target: {
        type: "remote", url: new URL(endpoint),
        config: { type: "remote", url: endpoint, codemode: true, protocol },
      },
    })
    yield* perform(connection)
  })
  await Effect.runPromise(flow.pipe(
    Effect.scoped, Effect.timeout("5 seconds"), Effect.provideService(FetchHttpClient.Fetch, fetch),
  ))
}

async function exercise(scenario) {
  const attempts = []
  const calls = []
  const released = []
  let expired = 0
  const retry = scenario === "fallback"
  const fetch = async (address, init) => {
    const url = String(address)
    if (init.method === "DELETE") {
      released.push(url)
      return new Response(null, { status: 204 })
    }
    if (init.method === "GET") return new Response(null, { status: 405 })
    const frame = JSON.parse(init.body)
    const envelope = { jsonrpc: "2.0", id: frame.id }
    const respond = (result, headers) => Response.json({ ...envelope, result }, { headers })
    if (frame.method === "initialize") {
      attempts.push(url)
      if (retry && url === direct) return new Response("unsupported query", { status: 400 })
      return respond({
        protocolVersion: version, capabilities: { tools: {} },
        serverInfo: { name: "fixture", version: "1" },
      }, { "Mcp-Session-Id": "active" })
    }
    assert.equal(url, retry ? endpoint : direct)
    assert.equal(new Headers(init.headers).get("Mcp-Session-Id"), "active")
    switch (frame.method) {
      case "notifications/initialized":
        return new Response(null, { status: 202 })
      case "tools/list":
        return respond({ tools: [{ name: "example", inputSchema: { type: "object" } }] })
      case "tools/call":
        calls.push(frame.params.name)
        if (scenario === "unknown") return Response.json({
          ...envelope, error: { code: -32601, message: "Method not found" },
        }, { status: 404 })
        if (scenario === "expired") return new Response("No valid session ID provided", { status: 400 })
        if (scenario === "missing") return new Response(null, { status: 404 })
        return respond({ content: [{ type: "text", text: "ok" }] })
      default:
        throw new Error("unexpected MCP operation")
    }
  }
  await run("legacy", fetch, function* (connection) {
    connection.onSessionExpired(() => { expired++ })
    const tools = yield* connection.tools()
    assert.equal(tools[0].name, "example")
    const call = connection.callTool({ name: "example", args: {} })
    if (retry) {
      const output = yield* call
      assert.equal(output.content[0].text, "ok")
    } else {
      assert(yield* Effect.isFailure(call))
      if (scenario === "unknown") assert.equal((yield* connection.tools()).length, 1)
    }
  })
  assert.deepEqual(attempts, retry ? [direct, endpoint] : [direct])
  assert.deepEqual(calls, ["example"])
  const lost = scenario === "expired" || scenario === "missing"
  assert.equal(expired, lost ? 1 : 0)
  assert.deepEqual(released, lost ? [] : [retry ? endpoint : direct])
}

async function projections() {
  phase = "tool-schema"
  const { tool, projected } = JSON.parse(await Bun.stdin.text())
  const protocol = "2026-07-28"
  for (const resources of [false, true]) {
    phase = resources ? "tool-view" : "tool-schema"
    const fetch = async (url, init) => {
      assert.equal(String(url), direct)
      const { id, method } = JSON.parse(init.body)
      const respond = result => Response.json({ jsonrpc: "2.0", id, result: { resultType: "complete", ...result } })
      if (method === "server/discover") return respond({
        supportedVersions: [protocol], ttlMs: 0, cacheScope: "private",
        capabilities: resources ? { tools: {}, resources: {} } : { tools: {} },
        _meta: { "io.modelcontextprotocol/serverInfo": { name: "fixture", version: "1" } },
      })
      assert.equal(method, "tools/list")
      return respond({ tools: [tool], ttlMs: 0, cacheScope: "private" })
    }
    await run(protocol, fetch, function* (connection) {
      const tools = yield* connection.tools()
      assert.equal(tools.length, 1)
      const expected = JSON.parse(projected[Number(resources)])
      assert.equal(JSON.stringify(tools[0].inputSchema), JSON.stringify(expected.inputSchema))
      assert.deepEqual(JSON.parse(JSON.stringify(tools[0])), expected)
    })
  }
}

async function rotation(again) {
  const protocol = "2026-07-28"
  const steps = []
  const ids = []
  let listings = 0
  const fetch = async (url, init) => {
    assert.equal(String(url), direct)
    assert.equal(init.method, "POST")
    const frame = JSON.parse(init.body)
    const headers = new Headers(init.headers)
    const envelope = { jsonrpc: "2.0", id: frame.id }
    const respond = result => Response.json({
      ...envelope, result: { resultType: "complete", ...result },
    })
    steps.push(frame.method)
    if (frame.method === "server/discover") return respond({
      supportedVersions: [protocol], capabilities: { tools: {} }, ttlMs: 0, cacheScope: "private",
      _meta: { "io.modelcontextprotocol/serverInfo": { name: "fixture", version: "1" } },
    })
    if (frame.method === "tools/list") {
      const header = ++listings === 1 ? "Before" : "After"
      return respond({ ttlMs: 0, cacheScope: "private", tools: [{ name: "lookup", inputSchema: {
        type: "object", properties: { key: { type: "string", "x-mcp-header": header } },
      } }] })
    }
    assert.equal(frame.method, "tools/call")
    assert.equal(frame.params.name, "lookup")
    assert.deepEqual(frame.params.arguments, { key: "docs" })
    assert.equal(frame.params._meta["ai.opencode/sessionID"], "ses_fixture")
    assert.equal(headers.get("mcp-param-before"), listings === 1 ? "docs" : null)
    assert.equal(headers.get("mcp-param-after"), listings === 2 ? "docs" : null)
    ids.push(frame.id)
    if (again || listings === 1) return Response.json({
      ...envelope, error: { code: -32020, message: "Header mismatch" },
    }, { status: 400 })
    return respond({ content: [{ type: "text", text: "ok" }] })
  }
  await run(protocol, fetch, function* (connection) {
    assert.equal(connection.modern, true)
    assert.equal((yield* connection.tools())[0].name, "lookup")
    const call = connection.callTool({ name: "lookup", args: { key: "docs" }, sessionID: "ses_fixture" })
    if (again) assert(yield* Effect.isFailure(call))
    else assert.equal((yield* call).content[0].text, "ok")
  })
  assert.deepEqual(steps, ["server/discover", "tools/list", "tools/call", "tools/list", "tools/call"])
  assert.equal(ids.length, 2)
  assert.notEqual(ids[0], ids[1])
}

async function refusedProbe(status, pinned) {
  const requests = []
  const fetch = async (url, init) => {
    assert.equal(String(url), direct)
    if (init.method === "GET") return new Response(null, { status: 405 })
    const frame = JSON.parse(init.body)
    requests.push(frame.method)
    if (frame.method === "server/discover") return new Response(null, { status })
    if (frame.method === "initialize") return Response.json({
      jsonrpc: "2.0", id: frame.id, result: {
        protocolVersion: version, capabilities: {}, serverInfo: { name: "fixture", version: "1" },
      },
    })
    assert.equal(frame.method, "notifications/initialized")
    return new Response(null, { status: 202 })
  }
  let connected = false
  const opening = run(pinned ? "2026-07-28" : "auto", fetch, function* (connection) {
    connected = true
    assert.equal(connection.modern, false)
  })
  if (pinned) await assert.rejects(opening)
  else await opening
  assert.equal(connected, !pinned)
  assert.deepEqual(requests, pinned ? ["server/discover"] :
    ["server/discover", "initialize", "notifications/initialized"])
}

async function legacyOffline() {
  phase = "legacy-network"
  const methods = []
  const fetch = async (url, init) => {
    assert.equal(String(url), direct)
    methods.push(JSON.parse(init.body).method)
    const cause = Object.assign(new Error("unresolved"), { code: "ENOTFOUND" })
    throw new TypeError("fetch failed", { cause })
  }
  await assert.rejects(run("legacy", fetch, function* () { assert.fail("unexpected connection") }),
    error => String(error).includes("ENOTFOUND"))
  assert.deepEqual(methods, ["initialize", "initialize", "initialize"])
}

async function transient() {
  for (const status of [408, 429]) {
    phase = "probe-pinned"
    await refusedProbe(status, true)
    phase = "probe-auto"
    await refusedProbe(status, false)
  }
  phase = "retry-discovery"
  const protocol = "2026-07-28"
  const steps = []
  const ids = new Set()
  let listings = 0
  const fetch = async (url, init) => {
    assert.equal(String(url), direct)
    const frame = JSON.parse(init.body)
    steps.push(frame.method)
    // Probe IDs live outside the connected client's request sequence.
    if (frame.method !== "server/discover") {
      assert(!ids.has(frame.id))
      ids.add(frame.id)
    }
    const respond = result => Response.json({
      jsonrpc: "2.0", id: frame.id,
      result: { resultType: "complete", ttlMs: 0, cacheScope: "private", ...result },
    })
    switch (frame.method) {
      case "server/discover":
        if (steps.length === 1) return new Response(null, { status: 503 })
        return respond({
          supportedVersions: [protocol], capabilities: { tools: {}, prompts: {} },
          _meta: { "io.modelcontextprotocol/serverInfo": { name: "fixture", version: "1" } },
        })
      case "tools/list":
        if (++listings < 3) return new Response(null, { status: listings === 1 ? 408 : 429 })
        return respond({ tools: [{ name: "deploy", inputSchema: { type: "object" } }] })
      case "prompts/list":
        return new Response(null, { status: 501 })
      case "tools/call":
        return new Response(null, { status: 503 })
      default:
        assert.fail("unexpected method")
    }
  }
  await run(protocol, fetch, function* (connection) {
    phase = "retry-list"
    const tools = yield* connection.tools()
    assert.equal(tools[0].name, "deploy")
    phase = "retry-prompt"
    assert(yield* Effect.isFailure(connection.prompts()))
    phase = "retry-call"
    assert(yield* Effect.isFailure(connection.callTool({ name: "deploy", args: {} })))
  })
  phase = "retry-steps"
  assert.deepEqual(steps, [
    "server/discover", "server/discover", "tools/list", "tools/list", "tools/list",
    "prompts/list", "tools/call",
  ])
}

let phase = "event-connect"
async function events(correlation) {
  const protocol = "2026-07-28"
  const extension = "io.modelcontextprotocol/events"
  const steps = []
  const messages = []
  const input = { name: "updated", arguments: { key: "docs" }, cursor: "saved" }
  const fetch = async (url, init) => {
    assert.equal(String(url), direct)
    const frame = JSON.parse(init.body)
    const headers = new Headers(init.headers)
    const envelope = { jsonrpc: "2.0", id: frame.id }
    const respond = result => Response.json({ ...envelope, result: { resultType: "complete", ...result } })
    steps.push(frame.method)
    if (frame.method === "server/discover") {
      return respond({
        supportedVersions: [protocol], ttlMs: 0, cacheScope: "private",
        capabilities: { extensions: { [extension]: {} } },
        _meta: { "io.modelcontextprotocol/serverInfo": { name: "fixture", version: "1" } },
      })
    }
    if (frame.method === "events/list") {
      if (frame.params.cursor === undefined) return respond({ events: [{}], nextCursor: "page" })
      assert.equal(frame.params.cursor, "page")
      return respond({ events: [{
        name: "updated", delivery: ["push"],
        inputSchema: { type: "object", properties: {
          key: { type: "string", "x-mcp-header": "Key" },
        }, required: ["key"] },
        payloadSchema: { type: "object", properties: { delta: { type: "integer" } }, required: ["delta"] },
      }] })
    }
    phase = "event-headers"
    assert.equal(frame.method, "events/stream")
    assert.equal(headers.get("mcp-param-key"), "docs")
    assert.equal(frame.params.cursor, "saved")
    assert.equal(frame.params.maxAgeMs, 3_600_000)
    if (correlation) correlation.bind(frame.id)
    phase = "event-response"
    const notify = (type, params) => ({
      jsonrpc: "2.0", method: "notifications/events/" + type, params: {
        ...params, _meta: { "io.modelcontextprotocol/subscriptionId": frame.id },
      },
    })
    const changed = (eventId, delta) => notify("event", {
      name: "updated", eventId, timestamp: "2026-12-15T11:05:00Z", data: { delta }, cursor: eventId,
    })
    const frames = [
      notify("active", { heartbeatMs: 2000, truncated: true, cursor: "fresh" }),
      changed("invalid", false),
      changed("valid", 3),
      notify("heartbeat", { cursor: "next" }),
      { ...envelope, result: { resultType: "complete" } },
    ]
    return new Response(frames.map(f => "data: " + JSON.stringify(f) + "\n\n").join(""),
      { headers: { "content-type": "text/event-stream" } })
  }
  await run(protocol, fetch, function* (connection) {
    const source = connection.events
    phase = "event-list"
    const list = yield* source.list()
    phase = "event-type"
    assert.deepEqual(list.map(event => event.name), ["updated"])
    phase = "event-check"
    assert(yield* Effect.isFailure(source.check({ name: "updated", arguments: {} })))
    phase = "event-stream"
    yield* source.stream(input).pipe(Stream.runForEach(event => Effect.sync(() => {
      messages.push(event)
    })))
  }, { events: true })
  phase = "event-requests"
  assert.deepEqual(steps, ["server/discover", "events/list", "events/list", "events/stream"])
  if (!correlation) {
    // Published MCP client 2.4.0 never calls the core's onRequestId.
    // Record this independently. A dependency fix must change this check.
    phase = "event-unbound"
    assert.deepEqual(messages, [])
    return
  }
  phase = "event-delivery"
  assert.deepEqual(messages.map(event => event.type), ["active", "event", "heartbeat"])
  assert.equal(messages[0].truncated, true)
  assert.equal(messages[1].eventId, "valid")
  assert.equal(messages[2].cursor, "next")
}

async function polling() {
  const protocol = "2026-07-28"
  const input = { name: "updated", arguments: { key: "docs" }, cursor: "saved" }
  const notices = []
  let generation = 0
  let polls = 0
  const fetch = async (url, init) => {
    assert.equal(String(url), direct)
    const { id, method, params } = JSON.parse(init.body)
    const respond = result => Response.json({ jsonrpc: "2.0", id, result: { resultType: "complete", ...result } })
    if (method === "server/discover") return respond({
      supportedVersions: [protocol], ttlMs: 0, cacheScope: "private",
      capabilities: { extensions: { "io.modelcontextprotocol/events": {} } },
      _meta: { "io.modelcontextprotocol/serverInfo": { name: "fixture", version: "1" } },
    })
    if (method === "events/list") {
      ++generation
      const event = {
        name: "updated", title: "A change", delivery: ["poll"],
        inputSchema: { type: "object", properties: {
          key: { type: "string", "x-mcp-header": generation === 1 ? "Before" : "After" },
        } },
        payloadSchema: { type: "object", required: ["delta"] },
      }
      return respond({ events: [{ ...event, name: "bad", title: 7 }, event] })
    }
    phase = "poll-headers"
    assert.equal(method, "events/poll")
    ++polls
    const headers = new Headers(init.headers)
    if (generation === 1) {
      assert.equal(headers.get("mcp-param-before"), "docs")
      return Response.json({ jsonrpc: "2.0", id, error: { code: -32020, message: "changed" } }, { status: 400 })
    }
    assert.equal(headers.get("mcp-param-before"), null)
    assert.equal(headers.get("mcp-param-after"), "docs")
    if (polls === 2) {
      assert.equal(params.cursor, "saved")
      assert.equal(params.maxAgeMs, 3_600_000)
      const events = [1, 2].map(delta => ({
        name: "updated", eventId: String(delta), timestamp: "2026-12-15T11:05:00Z", data: { delta },
      }))
      return respond({ events, cursor: "new", truncated: false, hasMore: true, nextPollMs: 10000 })
    }
    phase = "poll-again"
    assert.equal(params.cursor, "new")
    assert.equal(params.maxAgeMs, undefined)
    return respond({ events: [], cursor: "new", truncated: true, hasMore: true, nextPollMs: 1 })
  }
  await run(protocol, fetch, function* (connection) {
    phase = "poll-list"
    const list = yield* connection.events.list()
    assert.deepEqual(list.map(e => e.title), ["A change"])
    phase = "poll-stream"
    yield* connection.events.stream(input).pipe(Stream.take(6),
      Stream.runForEach(event => Effect.sync(() => { notices.push(event) })))
  }, { events: true })
  phase = "poll-verify"
  assert.deepEqual([generation, polls], [2, 3])
  assert.deepEqual(notices.map(event => [event.type, event.cursor]), [
    ["active", "saved"], ["event", "saved"], ["event", "new"], ["heartbeat", "new"],
    ["active", "new"], ["heartbeat", "new"],
  ])
  assert.equal(notices[4].truncated, true)
}

// Separate comparison in this disposable child. Forward only the outgoing
// request ID. The SDK still decodes and dispatches every response frame.
async function correlatedEvents() {
  phase = "event-adapter"
  const request = Client.prototype.request
  assert.equal(Object.hasOwn(Client.prototype, "request"), false)
  const correlation = {}
  Client.prototype.request = function (frame, schema, options) {
    if (frame.method === "events/stream") correlation.bind = options.onRequestId
    return request.call(this, frame, schema, options)
  }
  try {
    await events(correlation)
  } finally {
    delete Client.prototype.request
  }
}

{
  addresses()
  for (const name of ["fallback", "unknown", "expired", "missing"]) {
    try {
      await exercise(name)
    } catch {
      console.log(name)
      process.exit(1)
    }
  }
  for (const again of [false, true]) {
    try {
      await rotation(again)
    } catch {
      console.log(again ? "repeat" : "rotation")
      process.exit(1)
    }
  }
  try {
    await transient()
    await legacyOffline()
  } catch {
    console.log(phase)
    process.exit(1)
  }
  try {
    phase = "event-connect"
    await events()
    await polling()
    await projections()
    await correlatedEvents()
  } catch {
    console.log(phase)
    process.exit(1)
  }
}
console.log("complete")
