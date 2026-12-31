//! Contract checks for native operations that would otherwise run a model.
import { test } from "node:test"
import assert from "node:assert/strict"
import { open } from "../../agent-kit-plugins/src/cursor/sdk.mjs"
import { tasks } from "../../agent-kit-plugins/src/cursor/tasks.mjs"

async function local(overrides = {}) {
  const saved = { cwd: "/work", agentId: "a" }
  const store = { agents: { get: async () => saved } }
  const options = {
    local: { cwd: saved.cwd, settingSources: [] }, systemPrompt: "only the host",
    mcpServers: { acme: { type: "stdio", command: "test" } }, tools: []
  }
  const agent = {
    agentId: "a",
    close() {}, ...overrides
  }
  const sdk = { createAgentPlatform: input => {
    assert.equal(input.localStore, store)
    assert.equal(input.scopedWorkspaceRef, saved.cwd)
    return {
      createAgent(selection) {
        assert.deepEqual(selection, { ...options, local: { ...options.local, store } })
        return agent
      }
    }
  } }
  const session = await open(sdk, { store, storeCwd: saved.cwd, mode: "create", options })
  return { session }
}

test("send, stream, steer and completion stay on one native run", async () => {
  const calls = []
  const run = {
    agentId: "a", id: "r", wait: () => ({ id: "r", status: "finished", usage: { total: 42 } }),
    async *stream() { yield { type: "future", extra: 1 } },
    steer: text => {
      calls.push(text)
      return ["complete_delivered", "revert_to_followup",
        { outcome: "queued", run: { id: "q", agentId: "a" } }, "unknown"][calls.length - 1]
    }
  }
  const { session } = await local({
    send: (...args) => { calls.push(args); return run }, summarize: () => run
  })
  const message = { type: "user", text: "  unchanged  " }
  const options = { model: { id: "native" }, limits: { maxSteps: 3 }, idempotencyKey: "key" }
  const turn = await session.start({ kind: "send", message, options })
  assert.deepEqual(calls.shift(), [message, options])
  await assert.rejects(session.start({ kind: "summarize" }), /unavailable/)
  assert.deepEqual(await Array.fromAsync(turn.stream()), [{ type: "future", extra: 1 }])
  await assert.rejects(Array.fromAsync(turn.stream()))
  assert.equal((await turn.steer("a")).outcome, "delivered")
  assert.equal((await turn.steer("b")).outcome, "declined")
  assert.equal((await turn.steer("c")).run.id, "q")
  await assert.rejects(turn.steer("d"), /steer failed/)
  assert.equal((await turn.wait()).usage.total, 42)
  const summary = await session.start({ kind: "summarize" })
  await assert.rejects(turn.steer("stale"), /steer failed/)
  assert.deepEqual(calls, ["a", "b", "c", "d"])
  await summary.wait()
  await session.close()
})

test("cancellation is one-shot and a foreign completion cannot release the next turn", async () => {
  let cancelled = 0
  const { session } = await local({
    send: () => ({
      agentId: "a", id: "r", cancel() { cancelled++ },
      wait: () => ({ id: "other", status: "cancelled" })
    })
  })
  const turn = await session.start({ kind: "send", message: "hello" })
  assert.equal((await turn.steer("x")).outcome, "unsupported")
  await Promise.all([turn.cancel(), turn.cancel()])
  assert.equal(cancelled, 1)
  await assert.rejects(turn.steer("x"))
  await assert.rejects(turn.wait(), /wait failed/)
  await assert.rejects(session.start({ kind: "summarize" }), /unavailable/)
  await session.close()
})

test("a failed start has no automatic retry or SDK diagnostic in the error", async () => {
  let sends = 0
  const { session } = await local({ send() { sends++; throw new Error("private input") } })
  await assert.rejects(session.start({ kind: "send", message: "hello" }), { message: "Cursor start failed" })
  await assert.rejects(session.start({ kind: "send", message: "hello" }), /unavailable/)
  assert.equal(sends, 1)
  await session.close()
})

test("close during startup retires the late run and disposes only once", async () => {
  const pending = Promise.withResolvers()
  let cancelled = 0
  let closed = 0
  const { session } = await local({ send: () => pending.promise, close() { closed++ } })
  const result = session.start({ kind: "send", message: "hello" })
  await Promise.all([session.close(), session.close()])
  pending.resolve({ agentId: "a", id: "r", cancel() { cancelled++ } })
  await assert.rejects(result, /closed/)
  assert.equal(cancelled, 1)
  assert.equal(closed, 1)
})

