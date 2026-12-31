import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { test } from "node:test"
import { Schema } from "effect"
import { HttpApi } from "effect/http-api"
import { ClientApi } from "@opencode/protocol/client"
import { contracts } from "../../crates/agent-kit-opencode/src/opencode/sdk/contracts.mjs"

const index = contracts({ HttpApi, Schema, api: ClientApi })
const operations = JSON.parse(readFileSync(new URL("operations.json", import.meta.url), "utf8"))
const statuses = JSON.parse(readFileSync(new URL("statuses.json", import.meta.url), "utf8"))

test("the published API and the recorded OpenAPI document agree on every route and response status", () => {
  const actual = new Map(index.routes().map(route => [route.method + " " + route.path, route.statuses]))
  const byName = new Map()
  for (const [codes, names] of Object.entries(statuses)) {
    for (const name of names) {
      assert.ok(!byName.has(name), name)
      byName.set(name, codes)
    }
  }
  assert.equal(byName.size, 216)
  const differences = []
  for (const [name, method, path] of operations) {
    const key = method + " " + path
    const expected = byName.get(name)
    assert.ok(byName.delete(name), name)
    if (actual.get(key)?.join() !== expected) {
      differences.push({ name, key, expected, actual: actual.get(key) })
    }
    actual.delete(key)
  }
  assert.deepEqual(differences.slice(0, 5), [], differences.length + " mismatches")
  assert.deepEqual([...actual.keys()], [])
  assert.equal(byName.size, 0)
})

function parts([, , path, captures = {}, body, query]) {
  const { path: tail, ...params } = captures
  const input = {}
  if (path.endsWith("/*")) input.tail = tail
  else if (tail !== undefined) params.path = tail
  if (Object.keys(params).length) input.params = params
  if (query !== undefined) input.query = query
  if (body === "binary") input.payload = Uint8Array.of(0, 255, 1)
  // A null column reserves the body position for a query-only case.
  else if (body != null) input.payload = body
  return input
}

test("all recorded request shapes round-trip with the published endpoint schemas", () => {
  const differences = []
  for (const row of operations) {
    const [name, method, path] = row
    const route = index.route(method, path)
    const input = parts(row)
    try {
      const value = route.decodeRequest(input)
      const wire = route.encodeRequest(value)
      for (const [key, part] of Object.entries(input)) assert.deepEqual(wire[key], part)
      assert.deepEqual(route.decodeRequest(wire), value)
    } catch (error) {
      differences.push([name, error.message])
    }
  }
  assert.deepEqual(differences, [])
})

test("request codecs preserve parsed captures, typed query values, headers and opaque bytes", () => {
  const find = index.route("GET", "/api/fs/find")
  const request = find.decodeRequest({ query: { query: "fixture", limit: "7" } })
  assert.equal(request.query.limit, 7)
  assert.equal(find.encodeRequest(request).query.limit, "7")
  assert.throws(() => find.decodeRequest({ query: { query: "fixture", limit: "hidden" } }), /^Error: Invalid OpenCode request$/)
  assert.throws(() => find.decodeRequest({ query: { query: "fixture" }, payload: {} }), /Invalid/)
  assert.throws(() => find.decodeRequest({ query: { query: "fixture" }, payload: null }), /Invalid/)
  const media = index.route("GET", "/api/experimental/media/{hash}")
  assert.throws(() => media.decodeRequest({ params: { hash: "mediahash-demo" } }), /Invalid/)
  const read = index.route("GET", "/api/fs/read/*")
  assert.throws(() => read.decodeRequest({}), /Invalid/)
  assert.equal(read.decodeRequest({ tail: "src/read me.txt" }).tail, "src/read me.txt")
  const token = index.route("POST", "/api/pty/{ptyID}/connect-token")
  const grant = { params: { ptyID: "ptyexample" }, headers: { "x-opencode-ticket": "1" } }
  const ticket = token.decodeRequest(grant)
  assert.equal(ticket.params.ptyID, "ptyexample")
  assert.deepEqual(ticket.headers, grant.headers)
  assert.throws(() => token.decodeRequest({ ...grant, headers: { authorization: "private" } }), /Invalid/)
  const write = index.route("POST", "/api/experimental/fs/write")
  const upload = { query: { path: "src/a b" }, payload: Uint8Array.of(0, 255, 1) }
  assert.deepEqual(write.decodeRequest(upload).payload, upload.payload)
  assert.throws(() => write.decodeRequest({ ...upload, contentType: "application/json" }), /Invalid/)
  assert.throws(() => write.decodeRequest({ ...upload, payload: "private" }), /Invalid/)
})

