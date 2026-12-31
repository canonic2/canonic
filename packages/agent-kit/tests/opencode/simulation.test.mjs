import assert from "node:assert/strict"
import { test } from "node:test"
import { Effect, Schema } from "effect"
import * as protocol from "@opencode/protocol/simulation"
import * as terminal from "@opencode/protocol/simulation/terminal"
import * as image from "@opencode/protocol/simulation/image"
import { connect, endpoint } from "../../crates/agent-kit-opencode/src/opencode/sdk/simulation.mjs"

const yes = () => true
const server = { name: "disposable", version: "1" }
const client = { name: "comparison", version: "1" }
const host = { protocol, Effect, Schema, current: yes, approve: yes, limit: 8192 }
const identify = info => info.server.name === server.name
const refused = { message: "Simulation operation refused" }

function setup(capabilities, surface, handle, overrides = {}) {
  const role = surface ? "ui" : "backend"
  const action = { role, server, capabilities }
  if (surface === image) action.surface = "image"
  const peer = endpoint({ ...host, action, surface, handle, ...overrides })
  const params = { client, expectedRole: role, offeredVersions: [1],
    requiredCapabilities: capabilities, optionalCapabilities: ["app.optional"] }
  const options = { ...host, surface, params, identify, exchange: peer.dispatch }
  return { peer, options }
}

test("backend negotiation drives model chunks and every tool lifecycle method", async () => {
  const calls = []
  const request = { id: "m", url: "https://model.invalid/", body: { input: "test" } }
  const { peer, options } = setup(protocol.Backend.Capabilities, undefined, (method, params) => {
    calls.push([method, params])
    if (method.endsWith(".attach")) return { attached: true }
    if (method === "llm.pending") return { invocations: [request] }
    return { ok: true }
  })
  const channel = await connect(options)
  await channel.call("llm.attach")
  await channel.call("tool.attach", { tools: [
    { name: "lookup", description: "Search docs", inputSchema: { type: "object" } }
  ] })
  const pending = await channel.call("llm.pending")
  assert.deepEqual(pending.invocations, [request])
  const received = await channel.receive(await peer.notify("llm.request", request))
  assert.deepEqual(received.params, request)
  const items = [
    { type: "reasoningDelta", text: "select" }, { type: "textDelta", text: "ready" },
    { type: "toolInputStart", id: "call", name: "lookup", index: 0 },
    { type: "toolInputDelta", index: 0, text: "{}" },
    { type: "toolCall", index: 0, id: "call", name: "lookup", input: {} },
    { type: "raw", chunk: { usage: 4 } }
  ]
  await channel.call("llm.chunk", { id: "m", items })
  await channel.call("llm.finish", { id: "m", reason: "tool-calls" })
  const invocation = { id: "t", name: "lookup", input: {},
    context: { sessionID: "s", messageID: "a", agent: "demo", id: "call" } }
  await channel.receive(await peer.notify("tool.invocation", invocation))
  await channel.call("tool.update", { id: "t", sequence: 1, update: { status: "working" } })
  await channel.call("tool.finish", { id: "t", output: {
    structured: { total: 1 }, content: [{ type: "text", text: "found" }]
  } })
  await channel.receive(await peer.notify("tool.cancel", { id: "second", reason: "interrupted" }))
  await channel.call("tool.fail", { id: "second", message: "interrupted" })
  await channel.call("llm.disconnect", { id: "third" })
  assert.deepEqual(calls[3][1].items, items)
  assert.deepEqual(new Set(calls.map(([method]) => method)),
    new Set([...protocol.BackendRpcs.requests.keys()].filter(name => name !== "simulation.handshake")))
  channel.close()
  assert.ok(channel.signal.aborted)
  await assert.rejects(channel.call("llm.attach"), refused)
  assert.equal(calls.length, 9)
})

