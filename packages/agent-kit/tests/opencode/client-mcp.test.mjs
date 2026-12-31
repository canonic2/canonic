import assert from "node:assert/strict"
import { once } from "node:events"
import { test } from "node:test"
import { connectClientMcp } from "@opencode/client/mcp"
import WebSocket, { WebSocketServer } from "ws"
import { attach, attachWithTicket } from "../../crates/agent-kit-opencode-client/src/opencode/api/mcp/client.mjs"

const text = value => ({ content: [{ type: "text", text: value }] })

async function pair(t, handler, review) {
  const listener = new WebSocketServer({ host: "127.0.0.1", port: 0, maxPayload: 65536 })
  t.after(() => {
    for (const client of listener.clients) client.terminate()
    listener.close()
  })
  await once(listener, "listening")
  const url = "http://127.0.0.1:" + listener.address().port
  const accepted = once(listener, "connection")
  let opens = 0
  let current = true
  const attached = attach({
    connectClientMcp, url, name: "docs", directory: "/project one",
    open(address) {
      opens++
      return new WebSocket(address, { followRedirects: false, maxPayload: 65536 })
    },
    capacity: 1, current: () => current, review,
    tools: [{
      name: "lookup", description: "Lookup",
      inputSchema: { properties: { key: { type: "string" } }, required: ["key"] },
      handler
    }]
  })
  t.after(() => attached.close())
  const [socket, request] = await accepted
  const target = new URL(request.url, url)
  assert.equal(target.pathname, "/api/experimental/client-mcp")
  assert.equal(target.searchParams.get("location[directory]"), "/project one")
  assert.equal(target.searchParams.get("name"), "docs")
  let seq = 0
  async function invoke(method, params) {
    const id = ++seq
    const waiting = once(socket, "message")
    socket.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
    const [bytes, binary] = await waiting
    assert.equal(binary, false)
    const reply = JSON.parse(bytes)
    assert.equal(reply.id, id)
    assert.equal(reply.jsonrpc, "2.0")
    return reply.result
  }
  const hello = await invoke("initialize", {
    protocolVersion: "2025-11-25", clientInfo: { name: "fixture", version: "1" }, capabilities: {}
  })
  assert.ok(hello.capabilities.tools)
  socket.send(JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }))
  const list = await invoke("tools/list", {})
  assert.equal(list.tools.length, 1)
  assert.equal(list.tools[0].name, "lookup")
  assert.equal(list.tools[0].inputSchema.type, "object")
  const call = key => invoke("tools/call", {
    name: "lookup", arguments: { key }, _meta: { "ai.opencode/sessionID": "ses_example" }
  })
  return { call, attached, socket, opens: () => opens, retire: () => { current = false } }
}

test("the published MCP helper passes session-scoped tool calls over loopback", { timeout: 15000 }, async t => {
  const reviews = [], effects = []
  const peer = await pair(t, ({ key }) => {
    effects.push(key)
    if (key === "error") throw Error("private exception")
    return { ...text(key), private: "internal" }
  }, check => {
    reviews.push(check)
    return typeof check.arguments.key === "string"
  })
  const first = await peer.call("value")
  assert.deepEqual(first.content, text("value").content)
  assert.equal(first.private, undefined)
  assert.equal(reviews[0].sessionID, "ses_example")
  assert.equal(reviews[0].tool, "lookup")
  assert.equal(reviews[0].server, "docs")
  assert.equal(reviews[0].directory, "/project one")
  assert.ok(Object.isFrozen(reviews[0].arguments))
  assert.equal((await peer.call(3)).isError, true)
  const failed = await peer.call("error")
  assert.equal(failed.isError, true)
  assert.ok(!JSON.stringify(failed).includes("private"))
  peer.retire()
  assert.equal((await peer.call("late")).isError, true)
  assert.deepEqual(effects, ["value", "error"])
  assert.equal(peer.opens(), 1)
  const closing = peer.attached.close()
  assert.equal(peer.attached.close(), closing)
  await closing
  assert.ok(peer.attached.signal.aborted)
})

test("loss of the client MCP socket cancels outstanding review", { timeout: 15000 }, async t => {
  const started = Promise.withResolvers()
  const release = Promise.withResolvers()
  let calls = 0
  const peer = await pair(t, () => { calls++; return text("late") }, check => {
    started.resolve(check)
    return release.promise
  })
  peer.socket.send(JSON.stringify({
    jsonrpc: "2.0", id: 10, method: "tools/call",
    params: { name: "lookup", arguments: { key: "pending" } }
  }))
  const check = await started.promise
  const ended = once(check.signal, "abort")
  peer.socket.close()
  await ended
  release.resolve(true)
  await peer.attached.close()
  assert.equal(calls, 0)
  assert.equal(peer.opens(), 1)
})

test("a refused registration or mismatched upgrade never opens a socket", () => {
  let opened = false
  const options = {
    url: "https://example.invalid", directory: "/work", name: "docs", tools: [],
    open: () => { opened = true }, capacity: 1, current: () => true, review: () => true,
    connectClientMcp: options => new options.WebSocket("wss://other.invalid/")
  }
  assert.throws(() => attach({ ...options, current: () => false }))
  assert.throws(() => attach(options))
  assert.throws(() => attach({ ...options, tools: ["a", "a"].map(name => ({ name, handler: text })) }))
  assert.equal(opened, false)
})

test("browser issuance binds the original location, checks admission twice and keeps the ticket private", async () => {
  const directory = "/project one"
  let open, issued = 0, live = true
  const options = {
    url: "https://example.invalid", name: "one", directory, connectClientMcp,
    tools: [], capacity: 1, current: () => live, review: () => false,
    open: url => {
      open = url
      return { addEventListener() {}, close() {} }
    }
  }
  const data = { ticket: "test only", expires_in: 60 }
  const issue = request => {
    issued++
    assert.equal(request.method, "POST")
    assert.deepEqual(request.headers, { "x-opencode-ticket": "1" })
    assert.equal(request.url, "https://example.invalid/api/experimental/client-mcp/token?location%5Bdirectory%5D=%2Fproject+one&name=one")
    return { location: { directory }, data }
  }
  for (const name of ["", "one/two"]) {
    await assert.rejects(attachWithTicket({ ...options, name }, issue))
  }
  assert.equal(issued, 0)
  await assert.rejects(attachWithTicket(options, () => { throw Error("private") }), /^Error: Client MCP ticket request failed$/)
  for (const reply of [
    { location: { directory: "/other" }, data },
    { location: { directory }, data: { ...data, expires_in: 0 } },
    { location: { directory }, data: { ...data, ticket: "" } }
  ]) await assert.rejects(attachWithTicket(options, () => reply))
  await assert.rejects(attachWithTicket(options, req => { live = false; return issue(req) }))
  assert.equal(open, undefined)
  live = true
  const handle = await attachWithTicket(options, issue)
  assert.equal(open.origin, "wss://example.invalid")
  assert.equal(open.searchParams.get("location[directory]"), directory)
  assert.equal(open.searchParams.get("ticket"), data.ticket)
  assert.equal(issued, 2)
  await handle.close()
})
