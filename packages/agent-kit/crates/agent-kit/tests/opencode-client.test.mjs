// Use the pinned JavaScript client against an in-memory transport.
// No installed server, credentials, ambient home or real HTTP requests.
import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { readFileSync } from "node:fs"
import { isAbsolute, join } from "node:path"
import { createInterface } from "node:readline"
import { test } from "node:test"
import { fileURLToPath } from "node:url"

const root = process.argv[2]
assert.ok(root && isAbsolute(root))
const effect = process.argv[4] === "-" ? undefined : process.argv[4]
if (effect) assert.ok(isAbsolute(effect))
const definition = process.argv[5]
if (definition) assert.ok(isAbsolute(definition))
const pkg = join(root, "node_modules", "@opencode", "client")
const metadata = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"))
assert.equal(metadata.name, "@opencode/client")
assert.equal(metadata.version, "2.7.0")
const exported = metadata.exports["."].import
assert.ok(exported.startsWith("./") && !exported.includes(".."))
const bridge = fileURLToPath(new URL("../../agent-kit-opencode/src/opencode/sdk/bridge.mjs", import.meta.url))
const fetch = fileURLToPath(new URL("./fixtures/opencode-fetch.mjs", import.meta.url))

async function launch(t, proxy = false) {
  const child = spawn(process.execPath, [bridge], {
    cwd: root, env: {}, stdio: ["pipe", "pipe", "inherit"]
  })
  t.after(() => child.kill())
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
  const exit = once(child, "exit")
  let sequence = 0
  async function send(action, payload) {
    const id = String(++sequence)
    child.stdin.write(JSON.stringify({ action, id, payload }) + "\n")
    const line = await lines.next()
    assert.ok(!line.done)
    const reply = JSON.parse(line.value)
    assert.equal(reply.id, id)
    assert.equal(reply.ok, true, action)
    return action === "start" ? id : reply.result
  }
  await send("open", {
    module: effect ?? join(pkg, exported), effect: Boolean(effect), embedded: false, capacity: 8,
    proxyBytes: proxy ? 65536 : undefined,
    options: { baseUrl: "https://example.invalid", headers: { "x-profile": "private" }, fetch: proxy ? undefined : fetch }
  })
  const poll = ticket => send("poll", { ticket, wait: 4000 })
  async function call(method, input, turn, operation = false) {
    const ticket = await send("start", { method, input, operation, headers: { "x-turn": turn } })
    return poll(ticket)
  }
  async function close() {
    await send("close", null)
    child.stdin.end()
    assert.deepEqual(await exit, [0, null])
  }
  return { send, call, poll, close }
}

if (effect) test("a shared Effect scope owns plugins and aborts an idle stream", { timeout: 20000 }, async () => {
  const { scoped } = await import("../../agent-kit-opencode/src/opencode/sdk/effect.mjs")
  const { pathToFileURL } = await import("node:url")
  const sdk = await import(pathToFileURL(effect).href)
  const { Effect, Stream } = sdk
  const history = []
  const OpenCode = {
    create({ plugins, database }) {
      return Effect.gen(function* () {
        assert.deepEqual(database, { path: ":memory:" })
        history.push(...plugins)
        yield* Effect.addFinalizer(() => Effect.sync(() => history.push("close")))
        return { plugin: name => Effect.sync(() => history.push(name)) }
      })
    }
  }
  const host = await scoped({ ...sdk, OpenCode }, true, {
    plugins: ["start"], database: { path: ":memory:" }
  })
  await host.plugin("extra")
  const abort = new AbortController()
  const stream = Stream.concat(Stream.make("first", "second"), Stream.fromEffect(Effect.never))
  const reader = host.evaluate(stream, abort.signal)[Symbol.asyncIterator]()
  assert.equal((await reader.next()).value, "first")
  assert.equal((await reader.next()).value, "second")
  const pending = assert.rejects(reader.next())
  abort.abort()
  await reader.return()
  await pending
  assert.deepEqual(history, ["start", "extra"])
  await host.close()
  assert.deepEqual(history, ["start", "extra", "close"])
})

