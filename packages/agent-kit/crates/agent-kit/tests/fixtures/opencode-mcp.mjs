import { createInterface } from "node:readline"
import assert from "node:assert/strict"

const mode = process.argv[2]
for (const key of ["USERPROFILE", "TMPDIR", "TEMP", "TMP"]) {
  assert.equal(process.env[key], process.env.HOME)
}
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n")
const changed = (catalog) => send({ method: `notifications/${catalog}/list_changed` })
const capabilities = { tools: { listChanged: true }, prompts: { listChanged: true }, resources: { listChanged: true } }
if (mode === "events") capabilities.extensions = { "io.modelcontextprotocol/events": {} }
const serverInfo = { name: "docs", version: String(process.pid) }
let started = false
let operation
const streams = new Map()
const meta = id => ({ "io.modelcontextprotocol/subscriptionId": id })

for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const { id, method, params, result } = JSON.parse(line)
  const reply = (value) => send({ id, result: value })
  switch (method) {
    case "server/discover":
      if (mode === "legacy") {
        send({ id, error: { code: -32601, message: "Unknown method" } })
        break
      }
      started = true
      reply({ supportedVersions: ["2026-07-28"], serverInfo, capabilities })
      break
    case "initialize":
      assert.equal(mode, "legacy")
      reply({ protocolVersion: "2025-11-25", serverInfo, capabilities })
      break
    case "notifications/initialized":
      started = true
      break
    case "events/list":
      assert.equal(mode, "events")
      reply({ resultType: "complete", events: [{
        name: "updated", delivery: ["push"],
        inputSchema: { type: "object", properties: { key: { type: "string" } } },
        payloadSchema: { type: "object", required: ["delta"] },
      }] })
      break
    case "events/stream": {
      assert.equal(mode, "events")
      assert.equal(params.name, "updated")
      if (params.arguments.key === "denied") {
        send({ id, error: { code: -32023, message: "not offered" } })
        break
      }
      streams.set(id, params)
      send({ method: "notifications/events/active", params: { _meta: meta(id), heartbeatMs: 5000 } })
      break
    }
    case "subscriptions/listen": {
      assert.ok(started)
      assert.equal(mode, "streams")
      streams.set(id, params.notifications)
      send({ method: "notifications/subscriptions/acknowledged", params: { _meta: meta(id), notifications: params.notifications } })
      if (streams.size === 2) {
        send({ method: "notifications/tools/list_changed", params: { _meta: meta(streams.keys().next().value) } })
        send({ method: "notifications/resources/updated", params: { _meta: meta(id), uri: "docs://intro" } })
      }
      break
    }
    case "notifications/cancelled":
      assert.ok(streams.delete(params.requestId))
      break
    case "tools/list": {
      assert.ok(started)
      if (mode === "events") {
        for (const [stream, request] of streams) {
          if (request.arguments.key !== "docs") continue
          send({ method: "notifications/events/event", params: {
            _meta: meta(stream), name: "updated", eventId: "local", data: { delta: 3 },
            timestamp: "2026-12-21T00:00Z",
          } })
          send({ id: stream, result: { resultType: "complete" } })
          streams.delete(stream)
        }
      }
      if (mode === "broken") {
        process.stdout.write("not json\n")
        break
      }
      if (mode === "drift") {
        if (!params.cursor) {
          reply({ tools: [], nextCursor: "last" })
          break
        }
        assert.equal(params.cursor, "last")
        changed("tools")
      }
      const inputSchema = { type: "object", properties: { key: { type: "string" } }, required: ["key"] }
      reply({ tools: [{ name: "lookup", description: "Lookup", inputSchema }] })
      break
    }
    case "prompts/list":
      if (mode === "events") assert.equal(streams.size, 0)
      reply({ prompts: [{ name: "summary", arguments: [] }] })
      break
    case "resources/list":
      reply({ resources: [{ name: "intro", uri: "docs://intro" }] })
      break
    case "resources/read":
      if (mode === "streams") {
        assert.equal(streams.size, 1)
        const key = streams.keys().next().value
        send({ method: "notifications/tools/list_changed", params: { _meta: meta(key) } })
        send({ id: key, result: { resultType: "complete", _meta: meta(key) } })
        reply({ contents: [{ uri: params.uri, text: "stream" }] })
        break
      }
      changed("tools")
      changed("prompts")
      reply({ contents: [{ uri: params.uri, text: "intro" }] })
      break
    case "tools/call":
      assert.equal(params.name, "lookup")
      operation = { id, params }
      send({ id: "probe", method: "ping" })
      break
    case undefined: {
      if (id === "probe") {
        assert.deepEqual(result, {})
        if (mode === "legacy") {
          send({ id: "input", method: "elicitation/create", params: {
            mode: "form", message: "Proceed?", requestedSchema: { type: "object", properties: {} },
          } })
          break
        }
      } else {
        assert.equal(id, "input")
        assert.equal(result.action, "decline")
      }
      for (const catalog of ["tools", "prompts", "resources"]) changed(catalog)
      const { arguments: args, _meta: meta } = operation.params
      send({ id: operation.id, result: { content: [], structuredContent: {
        key: args.key, session: meta["ai.opencode/sessionID"], pid: serverInfo.version,
      } } })
      operation = undefined
      break
    }
    default:
      throw new Error("unexpected method")
  }
}
