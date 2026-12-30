import assert from "node:assert/strict"
import { Database } from "bun:sqlite"
import { appendFileSync, existsSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { createServer } from "node:net"
import { posix } from "node:path"
import { CodeModeBun } from "@opencode/core/codemode/bun"
import { CodeMode, Tool } from "@opencode/codemode"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { CodeModeFile } from "@opencode/core/codemode/file"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { FileWrite } from "@opencode/core/file-write"
import { FileMutation } from "@opencode/core/file-mutation"
import { Permission } from "@opencode/core/permission"
import { Effect, Schema, Stream } from "effect"
import { execute, open } from "./cells.mjs"
import { checkpoints } from "./checkpoints.mjs"

const blobs = new Map()
let loads = 0
const store = {
  put(bytes) {
    const key = String(blobs.size)
    blobs.set(key, new Uint8Array(bytes))
    return key
  },
  get(key) {
    ++loads
    return blobs.get(key)
  },
}
let changes = 0
const started = Promise.withResolvers()
const attempts = []
const definition = { description: "Local fixture", input: Schema.Struct({}), output: Schema.Number }
const tools = {
  change: Tool.make({ ...definition, execute: () => Effect.sync(() => ++changes) }),
  read: Tool.make({ ...definition, execute: Tool.idempotent((_, ctx) => {
    attempts.push(ctx.key)
    if (ctx.again) return Effect.succeed(7)
    started.resolve()
    return Effect.never
  }) }),
}
const runtime = () => CodeMode.make({
  tools, limits: { maxToolCalls: 2, maxOutputBytes: 4096, timeoutMs: 8000 },
})
const records = new Map()
let current = true
const options = {
  CodeMode, run: Effect.runPromise, scope: "work", revision: "tools-1",
  maxBytes: 1024 * 1024, current: () => current, store,
  authorize: event => event.code !== "return 0",
  claim({ ticket }) {
    const record = records.get(ticket)
    records.delete(ticket)
    return record
  },
}
function start(extra) {
  return open({ ...options, runtime: runtime(), ...extra })
}

// Use a real TCP connection. Drop it only after the file service has
// staged the first bytes, so an early request refusal cannot pass.
async function interrupted(session, mutations) {
  const path = "/" + crypto.randomUUID()
  const saved = "cell-saved-" + crypto.randomUUID()
  const temp = saved + ".staging"
  writeFileSync(saved, "prior", { flag: "wx", mode: 0o600 })
  let pending
  let requests = 0
  const server = createServer(socket => {
    let headers = ""
    function receive(data) {
      headers += data.toString("latin1")
      if (headers.length > 8192) return socket.destroy()
      if (!headers.includes("\r\n\r\n")) return
      socket.off("data", receive)
      if (!headers.startsWith("GET " + path + " HTTP/1.1\r\n") || requests >= 2) return socket.destroy()
      const prefix = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n"
      if (++requests === 1) {
        pending = socket
        console.log("stream")
        socket.write(prefix + "abc")
      } else {
        socket.end(prefix + "abcdef")
      }
    }
    socket.on("data", receive)
  })
  const original = mutations.writeStream
  let staged = 0
  mutations.writeStream = ({ content }) => Effect.gen(function* () {
    writeFileSync(temp, "", { flag: "wx", mode: 0o600 })
    yield* Stream.runForEach(content, chunk => Effect.sync(() => {
      appendFileSync(temp, chunk)
      staged += chunk.byteLength
      if (requests === 1 && staged >= 3) {
        console.log("partial")
        pending.end()
      }
    })).pipe(
      // The host has an exact decoded length. Reject a short read even
      // when a transport surfaces a premature close as ordinary EOF.
      Effect.flatMap(() => staged === 6 ? Effect.void : Effect.fail(new Error("short body"))),
      Effect.onExit(exit => Effect.sync(() => {
        if (exit._tag === "Failure") rmSync(temp)
      })),
    )
    renameSync(temp, saved)
    return { bytesWritten: staged }
  })
  try {
    await new Promise((resolve, reject) => {
      server.once("error", reject)
      server.listen(0, "127.0.0.1", resolve)
    })
    const url = "http://127.0.0.1:" + server.address().port + path
    const code = 'try { return await file("output.bin").write(await fetch(' + JSON.stringify(url) + ')) } catch { return "failed" }'
    console.log("disconnect")
    const failed = await session.evaluate(code)
    console.log("rollback")
    assert.equal(failed.value, "failed")
    assert.equal(staged, 3)
    assert.equal(readFileSync(saved, "utf8"), "prior")
    assert.equal(existsSync(temp), false)
    console.log("retry")
    staged = 0
    const restored = await session.evaluate(code)
    assert.equal(restored.value, 6)
    assert.equal(requests, 2)
    assert.equal(readFileSync(saved, "utf8"), "abcdef")
    assert.equal(existsSync(temp), false)
  } finally {
    mutations.writeStream = original
    pending?.destroy()
    server.close()
    rmSync(saved, { force: true })
    rmSync(temp, { force: true })
  }
}

async function durable() {
  console.log("checkpoint")
  const path = "cells-" + crypto.randomUUID() + ".db"
  const build = Effect.runSync(runtime().experimental.session().save()).header.build
  const config = { CodeMode, namespace: "test", build, maxBytes: options.maxBytes, maxBlobBytes: options.maxBytes }
  let db = new Database(path)
  try {
    const writer = checkpoints(db, config).session("work", "tools-1")
    const first = await start(writer)
    assert.equal((await first.evaluate("let n = 9; const add = () => ++n; return add()")).value, 10)
    assert.ok((await first.trim({ all: true })).unloaded.length)
    const ticket = writer.save(await first.save())
    await first.close()
    assert.ok(db.prepare("SELECT COUNT(*) AS n FROM ak_chunks").get().n > 0)
    db.close()
    console.log("reopen")
    db = new Database(path)
    const persisted = checkpoints(db, config)
    const reader = persisted.session("work", "tools-1")
    const restored = await start({ ...reader, ticket })
    await assert.rejects(start({ ...persisted.session("work", "tools-1"), ticket }), { reason: "record" })
    assert.equal((await restored.evaluate("return add()")).value, 11)
    await restored.close()
    reader.release()
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM ak_chunks").get().n, 0)
  } finally {
    db.close()
    rmSync(path, { force: true })
  }
}

async function handles() {
  console.log("handles")
  const files = Environment.makeFiles(Environment.makeMemoryDriver())
  const seed = text => Effect.runPromise(files.write("/sample.txt", new TextEncoder().encode(text)))
  await seed("before")
  const extensions = [CodeModeFile.extension, CodeModeFetch.extension]
  const checked = []
  const received = []
  const environment = { files, id: Environment.localID, path: posix }
  const destination = { environment, absolute: "/output.bin", resource: "output.bin" }
  const directory = { environment, absolute: "/", resource: "." }
  const writer = {
    target: name => name === destination.resource ? Effect.succeed(destination) : Effect.fail(new Error("path")),
    authorize: targets => targets === destination || (targets.length === 1 && targets[0] === destination)
      ? Effect.void : Effect.fail(new Error("target")),
  }
  const mutations = {
    withLock: () => effect => effect,
    write: ({ target, content }) => files.write(target.absolute, content),
    writeStream: ({ content }) => Effect.gen(function* () {
      yield* Stream.runForEach(content, chunk => Effect.sync(() => { received.push(...chunk) }))
      return { bytesWritten: received.length }
    }),
  }
  let enabled = true
  const access = {
    resolve: ({ path }) => path === "." ? Effect.succeed(directory) : Effect.fail(new Error("path")),
    authorizeExternal: targets => targets.length === 1 && targets[0] === directory
      ? Effect.void : Effect.fail(new Error("scope")),
    authorizeRead(name) {
      checked.push(name)
      if (!enabled || name !== "sample.txt") return Effect.fail(new Error("refused"))
      return Effect.succeed({ environment, absolute: "/sample.txt", resource: name })
    }
  }
  const permission = {
    assert: () => Effect.void,
    assertNotDenied: () => Effect.void,
  }
  const services = {
    ...options, revision: "files-1",
    run: (effect, { signal }) => Effect.runPromise(effect.pipe(
      Effect.provideService(CodeModeExecution.Service, {
        sessionID: "ses_demo", agent: "build", messageID: "msg_demo", id: "call_demo",
        signal, progress: () => Effect.void,
      }),
      Effect.provideService(FileAccess.Service, access),
      Effect.provideService(FileWrite.Service, writer),
      Effect.provideService(FileMutation.Service, mutations),
      Effect.provideService(Permission.Service, permission),
    ), { signal }),
  }
  const session = ticket => open({ ...services, ticket, extensions, runtime: CodeMode.make({ extensions }) })
  const first = await session()
  assert.equal((await first.evaluate('const whole = file("sample.txt"); const part = whole.slice(1, -1).slice(-3); return part.path')).value, "sample.txt")
  records.set("range", await first.save())
  await first.close()
  assert.deepEqual(checked, [])
  await seed("0123456")
  console.log("read-slice")
  const restored = await session("range")
  assert.equal((await restored.evaluate("return await part.text()")).value, "345")
  console.log("transfer")
  const original = globalThis.fetch
  const hops = []
  try {
    globalThis.fetch = async (url, init) => {
      const text = init.body ? await new Response(init.body).text() : null
      hops.push([String(url), init.method, text])
      if (hops.length === 1) return new Response(null, { status: 307, headers: { location: "/again" } })
      if (hops.length === 2) return new Response(null, { status: 303, headers: { location: "/done" } })
      return new Response("delivered")
    }
    const reply = await restored.evaluate('const r = await fetch("https://files.invalid/start", { method: "POST", body: part }); return await r.text()')
    assert.equal(reply.value, "delivered")
    assert.deepEqual(hops, [
      ["https://files.invalid/start", "POST", "345"],
      ["https://files.invalid/again", "POST", "345"],
      ["https://files.invalid/done", "GET", null],
    ])
    console.log("download")
    globalThis.fetch = async () => new Response(new ReadableStream({
      start(controller) {
        controller.enqueue(Uint8Array.of(0, 255))
        controller.enqueue(Uint8Array.of(127))
        controller.close()
      }
    }))
    const written = await restored.evaluate('return await file("output.bin").write(await fetch("https://files.invalid/data"))')
    assert.equal(written.value, 3)
    assert.deepEqual(received, [0, 255, 127])
  } finally {
    globalThis.fetch = original
  }
  await interrupted(restored, mutations)
  console.log("revocation")
  enabled = false
  const prior = checked.length
  assert.equal((await restored.evaluate('try { await whole.text(); return false } catch { return true }')).value, true)
  assert.equal(checked.length, prior + 1)
  await restored.close()
  enabled = true
  console.log("legacy")
  const legacy = [CodeModeBun.extension]
  const single = { ...services, revision: "legacy", runtime: CodeMode.make({ extensions: legacy }) }
  assert.equal((await execute(single, "return typeof Bun")).value, "undefined")
  const result = await execute({ ...single, extensions: legacy }, `
    const f = Bun.file("sample.txt")
    const chunk = f.slice(1, 4)
    const count = await Bun.write("output.bin", chunk)
    const files = Array.from(new Bun.Glob("*.txt").scanSync())
    return [f.size, await chunk.text(), count, files.join(",")]
  `)
  assert.equal(JSON.stringify(result.value), JSON.stringify([7, "123", 3, "sample.txt"]))
  const saved = await Effect.runPromise(files.read("/output.bin"))
  assert.equal(new TextDecoder().decode(saved.bytes), "123")
}

try {
  console.log("evaluation")
  const a = await start({ bindings: { base: 4 } })
  await assert.rejects(a.evaluate("return 0"), { reason: "declined" })
  const initialized = await a.evaluate("let count = base + extra; const add = n => count += n; return add(1)", { extra: 2 })
  assert.equal(initialized.value, 7)
  assert.equal((await a.evaluate("return add(2)")).value, 9)
  assert.ok((await a.bindings()).some(b => b.name === "count"))
  console.log("unloading")
  const trimmed = await a.trim({ all: true })
  assert.ok(trimmed.unloaded.length)
  assert.ok(blobs.size)
  records.set("first", await a.save())
  await a.close()
  await assert.rejects(a.evaluate("return 1"), { reason: "closed" })

  console.log("restore")
  const b = await start({ ticket: "first" })
  assert.equal((await b.evaluate("return add(1)")).value, 10)
  assert.ok(loads > 0)
  await b.unload(["count", "add"])
  await assert.rejects(start({ ticket: "first" }), { reason: "record" })
  records.set("foreign", await b.save())
  await assert.rejects(start({ ticket: "foreign", scope: "other" }), { reason: "record" })
  console.log("suspend")
  const result = b.evaluate("const changed = await tools.change({}); return changed + await tools.read({})", {}, "run-1")
  await Promise.race([started.promise, result.then(() => assert.fail("read was never reached"))])
  await assert.rejects(b.save(), { reason: "busy" })
  await b.suspend()
  const ended = await result
  assert.equal(ended.ok, "suspended")
  records.set("pending", ended.record)
  await b.close()

  console.log("resume")
  const c = await start({ ticket: "pending" })
  await assert.rejects(c.evaluate("return 1"), { reason: "pending" })
  const completed = await c.resume()
  assert.equal(completed.value, 8)
  assert.equal(changes, 1)
  assert.equal(attempts.length, 2)
  assert.equal(attempts[0], attempts[1])
  await assert.rejects(c.resume(), { reason: "idle" })
  assert.equal((await c.evaluate("return count")).value, 10)
  current = false
  await assert.rejects(c.save(), { reason: "revoked" })
  await c.close()
  current = true
  await durable()
  await handles()
  console.log("complete")
} catch {
  process.exitCode = 1
}