if (definition) test("the published RPC client calls a scoped plugin and selects only reviewed failure data", { timeout: 20000 }, async t => {
  const client = await launch(t)
  const mapper = fileURLToPath(new URL("./fixtures/opencode-failure.mjs", import.meta.url))
  async function invoke(name, select = false) {
    const ticket = await client.send("start", {
      definition, method: "lookup", input: { name },
      headers: { "x-turn": "rpc" }, location: { directory: "/work" }
    })
    return client.send("poll", { ticket, wait: 4000, mapper: select ? mapper : undefined })
  }
  const subscriber = await client.send("start", { definition, event: "edited" })
  const item = await client.poll(subscriber)
  assert.equal(item.state, "item")
  assert.equal(item.value.type, "rpc.notes.edited")
  assert.deepEqual(item.value.location, { directory: "/work" })
  assert.deepEqual(item.value.data, { name: "book" })
  await client.send("cancel", { ticket: subscriber })
  assert.deepEqual(await invoke("book"), { state: "complete", format: "json", value: { name: "BOOK" } })
  assert.deepEqual(await invoke("missing"), { state: "failed" })
  assert.deepEqual(await invoke("missing", true), { state: "failed", detail: { retry: 3 } })
  assert.deepEqual(await invoke("invalid", true), { state: "failed" })
  assert.deepEqual(await invoke("exception", true), { state: "failed" })
  assert.equal((await invoke("after")).value.name, "AFTER")
  await client.close()
})

test("proxy bounds uploads, pending requests and unread response chunks", async () => {
  const { transport } = await import("../../agent-kit-opencode/src/opencode/sdk/http.mjs")
  const http = transport(1, 1024)
  const abort = new AbortController()
  const url = "https://example.invalid/files"
  const invoke = body => http.run("one", abort.signal, () => http.fetch(url, { method: "POST", body }))
  await assert.rejects(http.fetch(url))
  await assert.rejects(invoke(new Uint8Array(1025)))
  const reply = invoke(new Uint8Array([0, 255, 0]))
  const request = await http.take("one", 4000)
  assert.equal(request.body, "AP8A")
  await assert.rejects(invoke("another"))
  const send = (action, body) => http.answer({ id: request.id, action, body, status: 200 })
  assert.equal(send("stream"), true)
  const response = await reply
  assert.equal(send("chunk", "AQ=="), true)
  assert.equal(send("chunk", "Ag=="), false)
  assert.equal(send("end", "Ag=="), false)
  const reader = response.body.getReader()
  assert.deepEqual([...(await reader.read()).value], [1])
  assert.equal(send("chunk", "Ag=="), true)
  assert.deepEqual([...(await reader.read()).value], [2])
  abort.abort()
  await assert.rejects(reader.read())
  assert.throws(() => send("end"))
})