test("typed replies round-trip through the same published success and error schemas", () => {
  const info = index.route("GET", "/api/info")
  const body = { version: "fixture", pid: 123, urls: [], paths: { tmp: "/tmp" } }
  assert.deepEqual(info.encode(200, info.decode(200, body)), body)
  const denied = { _tag: "UnauthorizedError", message: "denied" }
  assert.deepEqual(info.encode(401, info.decode(401, denied)), denied)
  assert.throws(() => info.decode(401, body), /Invalid OpenCode representation/)
  assert.throws(() => info.decode(200, { ...body, pid: "private-value" }), /^Error: Invalid OpenCode representation$/)
  assert.throws(() => info.encode(200, { ...body, version: null }), /Invalid OpenCode representation/)
  assert.throws(() => info.decode(418, "private-value"), /Undeclared/)
})

test("side questions require text and voice expiry is finite in both directions", () => {
  const side = index.route("POST", "/api/experimental/session/{sessionID}/side")
  const params = { sessionID: "sesexample" }
  assert.throws(() => side.decodeRequest({ params, payload: { question: "" } }), /Invalid/)
  const metadata = index.route("GET", "/api/experimental/session/{sessionID}/side/metadata")
  for (const data of [null, { mainSessionID: "sesexample", agent: "plan" }]) {
    assert.deepEqual(metadata.encode(200, metadata.decode(200, { data })), { data })
  }
  const voice = index.route("POST", "/api/experimental/voice/session")
  const reply = expiresAt => ({ data: { transport: {
    type: "websocket", url: "wss://example.invalid/voice", token: "fixture", expiresAt
  } } })
  const valid = reply(1800000000.5)
  assert.deepEqual(voice.encode(200, voice.decode(200, valid)), valid)
  for (const value of [NaN, Infinity, -Infinity]) {
    assert.throws(() => voice.decode(200, reply(value)), /Invalid/)
    assert.throws(() => voice.encode(200, reply(value)), /Invalid/)
  }
})

test("SSE frames use the event and log codecs while errors remain ordinary replies", () => {
  const events = index.route("GET", "/api/event")
  const log = index.route("GET", "/api/experimental/session/{sessionID}/log")
  const hello = { id: "evt_start", type: "server.connected", data: { stream: "one" } }
  const rpc = {
    id: "evt_rpc", created: 2, type: "rpc.notes.edited",
    location: { directory: "/workspace" }, data: { name: "memo" }
  }
  const synced = { type: "log.synced", aggregateID: "ses_one", seq: 3 }
  for (const [route, record] of [[events, hello], [events, rpc], [log, synced]]) {
    assert.deepEqual(route.eventStatuses, [200])
    const frame = { id: "1", event: "message", data: JSON.stringify(record) }
    const decoded = route.decodeEvent(200, frame)
    assert.equal(decoded.data.type, record.type)
    const encoded = route.encodeEvent(200, decoded)
    assert.equal(encoded.id, "1")
    assert.deepEqual(JSON.parse(encoded.data), record)
    assert.throws(() => route.decode(200, frame), /response mode/)
    assert.throws(() => route.encode(200, decoded), /response mode/)
    assert.throws(() => route.decodeEvent(401, frame), /response mode/)
    assert.throws(() => route.decodeEvent(200, { ...frame, data: "private" }), /^Error: Invalid OpenCode representation$/)
    const denied = { _tag: "UnauthorizedError", message: "denied" }
    assert.deepEqual(route.encode(401, route.decode(401, denied)), denied)
  }
  assert.throws(() => events.decodeEvent(200, { data: JSON.stringify(synced) }), /Invalid/)
  const missingTime = JSON.stringify({ ...rpc, created: undefined })
  assert.throws(() => events.decodeEvent(200, { data: missingTime }), /Invalid/)
})

test("lookup uses the exact method and template and no-content replies forbid payloads", () => {
  const remove = index.route("DELETE", "/api/session/{sessionID}")
  assert.equal(remove.encode(204, undefined), undefined)
  assert.equal(remove.decode(204, undefined), undefined)
  assert.throws(() => remove.decode(204, {}), /Unexpected/)
  assert.throws(() => remove.encode(204, null), /Unexpected/)
  assert.throws(() => index.route("DELETE", "/api/session/ses_one"), /Unknown/)
  assert.throws(() => index.route("DELETE", "/api/info"), /Unknown/)
  assert.throws(() => remove.statuses.push(201), TypeError)
  assert.throws(() => index.route("DELETE /api/session", "{sessionID}"), /Unknown/)
})
