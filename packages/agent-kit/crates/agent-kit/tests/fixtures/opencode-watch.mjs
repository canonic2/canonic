// Stdio-only publisher for the installed SDK scheduler. The second event
// requires a new poll stream resuming the acknowledged cursor.
import { createInterface } from "node:readline"
import { existsSync, writeFileSync } from "node:fs"
import assert from "node:assert/strict"

const complete = { resultType: "complete" }
const catalog = { ...complete, ttlMs: 0, cacheScope: "private",
  _meta: { "io.modelcontextprotocol/serverInfo": { name: "fixture", version: "1" } } }
const definition = { name: "updated", delivery: ["poll"], title: "Changes",
  inputSchema: { type: "object", required: ["key"], properties: { key: { type: "string" } } },
  payloadSchema: { type: "object", required: ["summary"], properties: { summary: { type: "string" } } } }
const [timestamp, payload, restarted] = process.argv.slice(2)
const replacement = restarted && existsSync(restarted)
const data = JSON.parse(payload)
let first = true

function poll(params) {
  assert.equal(params.name, definition.name)
  assert.equal(params.arguments.key, "docs")
  let cursor = params.cursor
  let events = []
  if (first && replacement) {
    assert.equal(cursor, "one")
    assert.ok(params.maxAgeMs > 0)
    writeFileSync(restarted + ".polled", "", { flag: "wx" })
    first = false
    cursor = "two"
    events = [{ name: definition.name, eventId: cursor, timestamp, data }]
  } else if (first) {
    assert.equal(cursor, null)
    first = false
    cursor = "begin"
  } else if (cursor === "begin" || !restarted && cursor === "one" && params.maxAgeMs > 0) {
    cursor = cursor === "begin" ? "one" : "two"
    events = [{ name: definition.name, eventId: cursor, timestamp, data }]
  } else {
    assert.ok(cursor === "one" || cursor === "two")
  }
  return { ...complete, events, cursor, truncated: false, hasMore: cursor === "begin", nextPollMs: 3000 }
}

for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const { id, method, params } = JSON.parse(line)
  if (id == null) continue
  const reply = { jsonrpc: "2.0", id }
  if (method === "server/discover") {
    reply.result = { ...catalog, supportedVersions: ["2026-07-28"],
      capabilities: { extensions: { "io.modelcontextprotocol/events": {} } } }
  } else if (method === "events/list") {
    reply.result = { ...catalog, events: [definition] }
  } else if (method === "events/poll") reply.result = poll(params)
  else if (method === "ping") reply.result = complete
  else reply.error = { code: -32601, message: "Unsupported" }
  process.stdout.write(JSON.stringify(reply) + "\n")
}