test("host fetch keeps generated calls separate and feeds the client a split event", { timeout: 20000 }, async t => {
  const client = await launch(t, true)
  const location = { directory: "/work" }
  const write = await client.send("start", { method: "session.create", input: { location }, headers: { "x-turn": "write" } })
  const read = await client.send("start", { method: "session.get", input: { sessionID: "ses_one" } })
  const take = ticket => client.send("request", { ticket, wait: 4000 })
  const send = (id, action, data) => client.send("answer", { id, action, ...data })
  const base64 = data => Buffer.from(data).toString("base64")
  const second = await take(read)
  assert.equal(second.url, "https://example.invalid/api/session/ses_one")
  assert.equal(second.method, "GET")
  assert.equal(second.body, null)
  const first = await take(write)
  assert.notEqual(first.id, second.id)
  assert.equal(first.url, "https://example.invalid/api/session")
  assert.equal(first.method, "POST")
  assert.equal(first.headers["x-profile"], "private")
  assert.equal(first.headers["x-turn"], "write")
  assert.deepEqual(JSON.parse(Buffer.from(first.body, "base64")).location, location)
  assert.equal(await client.send("request", { ticket: write, wait: 0 }), null)
  assert.equal(await send(second.id, "fail"), true)
  assert.deepEqual(await client.poll(read), { state: "failed" })
  const data = {
    id: "ses_one", projectID: "p", location, cost: 0, time: { created: 1, updated: 1 },
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  }
  assert.equal(await send(first.id, "response", {
    status: 200, headers: { "content-type": "application/json" }, body: base64(JSON.stringify({ data })),
  }), true)
  assert.equal((await client.poll(write)).value.id, "ses_one")

  const log = await client.send("start", {
    method: "experimental.session.log",
    input: { sessionID: "ses_one", after: effect ? 1 : "1", follow: effect ? false : "false" },
  })
  assert.equal((await client.send("poll", { ticket: log, wait: 0 })).state, "pending")
  const request = await take(log)
  assert.equal(new URL(request.url).pathname, "/api/experimental/session/ses_one/log")
  assert.equal(await send(request.id, "stream", {
    status: 200, headers: { "content-type": "text/event-stream" },
  }), true)
  const marker = { type: "log.synced", aggregateID: "ses_one", seq: 2 }
  const line = "data: " + JSON.stringify(marker) + "\n\n"
  for (const part of [line.slice(0, 7), line.slice(7)]) {
    assert.equal(await send(request.id, "chunk", { body: base64(part) }), true)
  }
  assert.equal(await send(request.id, "end"), true)
  assert.deepEqual((await client.poll(log)).value, marker)
  assert.equal((await client.poll(log)).state, "complete")
  await client.close()
})

test("generated session calls preserve routing, headers and encoded input", { timeout: 20000 }, async t => {
  const client = await launch(t)
  const location = { directory: "/work" }
  const created = await client.call("session.create", { location }, effect ? "effect-create" : "create")
  assert.equal(created.state, "complete")
  assert.equal(created.value.id, "ses_one")
  const request = { sessionID: created.value.id }
  assert.deepEqual(await client.call("session.get", request, "read"), created)
  assert.deepEqual(await client.call("session.get", request, "reject"), { state: "failed" })
  assert.deepEqual(await client.call("session.get", request, "read"), created)
  await client.close()
})

test("a proxied event stream survives cancellation of its first subscriber", { timeout: 20000 }, async t => {
  const client = await launch(t, true)
  const first = await client.send("start", { types: ["session.created"] })
  assert.equal((await client.send("poll", { ticket: first, wait: 0 })).state, "pending")
  const { id, url } = await client.send("request", { ticket: first, wait: 4000 })
  assert.equal(new URL(url).pathname, "/api/event")
  await client.send("answer", {
    id, action: "stream", status: 200, headers: { "content-type": "text/event-stream" },
  })
  const emit = event => client.send("answer", {
    id, action: "chunk", body: Buffer.from("data: " + JSON.stringify(event) + "\n\n").toString("base64"),
  })
  assert.equal(await emit({ id: "evt_hi", type: "server.connected", data: { stream: "1" } }), true)
  const marker = await client.poll(first)
  assert.equal(marker.value.type, "server.connected")
  const second = await client.send("start", { types: ["config.updated"] })
  assert.deepEqual(await client.poll(second), marker)
  await client.send("cancel", { ticket: first })
  assert.equal(await emit({ id: "evt_more", type: "config.updated", created: 3, data: ["config"] }), true)
  assert.equal((await client.poll(second)).value.id, "evt_more")
  await client.send("cancel", { ticket: second })
  await client.close()
})

test("subscribers share the connection, filter events and cancel independently", { timeout: 20000 }, async t => {
  const client = await launch(t)
  const first = await client.send("start", { types: ["session.created"] })
  const marker = await client.poll(first)
  assert.equal(marker.state, "item")
  assert.equal(marker.value.type, "server.connected")
  assert.equal(marker.value.data.stream, "1")
  const second = await client.send("start", { types: ["config.updated"] })
  assert.deepEqual(await client.poll(second), marker)
  assert.deepEqual(await client.send("poll", { ticket: first, wait: 0 }), { state: "pending" })
  const result = await client.call("session.get", { sessionID: "ses_one" }, "notify")
  assert.equal(result.state, "complete")
  const changed = await client.poll(second)
  assert.equal(changed.state, "item")
  assert.equal(changed.value.id, "evt_change")
  assert.deepEqual(changed.value.data, ["config"])
  assert.deepEqual(await client.send("poll", { ticket: first, wait: 0 }), { state: "pending" })
  await client.send("cancel", { ticket: first })
  await client.call("session.get", { sessionID: "ses_one" }, "notify")
  assert.equal((await client.poll(second)).value.id, "evt_change2")
  await client.send("cancel", { ticket: second })
  const fresh = await client.send("start", { types: [] })
  const reopened = await client.poll(fresh)
  assert.equal(reopened.value.data.stream, "2")
  await client.close()
})

