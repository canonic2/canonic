// Run directly with Node and an isolated fixture directory containing
// an installed Effect 4 runtime. Never infer project or global packages.
import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { readFileSync } from "node:fs"
import { createRequire } from "node:module"
import { isAbsolute, join } from "node:path"
import { createInterface } from "node:readline"
import { test } from "node:test"
import { fileURLToPath, pathToFileURL } from "node:url"

const root = process.argv[2]
assert.ok(root && isAbsolute(root))
const runtime = createRequire(join(root, "fixture.cjs")).resolve("effect")
assert.ok(runtime.startsWith(join(root, "node_modules") + "/") ||
  runtime.startsWith(join(root, "node_modules") + "\\"))
const runner = fileURLToPath(new URL("../../agent-kit-plugins/src/plugin/runner.mjs", import.meta.url))
const entry = fileURLToPath(new URL("./fixtures/opencode-effect.mjs", import.meta.url))
const args = [runner, pathToFileURL(runtime).href]
if (process.argv[3] === "--opencode") {
  const pkg = join(root, "node_modules", "@opencode", "plugin")
  const metadata = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"))
  assert.equal(metadata.name, "@opencode/plugin")
  assert.equal(metadata.version, "2.7.0")
  for (const path of [metadata.exports["./effect"].import, metadata.exports["./*"].import.replace("*", "rpc")]) {
    assert.ok(path.startsWith("./") && !path.includes(".."))
    args.push(pathToFileURL(join(pkg, path)).href)
  }
} else assert.equal(process.argv[3], undefined)

function start(t, reject = false, peer) {
  const child = spawn(process.execPath, args, {
    cwd: root, env: {}, stdio: ["pipe", "pipe", "inherit"]
  })
  t.after(() => child.kill())
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
  const writes = []
  const events = []
  let methods
  let sequence = 0
  const send = frame => child.stdin.write(JSON.stringify(frame) + "\n")

  async function invoke(action, payload) {
    const id = ++sequence
    send({ id, action, payload })
    for (;;) {
      const line = await lines.next()
      assert.equal(line.done, false, action)
      const reply = JSON.parse(line.value)
      if (reply.failed || (action === "close" && !reply.check)) child.stdin.end()
      if (reply.failed) throw Error("Plugin failed during " + action)
      assert.equal(reply.id, id)
      if (reply.event) {
        events.push(reply.event)
        continue
      }
      methods = reply.rpcs
      if (reply.interrupted) return "interrupted"
      if (!reply.check) return reply.value
      if (reply.check.peer) {
        assert.equal(reply.check.peer, "counter")
        assert.equal(reply.check.method, "add")
        const response = await peer.invoke("rpc", {
          id: reply.check.peer, method: reply.check.method, input: reply.check.input
        })
        send({ id, result: response.body })
        continue
      }
      const { service, args } = reply.check
      if (service === "storage.get" && args[0] === "interrupt") {
        // Interrupt with a validation frame in flight, then finish that
        // exchange so the next request must still see its own reply.
        send({ abort: id })
        send({ id, result: {} })
      } else if (service === "storage.set") {
        writes.push(args)
        send({ id, result: {} })
      } else {
        assert.equal(service, "storage.get")
        assert.deepEqual(args, ["factor"])
        send({ id, result: { value: 2 } })
      }
    }
  }
  return {
    writes, events, invoke,
    get methods() { return methods },
    open: () => invoke("open", {
      id: "sample.effects", entry, options: { profile: "session", reject, remote: !!peer },
      location: { directory: "/work" },
      host: {
        services: ["storage.set", "storage.get"], capacity: 4, effect: runtime,
        peers: peer ? [["counter", "add"]] : []
      }
    }),
    exit: once(child, "exit")
  }
}

test("Effect 4 registers handlers, streams, tools and finalizers", { timeout: 20000 }, async t => {
  const run = start(t)
  const manifest = await run.open()
  assert.deepEqual(run.writes, [["loaded", "session"]])
  assert.deepEqual(manifest.hooks, ["session.context"])
  assert.equal(manifest.tools[0].inputSchema.type, "object")
  assert.deepEqual(await run.invoke("agents", { agents: [] }), {
    agents: [{ id: "demo", description: "Example" }], defaultID: null
  })
  assert.deepEqual(await run.invoke("event", { type: "session.created" }), { delivered: 0 })
  assert.deepEqual(await run.invoke("event", { type: "config.updated", id: "evt_1" }), { delivered: 1 })
  assert.deepEqual(await run.invoke("hook", { name: "session.context", event: {} }), { observed: ["evt_1"] })
  assert.deepEqual(await run.invoke("execute", { name: "double", input: { value: 4 } }), {
    result: { output: { twice: 8 } }, progress: [{ value: 4 }]
  })
  await run.invoke("close", null)
  assert.deepEqual(run.writes, [["loaded", "session"], ["unloaded", true]])
  assert.deepEqual(await run.exit, [0, null])
})

