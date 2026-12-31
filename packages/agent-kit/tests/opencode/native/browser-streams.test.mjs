// A real pair of plugin multiplexers. Each approved target uses a private
// in-memory stream. The connector never touches a network or browser.
import assert from "node:assert/strict"
import { PassThrough } from "node:stream"
import { test } from "node:test"
import { StreamMux, StreamWire } from "@opencode/plugin-browser/experimental/stream"
import { binarySocket, browserStreams } from "../../../crates/agent-kit-opencode/src/opencode/sdk/browser.mjs"

class Socket extends EventTarget {
  readyState = 1
  bufferedAmount = 0
  sent = []

  send(data) {
    this.sent.push(StreamWire.decodeFrame(data).type)
    const bytes = data.slice().buffer
    queueMicrotask(() => this.peer.dispatchEvent(new MessageEvent("message", { data: bytes })))
  }

  close(code = 1000, reason = "") {
    if (this.readyState !== 1) return
    for (const socket of [this, this.peer]) {
      socket.readyState = 3
      socket.dispatchEvent(Object.assign(new Event("close"), { code, reason }))
    }
  }
}

function pair(approve) {
  const a = new Socket()
  const b = new Socket()
  a.peer = b
  b.peer = a
  const config = { streamWindowBytes: 4096, maxStreams: 1, heartbeatIntervalMs: 0 }
  const calls = []
  const server = StreamMux.createServerMux(binarySocket(b), {
    ...config,
    policy: Object.freeze({}),
    async connect(target) {
      calls.push(target)
      return new PassThrough()
    }
  })
  const client = browserStreams({ StreamMux }, binarySocket(a), approve, config)
  return { client, server, calls, frames: a.sent }
}

const target = { host: "preview.invalid", port: 4100 }

test("only the approved immutable target can exchange data through both windows",
  { timeout: 5000 }, async () => {
    const { client, server, calls, frames } = pair(async item => {
      assert.ok(Object.isFrozen(item))
      return item.host === target.host && item.port === target.port
    })
    try {
      await assert.rejects(client.open({ ...target, port: 0 }))
      await assert.rejects(client.open({ ...target, host: "other.invalid" }))
      assert.deepEqual(calls, [])
      const draft = { ...target }
      const pending = client.open(draft)
      draft.host = "other.invalid"
      const duplex = await pending
      await assert.rejects(client.open(target))
      assert.deepEqual(calls, [target])
      const bytes = Buffer.from(Array.from({ length: 32917 }, (_, i) => i % 251))
      const received = []
      duplex.end(bytes)
      for await (const chunk of duplex) received.push(chunk)
      assert.ok(Buffer.concat(received).equals(bytes))
      assert.ok(frames.includes(StreamWire.FrameType.WINDOW_UPDATE))
      assert.equal(client.bufferedBytes(), 0)
    } finally {
      client.close()
      server.close()
    }
    await Promise.all([server.closed, client.closed])
  })

test("closing or cancelling a pending review never dispatches an open", { timeout: 2000 }, async () => {
  const review = Promise.withResolvers()
  const signals = []
  const { client, server, calls, frames } = pair((_item, signal) => {
    signals.push(signal)
    return review.promise
  })
  const controller = new AbortController()
  const cancelled = client.open(target, controller.signal)
  controller.abort()
  await assert.rejects(cancelled)
  const closed = client.open(target)
  client.close()
  await assert.rejects(closed)
  assert.equal(signals.length, 2)
  assert.ok(signals.every(s => s.aborted))
  review.resolve(true)
  await Promise.resolve()
  server.close()
  assert.deepEqual(calls, [])
  assert.ok(!frames.includes(StreamWire.FrameType.OPEN))
})

test("a failed reviewer cannot expose private details or publish a target", async () => {
  const { client, server, calls } = pair(() => { throw Error("private reviewer") })
  try {
    await assert.rejects(client.open(target), { message: "Browser destination unavailable" })
    assert.deepEqual(calls, [])
  } finally {
    client.close()
    server.close()
  }
})
