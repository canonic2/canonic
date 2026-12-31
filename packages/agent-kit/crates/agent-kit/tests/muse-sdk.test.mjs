// Use a reviewed local Muse SDK entry. No provider binary or sign-in.
import { test as run } from "node:test"
import assert from "node:assert/strict"
import { PassThrough } from "node:stream"
import { once, EventEmitter } from "node:events"
import { fileURLToPath, pathToFileURL } from "node:url"
import { isAbsolute, join } from "node:path"
import { existsSync, mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { connect, environment, preset, session, spawn } from "../../agent-kit-plugins/src/muse/connection.mjs"

const entry = process.env.AGENT_KIT_MUSE_SDK
const test = entry ? run : run.skip
if (entry) assert.ok(isAbsolute(entry))
const sdk = entry && await import(pathToFileURL(entry).href)
const fingerprint = "sha256:" + "a".repeat(64)
const initialization = { clientInfo: { name: "acme", version: "1" }, capabilities: { requestedCapabilities: [] } }

function peer() {
  const incoming = new PassThrough({ encoding: "utf8" })
  const events = new EventEmitter()
  const sent = []
  const send = message => incoming.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n")
  let closed = false
  const transport = {
    incoming,
    async write(line) {
      const frame = JSON.parse(line)
      sent.push(frame)
      if (frame.method === "initialize") {
        send({ id: frame.id, result: { grantedCapabilities: [], schema: { fingerprint, version: 1 } } })
      } else if (frame.method === "approval/decide" || frame.method === "turn/steer") {
        send({ id: frame.id, result: { commandId: frame.params.commandId, status: "accepted" } })
      } else if (frame.method === "session/resume") {
        send({ id: frame.id, error: { code: -32000, message: "private failure", data: { kind: "busy", retryable: true } } })
      }
    },
    close() { closed = true; incoming.end() }
  }
  const open = options => connect(sdk, transport, initialization, {
    fingerprint, events: { notification(frame, proposal) { events.emit("update", frame, proposal) } },
    ...options
  })
  const approval = async (method, params) => {
    const waiting = once(events, "update")
    send({ method, params, emittedAtMs: 123 })
    return (await waiting)[1]
  }
  return { open, approval, sent, closed: () => closed }
}

const choice = { choiceId: "allow", decision: "approved", scope: "once" }
const proposal = index => ({
  sessionId: "s", approvalId: "a", turnId: "t", toolName: "test", availableChoices: [choice],
  currentRequirementId: { approvalId: "a", sourceIndex: index }
})

test("startup must pass host review before initialized", { timeout: 20000 }, async () => {
  for (const options of [{ fingerprint: "other" }, { review: () => false }]) {
    const wire = peer()
    await assert.rejects(wire.open(options), /initialization failed/)
    assert.deepEqual(wire.sent.map(f => f.method), ["initialize"])
    assert.ok(wire.closed())
  }
})

test("native decisions bind scope and requirement, expire on updates and settle once", { timeout: 20000 }, async () => {
  const wire = peer()
  const host = await wire.open()
  try {
    assert.deepEqual(wire.sent[0].params, initialization)
    assert.equal(wire.sent[1].method, "initialized")
    const original = await wire.approval("approval/requested", proposal(0))
    const newer = await wire.approval("approval/updated", proposal(1))
    assert.throws(() => host.decide(original.ticket, choice))
    assert.throws(() => host.decide(newer.ticket, { ...choice, scope: "session" }))
    newer.request.currentRequirementId.sourceIndex = 9
    const action = host.decide(newer.ticket, choice)
    assert.throws(() => host.decide(newer.ticket, choice))
    assert.equal((await action.reply).commandId, action.commandId)
    assert.deepEqual(wire.sent.at(-1).params, {
      sessionId: "s", commandId: action.commandId, approvalId: "a", choiceId: "allow",
      requirementId: { approvalId: "a", sourceIndex: 1 }
    })
    const other = await wire.approval("approval/requested", { ...proposal(0), sessionId: "second" })
    await wire.approval("approval/resolved", { sessionId: "second", approvalId: "a" })
    assert.throws(() => host.decide(other.ticket, choice))
  } finally {
    await host.close()
  }
})

test("an overflow or malformed approval cannot preserve an older grant", { timeout: 20000 }, async () => {
  const wire = peer()
  const host = await wire.open({ pendingLimit: 1 })
  try {
    const first = await wire.approval("approval/requested", proposal(0))
    assert.equal(await wire.approval("approval/requested", { ...proposal(0), sessionId: "second" }), undefined)
    assert.throws(() => host.decide(first.ticket, choice))
    const fresh = await wire.approval("approval/requested", proposal(1))
    assert.equal(await wire.approval("approval/updated", { ...proposal(2), availableChoices: [choice, choice] }), undefined)
    assert.throws(() => host.decide(fresh.ticket, choice))
    assert.equal(wire.sent.length, 2)
  } finally {
    await host.close()
  }
})

test("a native command preserves the prompt and a rejected resume is never replayed", { timeout: 20000 }, async () => {
  const wire = peer()
  const host = await wire.open()
  try {
    const params = { sessionId: "s", expectedTurnId: "turn", input: [{ type: "text", text: " keep spaces " }] }
    const sent = host.command("turn/steer", params)
    assert.equal((await sent.reply).commandId, sent.commandId)
    assert.deepEqual(wire.sent[2].params, { ...params, commandId: sent.commandId })
    const resume = host.command("session/resume", { sessionId: "s" })
    await assert.rejects(resume.reply, { message: "Muse command failed" })
    assert.equal(wire.sent.filter(f => f.method === "session/resume").length, 1)
  } finally {
    await host.close()
  }
  assert.throws(() => host.command("session/start", {}))
})

run("the optional environment and permission presets require explicit grants", () => {
  const inherited = { ACME: "kept" }
  Object.defineProperty(inherited, "Meta_Api_Key", { enumerable: true, get() { assert.fail("inherited billing key read") } })
  assert.deepEqual(environment(inherited), { ACME: "kept", MUSE_NO_AUTO_UPDATE: "1" })
  assert.equal(environment(inherited, { META_API_KEY: "synthetic" }).META_API_KEY, "synthetic")
  assert.deepEqual(Object.keys(inherited), ["ACME", "Meta_Api_Key"])
  for (const mode of ["supervised", "auto", "full"]) assert.throws(() => preset(mode))
  assert.throws(() => preset("edits", { trust: true }))
  const read = preset("readOnly")
  assert.deepEqual(read.requestedCapabilities, [])
  assert.deepEqual(read.args, ["serve", "--disable-write", "--disable-shell", "--no-session-log"])
  assert.ok(!preset("readOnly", { logging: true }).args.includes("--no-session-log"))
  assert.equal(preset("auto", { trust: true }).permissionProfile, ":auto-review")
  const full = preset("full", { trust: true })
  assert.equal(full.permissionProfile, ":unrestricted")
  assert.equal(full.approvalMode, "allowAll")
  assert.ok(full.args.includes("--disable-sandbox"))
})

function child(t, behavior, options = {}, caps = ["sessionMcp"]) {
  const cwd = mkdtempSync(join(tmpdir(), "msp-"))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const launch = {
    command: process.execPath,
    args: [fileURLToPath(new URL("./fixtures/muse-host.mjs", import.meta.url)), behavior],
    env: environment({}), cwd, shutdownTimeoutMs: 5000
  }
  const open = () => spawn(sdk, launch, {
    ...initialization, capabilities: { requestedCapabilities: caps }
  }, { timeoutMs: 20000, fingerprint, ...options })
  return { open, cwd, observed: name => existsSync(join(cwd, name)) }
}

const policy = preset("supervised", { trust: true })
const request = {
  sessionId: "acme", permissionProfile: policy.permissionProfile,
  config: { mcpServers: { acme: { transport: "streamableHttp", mode: "optional",
    url: "https://example.com/mcp", headers: { Authorization: "synthetic" } } } }
}

test("SDK child startup, MCP admission, resume permissions and repeated shutdown", { timeout: 60000 }, async t => {
  const fixture = child(t, "normal")
  const host = await fixture.open()
  try {
    const mode = policy.approvalMode
    const fresh = session(host, "start", { ...request, workspaceRoot: fixture.cwd }, { mode })
    const started = await fresh.reply
    assert.equal(started.result.session.approvalMode.mode, "promptUnmatched")
    assert.ok(!fixture.observed("mode"))
    const resume = session(host, "resume", request, { mode })
    const { result, receipt } = await resume.reply
    assert.equal(result.session.sessionId, "acme")
    assert.equal(receipt.commandId, resume.modeCommandId)
    assert.notEqual(resume.commandId, resume.modeCommandId)
    assert.ok(fixture.observed("mode"))
  } finally {
    const close = host.close()
    assert.equal(close, host.close())
    assert.equal((await close).code, 0)
    assert.equal((await host.exited).code, 0)
  }
  assert.ok(fixture.observed("closed"))
  assert.throws(() => session(host, "resume", request))
})

test("missing grants, wrong sessions and missing projections never receive the mode write", { timeout: 90000 }, async t => {
  for (const behavior of ["unsupported", "wrong", "gap", "mismatch"]) {
    const fixture = child(t, behavior, {}, behavior === "unsupported" ? [] : ["sessionMcp"])
    const host = await fixture.open()
    try {
      const resume = () => session(host, "resume", request, { mode: "promptUnmatched" })
      if (behavior === "unsupported") assert.throws(resume)
      else await assert.rejects(resume().reply)
      assert.equal(fixture.observed("mode"), behavior === "mismatch")
    } finally {
      await host.close()
    }
  }
})

test("startup failure, timeout and cancellation drain the SDK child and redact errors", { timeout: 90000 }, async t => {
  for (const behavior of ["schema", "exit", "silent", "abort"]) {
    const controller = new AbortController()
    const fixture = child(t, behavior, {
      signal: controller.signal,
      timeoutMs: behavior === "silent" ? 1000 : 20000,
      review: () => {
        if (behavior !== "abort") return true
        controller.abort(new Error("private refusal"))
        return new Promise(() => {})
      }
    })
    await assert.rejects(fixture.open(), { message: "Muse initialization failed" })
    if (behavior === "abort" || behavior === "schema") assert.ok(fixture.observed("closed"))
  }
})