test("Effect RPC keeps typed calls, errors and live streams distinct from wire JSON", { timeout: 20000 }, async t => {
  const run = start(t)
  await run.open()
  assert.deepEqual(run.methods, { counter: ["add"] })
  const call = value => run.invoke("rpc", { id: "counter", method: "add", input: { value } })
  assert.deepEqual(await call("4"), { status: 200, body: { output: { value: "5" } } })
  assert.equal((await call(5)).body.type, "rpc.invalid_input")
  assert.deepEqual(await call("-2"), {
    status: 400, body: { _tag: "RpcError", type: "negative", message: "Below zero", data: "-2" }
  })
  assert.equal((await call("100")).body.type, "rpc.invalid_output")
  const local = (value, emit = false) => run.invoke("hook", {
    name: "session.context", event: { input: { value }, emit }
  })
  assert.deepEqual((await local(-3)).result, { type: "negative", message: "Below zero", data: -3 })
  assert.deepEqual((await local(99)).result, { type: "rpc.internal", message: "RPC failed" })
  assert.equal((await local("3")).result.type, "rpc.invalid_input")
  const first = await local(4, true)
  assert.deepEqual(first.result, { value: 5 })
  assert.deepEqual(first.changes, [{ value: 5 }])
  assert.equal(run.events[0].type, "rpc.counter.changed")
  assert.deepEqual(run.events[0].data, { value: "5" })
  // A stopped stream must release its queue, even past the host's capacity.
  for (let i = 5; i < 11; i++) assert.deepEqual((await local(i, true)).changes, first.changes)
  assert.equal(run.events.length, 7)
  await run.invoke("close", null)
  assert.deepEqual(run.methods, {})
  assert.deepEqual(await run.exit, [0, null])
})

test("Effect subclients call another process and receive only forwarded events", { timeout: 20000 }, async t => {
  const source = start(t)
  await source.open()
  const reader = start(t, false, source)
  await reader.open()
  assert.deepEqual(reader.methods, {})
  const hook = event => reader.invoke("hook", { name: "session.context", event })
  assert.deepEqual((await hook({ input: { value: -4 } })).result,
    { type: "negative", message: "Below zero", data: -4 })
  assert.deepEqual((await hook({ input: { value: 4 } })).result, { value: 5 })
  await source.invoke("hook", { name: "session.context", event: { input: { value: 7 }, emit: true } })
  assert.deepEqual(source.events[0].data, { value: "8" })
  assert.deepEqual(await reader.invoke("rpcEvent", source.events[0]), { delivered: 1 })
  assert.deepEqual((await hook({ observe: true })).changes, [{ value: 8 }])
  assert.deepEqual(await reader.invoke("rpcEvent", source.events[0]), { delivered: 0 })
  assert.deepEqual(reader.events, [])
  for (const child of [reader, source]) {
    await child.invoke("close", null)
    assert.deepEqual(await child.exit, [0, null])
  }
})

test("interrupts stop running Effects without closing the plugin scope", { timeout: 20000 }, async t => {
  const run = start(t)
  await run.open()
  const call = value => run.invoke("rpc", { id: "counter", method: "add", input: { value } })
  const tool = value => run.invoke("execute", { name: "double", input: { value } })
  assert.equal(await call("88"), "interrupted")
  assert.equal(await tool(88), "interrupted")
  assert.equal((await call("2")).body.output.value, "3")
  assert.equal((await tool(3)).result.output.twice, 6)
  assert.deepEqual(run.writes, [["loaded", "session"]])
  await run.invoke("close", null)
  assert.deepEqual(run.writes, [["loaded", "session"], ["unloaded", true]])
  assert.deepEqual(await run.exit, [0, null])
})

test("Effect backend handlers and disposal share the host scope", { timeout: 20000 }, async t => {
  const run = start(t)
  await run.open()
  const review = await run.invoke("backends", null)
  assert.equal(review.items.websearch.selected, "notes")
  const invoke = () => run.invoke("backend", {
    name: "websearch", id: "notes", action: "execute",
    reviewed: review.revision, input: { query: "draft" }
  })
  assert.deepEqual(await invoke(), { status: "returned", value: [{ title: "draft", content: "result" }] })
  await run.invoke("hook", { name: "session.context", event: { dispose: true } })
  assert.deepEqual(await invoke(), { status: "stale" })
  assert.deepEqual((await run.invoke("backends", null)).items.websearch.entries, [])
  await run.invoke("close", null)
  assert.deepEqual(await run.exit, [0, null])
})

test("failed setup closes the scope exactly once", { timeout: 20000 }, async t => {
  const run = start(t, true)
  await assert.rejects(run.open, /Plugin failed during open/)
  assert.deepEqual(run.writes, [["loaded", "session"], ["unloaded", true]])
  assert.deepEqual(await run.exit, [0, null])
})