const taskLimits = { maxTasks: 3, maxBytes: 16384 }
function child(callId, result, fields = {}) {
  return { update: {
    type: result ? "tool-call-completed" : "tool-call-started",
    callId, modelCallId: "m",
    toolCall: { type: "task", args: { description: "Check", prompt: "Look", ...fields }, result }
  } }
}
function nested(callId, taskUpdate) {
  return { update: { type: "tool-call-delta", modelCallId: "m", callId, taskUpdate } }
}
function toolEvent(id, exitCode) {
  const done = exitCode !== undefined
  return nested(id, {
    type: done ? "tool-call-completed" : "tool-call-started",
    modelCallId: "inner", callId: "shell", toolCall: {
      type: "shell", args: { command: "check" },
      result: done ? { status: "success", value: { exitCode, signal: "" } } : undefined
    }
  })
}
function completed(conversationSteps, fields = {}) {
  return { status: "success", value: {
    isBackground: false, backgroundReason: "unspecified", conversationSteps, ...fields
  } }
}

test("onDelta preserves private child work and merges the saved report once", async () => {
  const events = []
  const tracker = tasks(taskLimits)
  const { session } = await local({
    async send(_, options) {
      for (const event of [
        child("x", undefined, { model: "small" }),
        nested("x", { type: "thinking-delta", text: "progress" }),
        nested("x", { type: "text-delta", text: "fi" }),
        nested("x", { type: "text-delta", text: "rst" }),
        toolEvent("x"), toolEvent("x", 1),
        child("x", completed([
          { assistantMessage: { text: "first" } },
          { toolCall: { toolCallId: "shell", shellToolCall: { result: { success: { exitCode: 0 } } } } },
          { toolCall: { toolCallId: "new", readToolCall: { result: { success: {} } } } },
          { assistantMessage: { text: "last" } }
        ], { resultSuffix: "extra" }))
      ]) await options.onDelta(event)
      return { id: "run", agentId: "a", wait: () => ({ status: "finished", id: "run" }) }
    }
  })
  const turn = await session.start({
    kind: "send", message: "Check", options: { onDelta: input => events.push(...tracker.observe(input)) }
  })
  assert.deepEqual(tracker.observe(child("x", completed([]))), [])
  assert.deepEqual(tracker.finish((await turn.wait()).status), [])
  assert.deepEqual(events.map(e => e.status ?? e.update?.text ?? e.text), [
    "running", "progress", "fi", "rst", "running", "failed", "completed", "last", "extra", "completed"
  ])
  assert.equal(events.at(-1).model, "small")
  assert.equal(events.find(e => e.type === "saved_tool").toolId, "new")
  await session.close()
})

test("the parent outcome settles only unfinished child calls", () => {
  for (const [parent, childStatus, toolStatus] of [
    ["finished", "idle", "interrupted"], ["error", "failed", "failed"], ["cancelled", "cancelled", "cancelled"]
  ]) {
    const t = tasks(taskLimits)
    for (const id of ["a", "b"]) {
      t.observe(child(id))
      t.observe(toolEvent(id))
    }
    t.observe(toolEvent("a", 0))
    const end = t.observe(child("a", completed([], { isBackground: true })))
    assert.equal(end.at(-1).status, "background")
    assert.deepEqual(t.finish(parent).map(e => [e.callId, e.status]), [["b", toolStatus], ["b", childStatus]])
    assert.throws(() => t.observe(child("c")))
  }
})

test("missing reports, partial text and tool errors remain distinct", () => {
  const t = tasks(taskLimits)
  t.observe(child("a"))
  t.observe(nested("a", { type: "text-delta", text: "front" }))
  const report = t.observe(child("a", completed([{ assistantMessage: { text: "front and end" } }])))
  assert.equal(report[0].text, " and end")
  const absent = child("b")
  absent.update.type = "tool-call-completed"
  assert.equal(t.observe(absent)[0].status, "unknown")
  assert.equal(t.observe(child("c", { status: "error", error: { message: "failed" } }))[0].status, "failed")
  assert.deepEqual(t.finish("finished"), [])
})

test("scope collisions and over-budget task updates retire only their own observer", () => {
  const current = tasks(taskLimits)
  assert.deepEqual(current.observe(toolEvent("unknown")), [])
  current.observe(child("a"))
  const wrong = nested("a", { type: "text-delta", text: "private" })
  wrong.update.modelCallId = "other"
  assert.throws(() => current.observe(wrong), { message: "Cursor task stream rejected" })
  assert.throws(() => current.finish("finished"))
  const one = tasks({ ...taskLimits, maxTasks: 1 })
  one.observe(child("a"))
  assert.throws(() => one.observe(child("b")))
  const bounded = tasks({ ...taskLimits, maxBytes: 1 })
  assert.throws(() => bounded.observe(child("secret id")), { message: "Cursor task stream rejected" })
})
