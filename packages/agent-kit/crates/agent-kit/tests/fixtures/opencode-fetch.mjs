// In-memory HTTP peer for the generated client. Reject unexpected routing,
// missing headers and accidental use of the default network transport.
import assert from "node:assert/strict"

globalThis.fetch = () => { throw Error("unexpected request") }
const location = { directory: "/work" }
const info = {
  id: "ses_one", projectID: "p", location, cost: 0,
  time: { created: 1, updated: 1 },
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } }
}
let stream
let connections = 0
let updates = 0
function publish(event) {
  const payload = "data: " + JSON.stringify(event) + "\n\n"
  stream.enqueue(new TextEncoder().encode(payload))
}
function subscribe(request) {
  assert.equal(request.method, "GET")
  assert.equal(request.headers.get("x-turn"), null)
  const body = new ReadableStream({
    start(controller) {
      stream = controller
      publish({ id: "evt_start", type: "server.connected", data: { stream: String(++connections) } })
      publish({ id:"evt_rpc", type:"rpc.notes.edited", data:{ name:"book" }, created:3, location })
      request.signal.addEventListener("abort", () => {
        if (stream === controller) {
          stream = undefined
          controller.close()
        }
      }, { once: true })
    },
    cancel() { stream = undefined }
  })
  return new Response(body, { headers: { "content-type": "text/event-stream" } })
}

export default async function transport(input, init) {
  const request = new Request(input, init)
  const url = new URL(request.url)
  assert.equal(url.origin, "https://example.invalid")
  assert.equal(request.headers.get("x-profile"), "private")
  assert.equal(request.signal.aborted, false)
  if (url.pathname === "/api/event") return subscribe(request)
  if (url.pathname === "/api/rpc/notes/lookup") {
    assert.equal(request.method, "POST")
    assert.equal(request.headers.get("x-turn"), "rpc")
    assert.equal(url.searchParams.get("location[directory]"), "/work")
    const body = await request.json()
    assert.deepEqual(Object.keys(body), ["input"])
    const { default: serve } = await import("./opencode-rpc-peer.mjs")
    return serve(body.input)
  }
  if (url.pathname === "/api/experimental/session/ses_one/log") {
    assert.equal(request.method, "GET")
    assert.equal(url.searchParams.get("after"), "1")
    assert.equal(url.searchParams.get("follow"), "false")
    const items = [
      { id: "evt_two", type: "session.renamed", created: 2,
        durable: { aggregateID: "ses_one", seq: 2, version: 1 },
        data: { sessionID: "ses_one", title: "line\nbreak" } },
      { type: "log.synced", aggregateID: "ses_one", seq: 2 }
    ]
    const body = new ReadableStream({
      start(controller) {
        const bytes = new TextEncoder().encode(items.map(item => "data: " + JSON.stringify(item) + "\n\n").join(""))
        for (let i = 0; i < bytes.length; i += 7) controller.enqueue(bytes.subarray(i, i + 7))
        controller.close()
      }
    })
    return new Response(body, { headers: { "content-type": "text/event-stream" } })
  }
  const turn = request.headers.get("x-turn")
  if (turn === "server") {
    assert.equal(request.method, "GET")
    assert.equal(url.pathname, "/api/info")
    return Response.json({ version: "fixture", pid: 1, urls: [], paths: { tmp: "/tmp" } })
  }
  if (turn === "messages") {
    assert.equal(request.method, "GET")
    assert.equal(url.pathname, "/api/session/ses_one/message")
    return Response.json({ data: [], cursor: {} })
  }
  if (turn === "files" || turn === "permissions") {
    assert.equal(request.method, "GET")
    assert.equal(url.pathname, turn === "files" ? "/api/fs/list" : "/api/session/ses_one/permission")
    return Response.json(turn === "files" ? { location, data: [] } : { data: [] })
  }
  if (turn === "unwatch") {
    assert.equal(request.method, "DELETE")
    assert.equal(url.pathname, "/api/experimental/fs/watch")
    assert.deepEqual(await request.json(), { path: "src" })
    return new Response(null, { status: 204 })
  }
  if (turn === "bytes") {
    assert.equal(request.method, "GET")
    assert.equal(url.pathname, "/api/fs/read/src/main.rs")
    return new Response(Uint8Array.of(0, 255, 1), { headers: { "content-type": "application/octet-stream" } })
  }
  if (turn === "create" || turn === "effect-create") {
    assert.equal(url.pathname, "/api/session")
    assert.equal(request.method, "POST")
    assert.deepEqual(await request.json(), turn === "create" ? { location } : {
      location, agent: null, id: null, metadata: null, model: null,
      parentID: null, permissions: null, title: null
    })
  } else {
    assert.equal(url.pathname, "/api/session/ses_one")
    assert.equal(request.method, "GET")
    if (turn === "reject") throw Error("fixture private transport error")
    if (turn === "notify") {
      publish({ id: ++updates === 1 ? "evt_change" : "evt_change2", type: "config.updated", created: 2, data: ["config"] })
    } else assert.equal(turn, "read")
  }
  return Response.json({ data: info })
}
