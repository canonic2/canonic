// Forward the installed client's actual MCP messages to the Rust session.
import assert from "node:assert/strict"
import { createInterface } from "node:readline"
import { McpClient } from "@opencode/core/mcp/client"
import { Service as Bus, node as busNode } from "@opencode/core/bus"
import { Service as Mcp } from "@opencode/core/mcp/index"
import { Plugin } from "@opencode/core/plugin/mcp-skill"
import { Service as Skill, node as skillNode } from "@opencode/core/skill"
import { compile } from "@opencode/util/effect/layer-node"
import { Effect, Layer, References, Stream } from "effect"
import { FetchHttpClient } from "effect/http"

const endpoint = "https://skills.invalid/mcp"
const input = createInterface({ input: process.stdin, crlfDelay: Infinity })
const lines = input[Symbol.asyncIterator]()
const write = frame => process.stdout.write(JSON.stringify(frame) + "\n")
let stage = "connect"
async function exchange(request) {
  write({ request })
  const line = await lines.next()
  assert.equal(line.done, false)
  return JSON.parse(line.value)
}
async function fetch(url, init) {
  assert.equal(new URL(url).origin, new URL(endpoint).origin)
  return Response.json(await exchange(JSON.parse(init.body)))
}

const attached = {
  async start() {},
  async send(message) { this.onmessage(await exchange(message)) },
  async close() { this.onclose?.() },
}

// Keep the installed skill registry and approval service. Replace only
// the event bus and supply the MCP connection chosen for this generation.
const seen = new Set()
const bus = { publish: () => Effect.void, subscribe: () => Stream.empty }
const registry = compile(skillNode, { replacements: [busNode.replace(Layer.succeed(Bus, bus))] })
const registrations = (client, entries, turn) => Effect.gen(function* () {
  const server = "docs/📚"
  const directory = yield* Skill
  const reads = []
  yield* Plugin.effect().pipe(
    Effect.provideService(Mcp, {
      skills: () => Effect.succeed(entries.map(entry => ({ server, entry }))),
      readSkill: ({ server: origin, entry, ref }) => {
        assert.equal(origin, server)
        reads.push(ref ?? "SKILL.md")
        return client.read(entry, ref)
      },
    }),
    Effect.provideService(Bus, bus),
    Effect.provideService(References.MinimumLogLevel, "Error"),
  )
  const names = []
  for (const { id } of yield* directory.list()) {
    const request = yield* directory.approval(id)
    assert.equal(request.save.length, 1)
    assert.deepEqual(request.resources, [id, request.save[0]])
    names.push(request.save[0])
  }
  assert.deepEqual(reads, [])
  const selected = yield* directory.resolve(server + ":skill://acme/check/SKILL.md")
  assert.equal(selected.id, "docs%2F📚:acme.check")
  const key = (yield* directory.approval(selected.id)).save[0]
  // The embedding product remembers only the approved, versioned key.
  assert.equal(seen.has(key), turn === 1)
  seen.add(key)
  stage = "activation"
  const body = yield* directory.instructions(selected.id)
  assert.ok(body.includes(server) && body.includes("Inspect files."))
  const note = yield* directory.read(selected.id, "notes/Q%26A.md")
  assert.equal(new TextDecoder().decode(note), turn === 2 ? "43" : "42")
  assert.deepEqual(yield* directory.read(selected.id, "notes/Q%26A.md"), note)
  assert.deepEqual(reads, ["SKILL.md", "notes/Q%26A.md"])
  return names.sort()
}).pipe(Effect.provide(registry))

const versions = []
const flow = target => Effect.gen(function* () {
  stage = "connect"
  const { skills } = yield* McpClient.connect({
    server: "docs", directory: process.cwd(), roots: false, skills: true,
    target,
  })
  stage = "list"
  const entries = yield* skills.list()
  assert.deepEqual(entries.map(s => s.frontmatter.name).sort(), ["check", "check", "report"])
  stage = "register"
  const turn = versions.length
  versions.push(yield* registrations(skills, entries, turn))
  stage = "get"
  const check = yield* skills.get("skill://acme/check/SKILL.md")
  stage = "manifest"
  const document = yield* skills.read(check)
  assert.equal(document.verified, true)
  assert.equal(document.frontmatter.name, "check")
  assert.equal(document.body.trim(), "Inspect files.")
  stage = "link"
  const note = yield* skills.read(check, "notes/Q&A.md#answer")
  assert.equal(note.verified, true)
  assert.equal(note.uri, "skill://acme/check/notes/Q%26A.md")
  assert.equal(note.text, turn === 2 ? "43" : "42")
  stage = "generated"
  const report = yield* skills.read(entries.find(s => s.frontmatter.name === "report"))
  assert.equal(report.verified, false)
  assert.equal(report.frontmatter.name, "report")
  assert.equal(report.body.trim(), "Generated on demand.")
})

try {
  for (const target of [
    { type: "remote", url: new URL(endpoint),
      config: { type: "remote", url: endpoint, codemode: true, protocol: "2026-07-28" } },
    { type: "attached", transport: attached, protocol: "2026-07-28" },
    { type: "remote", url: new URL(endpoint),
      config: { type: "remote", url: endpoint, codemode: true, protocol: "2026-07-28" } },
  ]) {
    await Effect.runPromise(flow(target).pipe(
      Effect.scoped, Effect.timeout("12 seconds"), Effect.provideService(FetchHttpClient.Fetch, fetch),
    ))
  }
  write({ complete: true, versions })
} catch {
  write({ stage })
  process.exitCode = 1
} finally {
  input.close()
}
