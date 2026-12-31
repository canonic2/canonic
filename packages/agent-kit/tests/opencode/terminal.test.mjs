import assert from "node:assert/strict"
import { EventEmitter, once } from "node:events"
import { test } from "node:test"
import * as codec from "@opencode/client/solid"
import WebSocket, { WebSocketServer } from "ws"
import { bind, bindLocal } from "../../crates/agent-kit-opencode-client/src/opencode/api/terminal/port.mjs"

const size = { cols: 110, rows: 36 }
const attached = { type: "attached", info: { size }, role: "controller", inputProtocol: 1 }
const replay = { type: "replay_complete" }
const attachmentID = "terminal-one"
const grant = () => true
const options = { timeout: 10000 }

async function pair(t, role = "controller", expected) {
  const server = new WebSocketServer({ host: "127.0.0.1", port: 0, maxPayload: 2048 })
  t.after(() => {
    for (const peer of server.clients) peer.terminate()
    server.close()
  })
  await once(server, "listening")
  const url = "http://127.0.0.1:" + server.address().port
  const accepted = once(server, "connection")
  const ptyID = "pty_test"
  let requested = 0
  const api = { experimental: { persistentPty: {
    async connectToken(input) {
      assert.equal(input.ptyID, ptyID)
      assert.equal(++requested, 1)
      return { ticket: "temporary", expires_in: 30 }
    }
  } } }
  const client = codec.createPersistentPtyClient(api, {
    url,
    openSocket(address) {
      assert.equal(address.protocol, "ws:")
      assert.equal(address.host, new URL(url).host)
      assert.equal(address.pathname, "/api/experimental/persistent-pty/" + ptyID + "/connect")
      assert.equal(address.searchParams.get("cursor"), "29")
      assert.equal(address.searchParams.get("attachment_id"), attachmentID)
      assert.equal(address.searchParams.get("ticket"), "temporary")
      return new WebSocket(address, { followRedirects: false, maxPayload: 2048 })
    }
  })
  const socket = await client.connect({ ptyID, attachmentID, cursor: 29 })
  assert.equal(requested, 1)
  let current = true
  const events = new EventEmitter()
  const port = bind({
    codec, socket, role, attachmentID, expected, limit: expected ? 1024 : 256, current: () => current,
    receive: value => events.emit("next", value)
  })
  t.after(port.close)
  const [peer] = await accepted
  async function next(value) {
    const delivered = once(events, "next", { signal: t.signal })
    peer.send(value instanceof Uint8Array ? value : JSON.stringify(value))
    return (await delivered)[0]
  }
  return { port, peer, next, revoke() { current = false } }
}

test("the published socket and codecs preserve replay, size, output bytes and exit", options, async t => {
  const { port, peer, next } = await pair(t)
  const bytes = Uint8Array.of(0, 65, 0xff)
  assert.equal(port.send(size, bytes, grant), false)
  assert.deepEqual(await next(attached), attached)
  assert.equal(port.send(size, bytes, grant), false)
  assert.deepEqual(await next(bytes), { type: "output", bytes, replay: true })
  assert.deepEqual(await next(replay), replay)
  assert.deepEqual(await next(bytes), { type: "output", bytes, replay: false })
  assert.equal(port.send(size, bytes, () => false), false)
  assert.equal(port.send(size, new Uint8Array(256), grant), false)
  for (const payload of [bytes, undefined]) {
    const received = once(peer, "message", { signal: t.signal })
    assert.ok(port.send(size, payload, approval => {
      assert.deepEqual(approval, { size, attachmentID, data: payload })
      approval.data?.fill(1)
      assert.equal(port.send(size, bytes, grant), false)
      return true
    }))
    const [data, binary] = await received
    assert.ok(binary)
    assert.deepEqual(new Uint8Array(data), codec.persistentPtyFrame(size, payload))
  }
  for (const event of [
    { type: "resized", ...size, checkpoint: "eA==" },
    { type: "title_changed", title: "demo" },
    { type: "foreground_process_changed", process: null },
    { type: "exited", exitCode: 7 }
  ]) assert.deepEqual(await next(event), event)
  assert.ok(port.signal.aborted)
  assert.equal(port.send(size, bytes, grant), false)
})

test("the caller can only narrow socket authority and must renegotiate framing", options, async t => {
  for (const role of ["observer", "controller"]) {
    const { port, next } = await pair(t, role)
    await next({ ...attached, inputProtocol: role === "observer" ? 1 : 2 })
    await next(replay)
    await next({ type: "controller_changed", attachmentID })
    assert.equal(port.send(size, undefined, grant), false)
    port.close()
  }
})

test("a new controller blocks further input and stale authority fails during review", options, async t => {
  const { port, next, revoke } = await pair(t)
  await next(attached)
  await next(replay)
  await next({ type: "controller_changed", attachmentID: "second" })
  assert.equal(port.send(size, undefined, grant), false)
  await next({ type: "controller_changed", attachmentID })
  assert.equal(port.send(size, undefined, () => { revoke(); return true }), false)
  assert.ok(port.signal.aborted)
})