test("the session log resumes after an exclusive sequence and ends after sync", { timeout: 20000 }, async t => {
  const client = await launch(t)
  const ticket = await client.send("start", {
    method: "experimental.session.log",
    input: { sessionID: "ses_one", after: effect ? 1 : "1", follow: effect ? false : "false" }
  })
  const event = await client.poll(ticket)
  assert.equal(event.state, "item")
  assert.equal(event.value.type, "session.renamed")
  assert.equal(event.value.durable.seq, 2)
  assert.equal(event.value.data.title, "line\nbreak")
  const marker = await client.poll(ticket)
  assert.equal(marker.state, "item")
  assert.deepEqual(marker.value, { type: "log.synced", aggregateID: "ses_one", seq: 2 })
  assert.deepEqual(await client.poll(ticket), { state: "complete" })
  await client.close()
})

test("operation IDs select the published method and options-only calls preserve headers", { timeout: 20000 }, async t => {
  const client = await launch(t)
  const server = await client.call("server.info", undefined, "server", true)
  assert.equal(server.value?.version, "fixture")
  assert.deepEqual(await client.call("fs.read", { path: "src/main.rs" }, "bytes", true),
    { state: "complete", format: "binary", value: "AP8B" })
  assert.deepEqual(await client.call("server.info", { headers: {} }, "server", true), { state: "failed" })
  const session = { sessionID: "ses_one" }
  const list = { state: "complete", format: "json", value: [] }
  assert.deepEqual(await client.call("fs.list", undefined, "files", true), {
    ...list, value: { location: { directory: "/work" }, data: [] }
  })
  assert.deepEqual(await client.call("session.permission.list", session, "permissions", true), list)
  const messages = await client.call("session.message.list", session, "messages", true)
  assert.deepEqual(messages.value, { data: [], cursor: {} })
  assert.deepEqual(await client.call("experimental.fs.unwatch", { path: "src" }, "unwatch", true), { state: "complete" })
  await client.close()
})

// These public operations use separate transports, named calls or event
// consumers. Exercise unary calls only. No request leaves the host bridge.
const separate = new Set([
  "experimental.generate.textLegacy", "rpc.call", "experimental.machine.link",
  "experimental.mcp.client", "experimental.persistentPty.connect", "pty.connect",
  "experimental.browser.tunnel", "event.subscribe", "experimental.session.log"
])
const tickets = new Set(["pty.connect.token", "experimental.mcp.client.token", "experimental.persistentPty.connectToken"])

// Entries hold the public operation ID, verb, path template, path input,
// body and required query. Only synthetic, accountless values belong here.
const routes = JSON.parse(readFileSync(new URL("../../../tests/opencode/operations.json", import.meta.url), "utf8"))
function sample([name, , , path, body, query]) {
  const headers = { "x-turn": "routing" }
  if (tickets.has(name)) headers["x-opencode-ticket"] = "1"
  const payload = { method: name, operation: true, headers }
  if (path) payload.input = { ...path, ...query, ...(body === "binary" ? {} : body) }
  if (body === "binary") payload.upload = { field: "payload", data: "AP8B" }
  return payload
}