test("terminal and image surfaces share UI actions and differ in captures and recording", async () => {
  const state = { focused: { editor: false }, elements: [] }
  const semantic = { id: "button", element: 3 }
  const snapshot = { format: "opencode-ui-snapshot-v1", nodes: [{ ...semantic, role: "button" }] }
  const actions = new Map([
    ["ui.state"], ["ui.type", { text: "example" }], ["ui.enter"],
    ["ui.arrow", { direction: "right" }], ["ui.focus", { target: 3 }],
    ["ui.press", { key: "space" }], ["ui.click", { target: 3, x: 1, y: 1, semantic }],
    ["ui.mouse", { x: 1, y: 1, action: "move" }], ["ui.resize", { cols: 1, rows: 1 }]
  ])
  for (const surface of [terminal, image]) {
    const capture = surface === terminal ? "ui.capture" : "ui.captureImage"
    const frame = surface === terminal
      ? { cols: 1, rows: 1, cursor: [0, 0], lines: [{ spans: [] }] }
      : { format: "png", width: 1, height: 1, scale: 1, data: "eA==" }
    const recording = surface === terminal ? "/example.cast" : { path: "/example.mp4", durationMs: 2 }
    const capabilities = [...protocol.Frontend.Capabilities, ...surface.Capabilities]
    const { options } = setup(capabilities, surface, method => {
      if (method === "ui.snapshot") return snapshot
      if (method === "ui.matches") return true
      if (method === capture) return frame
      if (method === "ui.recording.finish") return recording
      return state
    })
    const channel = await connect(options)
    for (const [method, params] of actions) assert.deepEqual(await channel.call(method, params), state)
    assert.deepEqual(await channel.call("ui.snapshot"), snapshot)
    assert.ok(await channel.call("ui.matches", { text: "example" }))
    assert.deepEqual(await channel.call(capture), frame)
    assert.deepEqual(await channel.call("ui.recording.finish"), recording)
    await assert.rejects(channel.call(surface === terminal ? "ui.captureImage" : "ui.capture"), refused)
  }
})

test("capability requirements, malformed data and scope changes stop at the boundary", async () => {
  const methods = []
  const { peer, options } = setup(["llm.chunk", "llm.finish"], undefined, method => {
    methods.push(method)
    throw new Error("private fixture error")
  })
  await assert.rejects(connect({ ...options, params: { ...options.params, expectedRole: "ui" } }), refused)
  await assert.rejects(connect({ ...options, params: { ...options.params, offeredVersions: [9] } }), refused)
  await assert.rejects(connect({ ...options, params: { ...options.params,
    requiredCapabilities: ["llm.request"] } }), refused)
  const channel = await connect(options)
  await assert.rejects(channel.call("llm.chunk", { id: "m",
    items: [{ type: "toolInputDelta", index: 0, text: "{" }] }), refused)
  await assert.rejects(channel.call("llm.finish", { id: 1 }), refused)
  await assert.rejects(channel.call("llm.finish", { id: "a".repeat(8192) }), refused)
  await assert.rejects(channel.call("tool.attach", { tools: [] }), refused)
  await assert.rejects(peer.notify("llm.request", { id: "m", url: "", body: {} }), refused)
  assert.deepEqual(methods, [])
  await assert.rejects(channel.call("llm.finish", { id: "valid" }), refused)
  assert.deepEqual(methods, ["llm.finish"])
  assert.equal(channel.signal.aborted, false)
  const duplicate = await peer.dispatch({ jsonrpc: "2.0", id: 3,
    method: "simulation.handshake", params: options.params })
  assert.ok(duplicate.error)
})

test("malformed receipts retire the channel and a late denial cannot publish a result", async () => {
  for (const mode of ["id", "reply", "revoke", "identity"]) {
    let current = true
    const { options, peer } = setup(["llm.pending"], undefined, () => ({ invocations: [] }))
    const connected = connect({ ...options, current: () => current, identify: () => mode !== "identity",
      async exchange(frame) {
        const reply = await peer.dispatch(frame)
        if (frame.method === "llm.pending") {
          if (mode === "id") reply.id++
          if (mode === "reply") reply.result = {}
          if (mode === "revoke") current = false
        }
        return reply
      }
    })
    if (mode === "identity") {
      await assert.rejects(connected, refused)
      continue
    }
    const channel = await connected
    await assert.rejects(channel.call("llm.pending"), refused)
    assert.ok(channel.signal.aborted)
  }
})

test("review sees an immutable copy and can veto delivery at either end", async () => {
  for (const direction of ["send", "receive"]) {
    let denied = false
    function approve(side, message) {
      if (message.method !== "llm.finish" || side !== direction) return true
      denied = Object.isFrozen(message.params)
      return false
    }
    let calls = 0
    const { options } = setup(["llm.finish"], undefined, () => { calls++ }, { approve })
    const channel = await connect({ ...options, approve })
    await assert.rejects(channel.call("llm.finish", { id: "pending" }), refused)
    assert.equal(calls, 0)
    assert.ok(denied)
  }
})