test("unknown, out-of-order and oversized messages close the binding", options, async t => {
  for (const message of ["{}", JSON.stringify(replay), new Uint8Array(257), "x".repeat(257)]) {
    const { port, peer } = await pair(t)
    const closed = once(port.signal, "abort", { signal: t.signal })
    peer.send(message)
    await closed
    assert.equal(port.send(size, undefined, grant), false)
  }
})

const expected = { cursor: 29, ptyID: "pty_test", sessionID: "ses_demo" }
const modern = {
  ...attached, attachmentID, generation: 1, info: { size, id: expected.ptyID, sessionID: expected.sessionID },
  replay: { requestedOffset: 29, availableOffset: 31, endOffset: 33, truncated: true }
}

test("native replay reports a lost prefix, survives keepalive and tracks subsequent bytes", options, async t => {
  const { port, next } = await pair(t, "controller", expected)
  const active = await next(modern)
  assert.deepEqual(active.replay, modern.replay)
  assert.equal(active.generation, 1)
  assert.equal((await next(Uint8Array.of(2, 3))).cursor, 33)
  assert.deepEqual(await next({ ...replay, endOffset: 33 }), { ...replay, endOffset: 33 })
  assert.deepEqual(await next({ type: "keepalive" }), { type: "keepalive" })
  assert.equal((await next(Uint8Array.of(4))).cursor, 34)
  await next({ type: "controller_changed", attachmentID: "second", generation: 2 })
  assert.equal(port.send(size, undefined, grant), false)
  const exit = { type: "exited", exitCode: 7, finalOffset: 34 }
  assert.deepEqual(await next(exit), exit)
  assert.ok(port.signal.aborted)
})

test("a foreign attachment, incomplete replay or stale controller closes the socket", options, async t => {
  for (const [initial, messages] of [
    [{ ...modern, attachmentID: "second" }, []],
    [{ ...modern, info: { ...modern.info, sessionID: "ses_other" } }, []],
    [{ ...modern, replay: { ...modern.replay, requestedOffset: 28 } }, []],
    [modern, [{ ...replay, endOffset: 33 }]],
    [modern, [{ type: "controller_changed", attachmentID, generation: 0 }]]
  ]) {
    const { port, peer } = await pair(t, "controller", expected)
    const closed = once(port.signal, "abort", { signal: t.signal })
    for (const message of [initial, ...messages]) peer.send(JSON.stringify(message))
    await closed
    assert.equal(port.send(size, undefined, grant), false)
  }
})

function local(cursor) {
  const socket = new EventTarget()
  const received = [], sent = []
  socket.readyState = 1
  socket.bufferedAmount = 0
  socket.close = () => { socket.readyState = 3 }
  socket.send = text => sent.push(text)
  let active = true
  const port = bindLocal({
    socket, cursor, limit: 32, current: () => active,
    receive: value => received.push(value)
  })
  const message = data => socket.dispatchEvent(new MessageEvent("message", { data }))
  const marker = cursor => message(new TextEncoder().encode("\0" + JSON.stringify({ cursor })).buffer)
  return { received, sent, message, marker, port, socket, revoke() { active = false } }
}

test("local sockets release bounded UTF-16 replay once and review live text before sending", () => {
  const { received, sent, message, marker, port, socket, revoke } = local(2)
  message("🌒")
  message("雪")
  assert.deepEqual(received, [])
  assert.equal(port.send("x", grant), false)
  marker(9)
  message("🌒")
  assert.deepEqual(received, [
    { type: "replay", text: "🌒雪", missing: 4, cursor: 9 },
    { type: "output", text: "🌒", cursor: 11 }
  ])
  assert.ok(port.send("ok", item => {
    assert.deepEqual(item, { text: "ok", cursor: 11 })
    assert.equal(port.send("reentrant", grant), false)
    return true
  }))
  assert.equal(port.send("unpaired\uD800", grant), false)
  socket.bufferedAmount = 30
  assert.equal(port.send("雪", grant), false)
  socket.bufferedAmount = 0
  assert.equal(port.send("stale", () => { revoke(); return true }), false)
  assert.ok(port.signal.aborted)
  assert.deepEqual(sent, ["ok"])
})

test("local malformed input and rewind close the stream without publishing partial replay", () => {
  assert.throws(() => local(-2))
  for (const cursor of [0, -1, 4.1, Number.MAX_SAFE_INTEGER + 1]) {
    const { received, marker, port, message } = local(0)
    message("a")
    marker(cursor)
    assert.ok(port.signal.aborted)
    assert.deepEqual(received, [])
  }
  const full = local(0)
  full.message("x".repeat(30))
  full.message("雪")
  assert.ok(full.port.signal.aborted)
  const end = local(-1)
  end.marker(47)
  assert.deepEqual(end.received, [{ type: "replay", text: "", cursor: 47, missing: 0 }])
  end.marker(47)
  assert.ok(end.port.signal.aborted)
})
