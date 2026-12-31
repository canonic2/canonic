import assert from "node:assert/strict"
import { test } from "node:test"
import { execute, open } from "../../agent-kit-opencode/src/opencode/sdk/cells.mjs"

test("one-shot execution fixes extensions and bindings before review and respects revocation", async () => {
  const selected = { name: "files" }
  const calls = []
  let current = true
  const setup = {
    scope: "example", revision: "one", extensions: [selected],
    authorize(event) {
      assert.equal(event.action, "execute")
      assert.deepEqual(event.extensions, ["files"])
      event.bindings.n++
      setup.extensions.length = 0
      return true
    },
    runtime: { execute: (code, bindings, options) => () => {
      calls.push({ code, bindings, options })
      return bindings.n
    } },
    run: effect => effect(), current: () => current,
  }
  assert.equal(await execute(setup, "return n", { n: 3 }), 3)
  assert.equal(calls[0].options.extensions[0], selected)
  setup.authorize = () => true
  delete setup.extensions
  await execute(setup, "return n", { n: 4 })
  assert.deepEqual(calls[1].options.extensions, [])
  const stop = new AbortController()
  stop.abort()
  await assert.rejects(execute(setup, "x", {}, stop.signal), { reason: "closed" })
  const active = new AbortController()
  setup.run = (effect, { signal }) => {
    active.abort()
    assert.equal(signal.aborted, true)
    return "discard"
  }
  await assert.rejects(execute(setup, "x", {}, active.signal), { reason: "closed" })
  setup.authorize = () => { current = false; return true }
  await assert.rejects(execute(setup, "x"), { reason: "revoked" })
  assert.equal(calls.length, 2)
})

function host(overrides) {
  const calls = []
  const session = {
    program(code, input) {
      return { run: () => () => {
        calls.push([code, input])
        return { ok: true, value: input }
      } }
    },
    save: () => () => Uint8Array.of(4, 5),
  }
  const options = {
    CodeMode: { toBytes: data => data },
    runtime: { experimental: { session: () => session } },
    run: operation => operation(), scope: "test", revision: "A", maxBytes: 2,
    current: () => true, authorize: () => true, ...overrides,
  }
  return { start: () => open(options), calls, session }
}

test("restored and suspended cells use the current host's selected extensions", async () => {
  const live = { name: "file", open: () => true }
  const store = {}
  const observed = []
  const session = host().session
  function bind(mode, options) {
    observed.push(mode)
    assert.equal(options.store, store)
    assert.equal(options.extensions.length, 1)
    assert.equal(options.extensions[0], live)
  }
  const runtime = { experimental: {
    session(_, options) { bind("new", options); return session },
    restore(_, options) { bind("restore", options); return () => session },
    resume(_, options) {
      bind("resume", options)
      return () => ({ session, programs: [{ program: session.program("next") }] })
    },
  } }
  for (const ticket of [undefined, "idle", "suspended"]) {
    const extensions = [live]
    const cells = await host({
      runtime, store, ticket, extensions,
      authorize() { extensions.length = 0; return true },
      claim: () => ({ scope: "test", revision: "A", bytes: Uint8Array.of(1), kind: ticket, extensions: [] }),
    }).start()
    if (ticket === "suspended") assert.equal((await cells.resume()).ok, true)
    await cells.close()
  }
  assert.deepEqual(observed, ["new", "restore", "resume"])
  await assert.rejects(host({ extensions: {} }).start(), { reason: "configuration" })
})

test("review covers an isolated copy of bindings and revocation closes admission", async () => {
  let live = true
  const reviewed = Promise.withResolvers()
  const vote = Promise.withResolvers()
  const { start, calls } = host({
    current: () => live,
    authorize(event) {
      if (event.action !== "evaluate") return true
      reviewed.resolve(event)
      return vote.promise
    },
  })
  const cells = await start()
  const input = { path: "a" }
  const response = cells.evaluate("read", input)
  input.path = "b"
  assert.deepEqual((await reviewed.promise).bindings, { path: "a" })
  await assert.rejects(cells.evaluate("overlap"), { reason: "busy" })
  live = false
  vote.resolve(true)
  await assert.rejects(response, { reason: "revoked" })
  live = true
  await assert.rejects(cells.evaluate("again"), { reason: "closed" })
  assert.deepEqual(calls, [])
})

test("an approval callback cannot mutate bindings staged for execution", async () => {
  const { start } = host({
    authorize(event) {
      if (event.action === "evaluate") event.bindings.name = "changed"
      return true
    },
  })
  const cells = await start()
  assert.deepEqual((await cells.evaluate("read", { name: "first" })).value, { name: "first" })
  await cells.close()
})

test("close aborts admission and waits for cleanup", async () => {
  const { start, calls } = host({
    authorize(event, signal) {
      if (event.action !== "evaluate") return true
      return new Promise(resolve => signal.addEventListener("abort", () => resolve(true), { once: true }))
    },
  })
  const cells = await start()
  const pending = assert.rejects(cells.evaluate("pending"), { reason: "closed" })
  await Promise.all([cells.close(), pending])
  assert.deepEqual(calls, [])
})

test("wrong scope, incompatible revisions and oversized bytes never reach the runtime", async () => {
  let restored = 0
  for (const change of [{ scope: "other" }, { revision: "B" }, { bytes: new Uint8Array(3) }, { kind: "other" }]) {
    const { start } = host({
      ticket: "record",
      claim: () => ({ scope: "test", revision: "A", kind: "idle", bytes: new Uint8Array(1), ...change }),
      runtime: { experimental: { restore() { ++restored } } },
    })
    await assert.rejects(start(), { reason: "record" })
  }
  assert.equal(restored, 0)
  const { start } = host({ maxBytes: 1 })
  const cells = await start()
  await assert.rejects(cells.save(), { reason: "size" })
  await cells.close()
})

test("a rejected suspension keeps the original run active and excludes a new cell", async () => {
  const { start, session } = host()
  const entered = Promise.withResolvers()
  const finish = Promise.withResolvers()
  session.program = () => ({ run: () => () => {
    entered.resolve()
    return finish.promise
  } })
  session.suspend = () => () => { throw Error("private path") }
  const cells = await start()
  const result = cells.evaluate("change")
  await entered.promise
  await assert.rejects(cells.suspend(), { message: "Code Mode failed" })
  await assert.rejects(cells.evaluate("another"), { reason: "busy" })
  finish.resolve({ ok: true, value: 8 })
  assert.equal((await result).value, 8)
  await cells.close()
})