function verify(request, [name, method, template, path, body, query]) {
  assert.ok(request, "missing request")
  const url = new URL(request.url)
  assert.equal(url.origin, "https://example.invalid")
  assert.equal(url.pathname, template.replace(/\{(\w+)\}/g, (_, key) => path[key]).replace("*", path?.path))
  assert.equal(request.method, method)
  assert.equal(request.headers["x-profile"], "private")
  assert.equal(request.headers["x-turn"], "routing")
  if (tickets.has(name)) assert.equal(request.headers["x-opencode-ticket"], "1")
  for (const [key, value] of Object.entries(query ?? {})) {
    assert.deepEqual(url.searchParams.getAll(key), [String(value)])
  }
  if (body === "binary") {
    assert.equal(request.body, "AP8B")
  } else if (body != null) {
    const data = JSON.parse(Buffer.from(request.body, "base64").toString("utf8"))
    for (const [key, value] of Object.entries(body)) assert.deepEqual(data[key], value)
  }
}

test("the published client encodes every unary HTTP operation before delivery", { timeout: 120000 }, async t => {
  const client = await launch(t, true)
  const errors = []
  let examined = 0
  for (const row of routes) {
    const [name] = row
    if (separate.has(name)) continue
    const ticket = await client.send("start", sample(row))
    try {
      const request = await client.send("request", { ticket, wait: 2000 })
      verify(request, row)
    } catch (error) {
      errors.push([name, error.message])
    } finally {
      await client.send("cancel", { ticket })
    }
    examined++
  }
  await client.close()
  t.diagnostic(JSON.stringify({ examined, errors }))
  assert.equal(examined, 207)
  assert.deepEqual(errors, [])
})

if (effect) test("Effect encodes nested configuration and an imported timeline and rejects invalid dates before sending", { timeout: 20000 }, async t => {
  const client = await launch(t, true)
  const profile = structuredClone(routes.find(([name]) => name === "experimental.mcp.add"))
  profile[4].config = {
    type: "remote", url: "https://example.invalid/mcp", pool: false,
    timeout: { catalog: 321 }, oauth: { client_id: "example", callback_port: 3010 }
  }
  const timeline = structuredClone(routes.find(([name]) => name === "experimental.session.import"))
  timeline[4].messages.push({ id: "msg_idle", time: { created: 5 }, type: "idle", outcome: "succeeded" })
  for (const row of [profile, timeline]) {
    const ticket = await client.send("start", sample(row))
    verify(await client.send("request", { ticket, wait: 4000 }), row)
    await client.send("cancel", { ticket })
  }
  assert.deepEqual(await client.call("session.view", { sessionID: "ses_test", idle: "today" }, "invalid", true),
    { state: "failed" })
  await client.close()
})

if (process.argv[3]) test("classify the public operation catalog without dispatch", { timeout: 20000 }, async t => {
  const api = JSON.parse(readFileSync(process.argv[3], "utf8"))
  if (!Array.isArray(api)) {
    for (const [name, verb, path] of routes) {
      assert.equal(api.paths[path]?.[verb.toLowerCase()]?.operationId, name)
    }
  }
  const names = Array.isArray(api) ? api.map(row => Array.isArray(row) ? row[0] : row) : Object.values(api.paths).flatMap(path =>
    Object.values(path).flatMap(value => value?.operationId ? [value.operationId] : [])
  )
  assert.ok(names.every(name => typeof name === "string" && name.length > 0))
  assert.equal(new Set(names).size, 216)
  assert.equal(names.length, 216)
  const client = await launch(t)
  const supported = await client.send("inspect", names)
  assert.equal(supported.length, names.length)
  const missing = names.filter((name, i) => !supported[i]).sort()
  t.diagnostic(JSON.stringify({ available: names.length - missing.length, missing }))
  assert.ok(supported[names.indexOf("session.create")])
  assert.ok(supported[names.indexOf("event.subscribe")])
  assert.equal(supported[names.indexOf("session.message.list")], "message.list")
  assert.equal(supported[names.indexOf("fs.read")], "file.read")
  for (const suffix of ["create", "list", "metadata"]) {
    const method = "experimental.session.side." + suffix
    assert.equal(supported[names.indexOf(method)], method)
  }
  assert.deepEqual(missing, [
    "experimental.generate.textLegacy", "experimental.machine.link", "experimental.mcp.client",
    "experimental.persistentPty.connect", "pty.connect", "rpc.call"
  ])
  await client.close()
})
