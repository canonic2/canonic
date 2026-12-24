// Give each connection a new private HTTP listener. The Rust publisher
// owns the checkpoint and handles each decoded JSON-RPC request.
import assert from "node:assert/strict"
import { createInterface } from "node:readline"
import { McpClient } from "@opencode/core/mcp/client"
import { Effect, References, Stream } from "effect"
import { FetchHttpClient } from "effect/http"

const input = createInterface({ input: process.stdin, crlfDelay: Infinity })
const lines = input[Symbol.asyncIterator]()
const send = message => process.stdout.write(JSON.stringify(message) + "\n")
const read = async () => JSON.parse((await lines.next()).value)

async function receive(cursor, size) {
  const path = "/mcp/" + crypto.randomUUID()
  let pending = false
  const server = Bun.serve({
    hostname: "127.0.0.1", port: 0, maxRequestBodySize: 65536,
    async fetch(req) {
      const url = new URL(req.url)
      if (pending || req.method !== "POST" || url.pathname !== path || url.search)
        return new Response(null, { status: 404 })
      pending = true
      try {
        const request = await req.json()
        assert.equal(request.jsonrpc, "2.0")
        send({ request })
        return Response.json(await read(), { headers: { "Cache-Control": "no-store" } })
      } finally {
        pending = false
      }
    },
    error: () => new Response(null, { status: 500 }),
  })
  try {
    return await poll("http://127.0.0.1:" + server.port + path, cursor, size)
  } finally {
    await server.stop(true)
  }
}

function poll(endpoint, cursor, size) {
  const fetch = (url, init) => {
    // The installed client skips the codemode query on loopback.
    assert.equal(String(url), endpoint)
    return globalThis.fetch(url, { ...init, redirect: "error" })
  }
  return Effect.runPromise(Effect.gen(function* () {
    const connection = yield* McpClient.connect({
      server: "events", directory: process.cwd(), roots: false, events: true,
      target: { type: "remote", url: new URL(endpoint),
        config: { type: "remote", url: endpoint, codemode: true, protocol: "2026-07-28" } },
    })
    const entries = yield* connection.events.list()
    assert.deepEqual(entries.map(item => item.name), ["updated"])
    const received = []
    const selection = { name: "updated", arguments: { key: "docs" }, cursor, maxAgeMs: 100 }
    yield* connection.events.stream(selection).pipe(Stream.take(size),
      Stream.runForEach(event => Effect.sync(() => { received.push(event) })))
    return received
  }).pipe(
    Effect.scoped, Effect.timeout("5 seconds"), Effect.provideService(FetchHttpClient.Fetch, fetch),
    Effect.provideService(References.MinimumLogLevel, "Error"),
  ))
}

let stage = "start"
try {
  let { cursor } = await read()
  for (const id of ["1", "2", "4"]) {
    stage = id
    const gap = id === "4"
    const events = await receive(cursor, gap ? 4 : 3)
    assert.deepEqual(events.map(event => event.type), gap
      ? ["active", "heartbeat", "event", "heartbeat"]
      : ["active", "event", "heartbeat"])
    assert.equal(events[0].truncated, gap)
    if (gap) {
      assert.notEqual(events[0].cursor, cursor)
      assert.equal(events[0].cursor, events[1].cursor)
    } else {
      assert.equal(events[0].cursor, cursor)
    }
    const event = events.at(-2)
    assert.equal(event.eventId, id)
    assert.equal(event.data.change, Number(id))
    assert.equal(event.cursor, events.at(-1).cursor)
    assert.notEqual(event.cursor, cursor)
    cursor = event.cursor
  }
  send({ complete: true, cursor })
} catch {
  send({ stage })
  process.exitCode = 1
} finally {
  input.close()
  process.stdin.pause()
}
