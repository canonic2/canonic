// The caller selects a reviewed SDK installation. Its JSON-RPC client
// connects only to the private loopback server below.
import { test as run } from "node:test"
import assert from "node:assert/strict"
import { createServer } from "node:net"
import { once } from "node:events"
import { randomUUID } from "node:crypto"
import { createRequire } from "node:module"
import { isAbsolute } from "node:path"
import { pathToFileURL } from "node:url"
import { childRuns, open } from "../../agent-kit-plugins/src/copilot/connection.mjs"

const entry = process.env.AGENT_KIT_COPILOT_SDK
const test = (name, fn) => run(name, { skip: !entry, timeout: 15000 }, fn)
if (entry) assert.ok(isAbsolute(entry))
const sdk = entry && await import(pathToFileURL(entry).href)
const rpc = entry && createRequire(entry)("vscode-jsonrpc/node")

async function peer(t) {
  const calls = []
  const handlers = new Map([
    ["session.create", p => ({ sessionId: p.sessionId, capabilities: {} })],
    ["session.resume", p => ({ sessionId: p.sessionId, capabilities: {} })],
    ["session.options.update", () => ({})],
    ["session.detach", () => ({ success: true })],
    ["session.send", () => ({ messageId: "one" })],
    ["session.abort", () => ({})]
  ])
  const token = randomUUID()
  let channel
  let transport
  const server = createServer(socket => {
    if (channel) return socket.destroy()
    transport = socket
    channel = rpc.createMessageConnection(new rpc.StreamMessageReader(socket), new rpc.StreamMessageWriter(socket))
    channel.onRequest((method, params) => {
      if (method === "connect") {
        if (params.token !== token) throw new Error("wrong test connection")
        return { protocolVersion: 4 }
      }
      calls.push([method, params])
      const fn = handlers.get(method)
      if (!fn) throw new Error("unexpected RPC " + method)
      return fn(params)
    })
    channel.listen()
  })
  server.listen(0, "127.0.0.1")
  await once(server, "listening")
  const client = new sdk.CopilotClient({
    mode: "empty",
    runtime: sdk.RuntimeConnection.forTcp("127.0.0.1", server.address().port, { connectionToken: token })
  })
  t.after(async () => {
    try {
      await client.forceStop()
    } finally {
      channel?.dispose()
      transport?.destroy()
      server.close()
    }
  })
  await client.start()
  const events = []
  const selection = {
    mode: "create", sessionId: randomUUID(),
    options: {
      events: { streaming: true, onEvent: event => events.push(event) },
      tools: { availableTools: [] }, systemMessage: { mode: "replace", content: "only from the host" },
      model: "test-model", inference: { reasoningEffort: "high" },
      permissions: { onRequest: async () => ({ kind: "denied-interactively-by-user" }) }
    }
  }
  function emit(target, type, data, envelope = {}) {
    return channel.sendNotification("session.event", {
      sessionId: target, event: { id: randomUUID(), type, data, ...envelope }
    })
  }
  const notify = target => emit(target, "assistant.message_delta", { deltaContent: "progress", messageId: "one" })
  return { client, selection, calls, handlers, events, notify, emit }
}

for (const overlap of [false, true]) {
  test("a Copilot child retains both replies when work overlaps the new turn: " + overlap, async t => {
    const { client, selection, emit, events } = await peer(t)
    const project = childRuns({ maxEvents: 9 })
    const rows = []
    const first = { run: "one", lane: "left", node: "first" }
    const later = { run: "two", lane: "right", node: "next" }
    let owner = first
    const record = selection.options.events.onEvent
    selection.options.events.onEvent = event => {
      record(event)
      rows.push(...project(event, owner))
    }
    const host = await open(client, selection)
    const agentId = randomUUID()
    const post = (type, data, options) => emit(selection.sessionId, type, data, { agentId, ...options })
    await post("subagent.started", { toolCallId: "task" }, { timestamp: "2026-01-01T00:00:00Z" })
    await post("user.message", { content: "first", messageId: "a" })
    await host.send({ prompt: "barrier" })
    if (overlap) owner = later
    await post("assistant.message", { content: "alpha", originatingMessageId: "a" })
    await post("subagent.completed", { toolCallId: "task" })
    await host.send({ prompt: "later" })
    owner = later
    const resumed = { id: randomUUID(), timestamp: "2026-01-01T01:00:00Z" }
    await post("user.message", { content: "second", messageId: "b" }, resumed)
    await post("user.message", { content: "second", messageId: "b" }, resumed)
    await post("assistant.message", { content: "old", originatingMessageId: "a" })
    await post("assistant.message", { content: "beta", originatingMessageId: "b" })
    await post("subagent.completed", { toolCallId: "task" })
    await host.send({ prompt: "last" })
    await host.close()
    assert.equal(events.length, 9)
    assert.deepEqual(rows.map(x => [x.kind, x.run, x.event?.data.content ?? x.status]), [
      ["status", "one", "running"], ["prompt", "one", "first"], ["reply", "one", "alpha"],
      ["status", "one", "completed"], ["status", "two", "running"], ["prompt", "two", "second"],
      ["reply", "two", "beta"], ["status", "two", "completed"]
    ])
    assert.equal(rows[4].startedAt, resumed.timestamp)
    assert.ok(rows.every(row => row.child === agentId))
    assert.ok(rows.slice(4).every(row => row.lane === later.lane && row.node === later.node))
  })
}

run("only session idle settles a child with a final reply and no completion", () => {
  const project = childRuns({ maxEvents: 16 })
  const submit = (type, agentId, data = {}) =>
    project({ type, agentId, data, id: randomUUID() }, { run: "1", lane: "a", node: "root" })
  for (const name of ["answer", "pending"]) submit("user.message", name)
  submit("assistant.message", "answer", { content: "final" })
  submit("assistant.message", "pending", { content: "wait", toolRequests: [{ name: "task" }] })
  assert.deepEqual(submit("assistant.idle"), [])
  assert.deepEqual(submit("session.idle", "answer"), [])
  assert.deepEqual(submit("session.idle", undefined, { mode: "autopilot" }), [])
  assert.deepEqual(submit("session.idle").map(x => [x.child, x.status]), [["answer", "completed"]])
  assert.deepEqual(submit("subagent.completed", "answer"), [])
  assert.deepEqual(submit("session.idle", undefined, { aborted: true }).map(x => [x.child, x.status]),
    [["pending", "cancelled"]])
})

run("child assignments require a parent and reject stale completions and exhausted history", () => {
  const project = childRuns({ maxEvents: 3 })
  const at = (id, type, data) => ({ agentId: "child", id, type, data })
  const first = at("first", "subagent.started", { toolCallId: "a" })
  assert.throws(() => project(first, {}), /stale/)
  const parent = { run: "1", lane: "a", node: "root" }
  assert.deepEqual(project({ ...first, agentId: undefined }, parent), [])
  assert.equal(project(first, parent)[0].run, "1")
  assert.equal(project(at("later", "subagent.started", { toolCallId: "b" }), { ...parent, run: "2" })[0].run, "2")
  assert.deepEqual(project(at("stale", "subagent.completed", { toolCallId: "a" })), [])
  assert.equal(project(at("end", "subagent.failed", { toolCallId: "b" }))[0].status, "failed")
  assert.throws(() => project(at("third", "user.message", { content: "private" }), parent), /stale/)
  assert.deepEqual(project(first, parent), [])
})

test("create, steer, interrupt, fork, compact and reattach preserve instance identity", async t => {
  const { client, selection, calls, handlers, events, notify } = await peer(t)
  handlers.set("session.history.compact", () => ({ success: true }))
  const child = randomUUID()
  handlers.set("sessions.fork", () => ({ sessionId: child }))
  const host = await open(client, selection)
  const { sessionId } = selection
  const create = calls.find(([name]) => name === "session.create")[1]
  assert.equal(create.model, "test-model")
  assert.equal(create.inference.reasoningEffort, "high")
  assert.deepEqual(create.systemMessage, selection.options.systemMessage)
  assert.equal(create.sessionId, sessionId)
  await assert.rejects(open(client, { ...selection, mode: "resume" }), /open failed/)
  await notify(randomUUID())
  await notify(sessionId)
  const message = { prompt: "  preserve this  ", mode: "immediate", clientTurnId: "turn" }
  assert.equal(await host.send(message), "one")
  assert.deepEqual(calls.at(-1), ["session.send", { sessionId, ...message }])
  assert.deepEqual(events.map(e => e.data.deltaContent), ["progress"])
  await host.interrupt()
  assert.equal(calls.at(-1)[0], "session.abort")
  const result = await host.fork({ toEventId: "boundary", name: "Review" })
  assert.equal(result.sessionId, child)
  assert.deepEqual(calls.at(-1), ["sessions.fork", { sessionId, toEventId: "boundary", name: "Review" }])
  await host.compact({ customInstructions: "keep tests" })
  assert.deepEqual(calls.at(-1), ["session.history.compact", { sessionId, customInstructions: "keep tests" }])
  await host.close()
  await assert.rejects(host.send("late"), /send failed/)
  const restored = await open(client, { ...selection, mode: "resume" })
  assert.equal(restored.session.sessionId, sessionId)
  await restored.close()
  assert.equal(calls.filter(([name]) => name === "session.create").length, 1)
})

test("review binds all rewind points and file previews, and preserves a partial outcome", async t => {
  const { client, selection, calls, handlers } = await peer(t)
  const point = { eventId: "p", canRestoreFiles: true, fileCount: 1 }
  const files = [{ path: "a", changeType: "modified", linesAdded: 1, linesRemoved: 0 }]
  handlers.set("session.history.listRewindPoints", () => ({ points: [point], fileChangeTrackingEnabled: true }))
  handlers.set("session.history.previewRewind", () => ({ available: true, fileCount: 1, files }))
  handlers.set("session.history.rewind", () => ({
    outcome: "truncation-failed", restoredFiles: ["a"], skippedFiles: []
  }))
  const host = await open(client, selection)
  const stale = await host.review("p", "conversation-and-files")
  files[0].linesAdded++
  await assert.rejects(stale.commit(), /rewind failed/)
  assert.throws(() => stale.commit(), /Spent/)
  const current = await host.review("p", "conversation-and-files")
  current.point.eventId = "other"
  const outcome = await current.commit()
  assert.equal(outcome.outcome, "truncation-failed")
  assert.deepEqual(outcome.restoredFiles, ["a"])
  assert.deepEqual(calls.at(-1), ["session.history.rewind", {
    sessionId: selection.sessionId, mode: "conversation-and-files", eventId: "p"
  }])
  assert.equal(calls.filter(([name]) => name === "session.history.rewind").length, 1)
  await host.close()
})

test("new activity invalidates a review and conversation-only review never asks for files", async t => {
  const { client, selection, calls, handlers } = await peer(t)
  handlers.set("session.history.listRewindPoints", () => ({ points: [{ eventId: "p" }], fileChangeTrackingEnabled: false }))
  const host = await open(client, selection)
  await assert.rejects(host.review("missing", "conversation"))
  await assert.rejects(host.review("p", "conversation-and-files"))
  const old = await host.review("p", "conversation")
  await host.send("new")
  await assert.rejects(old.commit())
  assert.equal(calls.some(([name]) => name.endsWith("previewRewind") || name.endsWith("rewind")), false)
  await host.close()
})

test("stop only the selected unchanged task and reject a second delivery", async t => {
  const { client, selection, calls, handlers } = await peer(t)
  const tasks = [
    { id: "a", type: "shell", status: "running", startedAt: "first" },
    { id: "b", type: "agent", status: "idle", startedAt: "second" }
  ]
  handlers.set("session.tasks.list", () => ({ tasks }))
  handlers.set("session.tasks.cancel", () => ({ cancelled: true }))
  const host = await open(client, selection)
  const view = await host.tasks()
  tasks[0].startedAt = "different"
  await assert.rejects(view.cancel("a"), /cancel task failed/)
  assert.equal((await view.cancel("b")).cancelled, true)
  await assert.rejects(view.cancel("b"))
  assert.deepEqual(calls.filter(([name]) => name.endsWith(".cancel")), [
    ["session.tasks.cancel", { sessionId: selection.sessionId, id: "b" }]
  ])
  await host.close()
})

test("a refused resume cannot disclose remote diagnostics or fall back to create", async t => {
  const { client, selection, calls, handlers } = await peer(t)
  handlers.set("session.resume", () => { throw new Error("private diagnostic") })
  await assert.rejects(open(client, { ...selection, mode: "resume" }), { message: "Copilot open failed" })
  assert.equal(calls.some(([name]) => name === "session.create"), false)
})

const limits = { maxRequests: 3, maxBytes: 8192 }

test("the host receives live permission policy and can leave the request pending", async t => {
  const { client, selection, handlers, emit, calls } = await peer(t)
  const decision = Promise.withResolvers()
  const received = Promise.withResolvers()
  const requestId = "approval"
  const promptRequest = { kind: "read", path: "guide.md" }
  const approvalPolicy = { hostAutoApprovalAllowed: false, canAcceptAssistedApproval: false }
  const method = "session.permissions.handlePendingPermissionRequest"
  handlers.set(method, () => ({ success: true }))
  handlers.set("session.permissions.pendingRequests", () => ({
    items: [{ requestId, request: promptRequest, approvalPolicy }]
  }))
  selection.options.permissions.onRequest = (request, context) => {
    received.resolve({ request, context })
    return decision.promise
  }
  const host = await open(client, selection)
  await emit(selection.sessionId, "permission.requested", {
    requestId, permissionRequest: { kind: "read", path: "guide.md" }, promptRequest, approvalPolicy
  })
  const { request, context } = await received.promise
  assert.equal(context.requiresHumanApproval, true)
  assert.equal(context.sessionId, selection.sessionId)
  assert.equal(context.requestId, requestId)
  assert.equal(request.path, "guide.md")
  await host.send({ prompt: "queue work" })
  decision.resolve({ kind: "no-result" })
  const [view] = await host.pending("permission", limits)
  assert.equal(calls.some(([name]) => name === method), false)
  await view.reply({ kind: "denied-interactively-by-user" })
  assert.deepEqual(calls.at(-1), [method, {
    sessionId: selection.sessionId, requestId, result: { kind: "denied-interactively-by-user" }
  }])
  await host.close()
})

test("a permission from before reattachment stays bound to its policy and selected session", async t => {
  const { client, selection, calls, handlers, notify } = await peer(t)
  const item = {
    requestId: "ask", request: { kind: "read", path: "guide.md" },
    approvalPolicy: { hostAutoApprovalAllowed: false, canAcceptAssistedApproval: false }
  }
  const list = "session.permissions.pendingRequests"
  const decide = "session.permissions.handlePendingPermissionRequest"
  handlers.set(list, () => ({ items: [item] }))
  handlers.set(decide, () => ({ success: true }))
  const host = await open(client, { ...selection, mode: "resume" })
  const [old] = await host.pending("permission", limits)
  item.approvalPolicy.hostAutoApprovalAllowed = true
  await assert.rejects(old.reply({ kind: "approve-once" }), /answer failed/)
  const [current] = await host.pending("permission", limits)
  const [duplicate] = await host.pending("permission", limits)
  current.request.path = "edited"
  current.requestId = "another"
  await notify(selection.sessionId)
  await host.send({ prompt: "unrelated" })
  const result = { kind: "approve-once", approvedInteractively: true }
  const sent = current.reply(result)
  result.kind = "approve-for-session"
  await assert.rejects(duplicate.reply(result), /answer failed/)
  assert.equal((await sent).success, true)
  assert.equal((await host.pending("permission", limits))[0].spent, true)
  assert.deepEqual(calls.filter(([method]) => method === decide), [[decide, {
    sessionId: selection.sessionId, requestId: "ask",
    result: { kind: "approve-once", approvedInteractively: true }
  }]])
  await host.close()
})

test("questions, MCP forms and plans use distinct channels even with identical IDs", async t => {
  const { client, selection, calls, handlers } = await peer(t)
  const requestId = "one"
  const prompts = {
    pendingUserInputRequests: [{ requestId, request: { question: "Example?", allowFreeform: true } }],
    pendingExitPlanModeRequests: [{ requestId, request: { requestId, summary: "Changes", planContent: "Add a test" } }],
    pendingElicitationRequests: [{ requestId, request: { mode: "form", message: "Which?" }, elicitationSource: "acme" }]
  }
  handlers.set("session.ui.snapshot", () => prompts)
  const user = "session.ui.handlePendingUserInput"
  const plan = "session.ui.handlePendingExitPlanMode"
  const form = "session.ui.handlePendingElicitation"
  handlers.set(user, () => ({ success: true }))
  handlers.set(plan, () => ({ success: true }))
  handlers.set(form, () => ({ success: false }))
  const host = await open(client, selection)
  const [question] = await host.pending("user_input", limits)
  const [approval] = await host.pending("exit_plan_mode", limits)
  const [choice] = await host.pending("elicitation", limits)
  const response = { answer: "A", wasFreeform: true,
    attachments: [{ type: "image", mimeType: "image/png", data: "YWJj" }] }
  await question.reply(response)
  assert.equal((await choice.reply({ action: "decline" })).success, false)
  await assert.rejects(choice.reply({ action: "accept" }))
  prompts.pendingExitPlanModeRequests[0].request.planContent = "Delete the test"
  await assert.rejects(approval.reply({ approved: true }))
  const [changed] = await host.pending("exit_plan_mode", limits)
  await changed.reply({ approved: false, feedback: "Keep it" })
  const scope = { sessionId: selection.sessionId, requestId }
  assert.deepEqual(calls.filter(([name]) => name.startsWith("session.ui.handle")), [
    [user, { ...scope, response }],
    [form, { ...scope, result: { action: "decline" } }],
    [plan, { ...scope, response: { approved: false, feedback: "Keep it" } }]
  ])
  await host.close()
})

test("withdrawal, abort and detach revoke late answers even if the snapshot is stale", async t => {
  const { client, selection, calls, handlers, emit } = await peer(t)
  const item = { requestId: "q", request: { question: "Continue?" } }
  const list = "session.ui.snapshot"
  const snapshot = { pendingUserInputRequests: [item] }
  handlers.set(list, () => snapshot)
  const host = await open(client, selection)
  const proposal = () => host.pending("user_input", limits).then(items => items[0])
  const answer = { answer: "yes", wasFreeform: false }
  const withdrawn = await proposal()
  await emit(selection.sessionId, "user_input.completed", { requestId: "q" })
  await host.send({ prompt: "barrier" })
  await assert.rejects(withdrawn.reply(answer))
  const interrupted = await proposal()
  const started = Promise.withResolvers()
  const refresh = Promise.withResolvers()
  handlers.set(list, () => {
    started.resolve()
    return refresh.promise
  })
  const late = interrupted.reply(answer)
  await started.promise
  await host.interrupt()
  refresh.resolve(snapshot)
  await assert.rejects(late)
  handlers.set(list, () => snapshot)
  const detached = await proposal()
  await host.close()
  await assert.rejects(detached.reply(answer))
  assert.equal(calls.some(([name]) => name.startsWith("session.ui.handle")), false)
})

test("ambiguous, excessive and unsupported prompts never dispatch decisions", async t => {
  const { client, selection, calls, handlers } = await peer(t)
  const item = { requestId: "q", request: { question: "Name?" } }
  const pendingUserInputRequests = [item, item]
  handlers.set("session.ui.snapshot", () => ({ pendingUserInputRequests }))
  const host = await open(client, selection)
  await assert.rejects(host.pending("toString", limits))
  await assert.rejects(host.pending("user_input", limits))
  pendingUserInputRequests[1] = { ...item, requestId: "other" }
  await assert.rejects(host.pending("user_input", { ...limits, maxRequests: 1 }))
  await assert.rejects(host.pending("user_input", { ...limits, maxBytes: 1 }))
  const [withdrawn, retained] = await host.pending("user_input", limits)
  pendingUserInputRequests.shift()
  await assert.rejects(withdrawn.reply({ answer: "new", wasFreeform: true }))
  handlers.set("session.ui.handlePendingUserInput", () => { throw new Error("private outcome") })
  await assert.rejects(retained.reply({ answer: "input", wasFreeform: true }), { message: "Copilot answer failed" })
  const [uncertain] = await host.pending("user_input", limits)
  await assert.rejects(uncertain.reply({ answer: "duplicate", wasFreeform: true }))
  assert.equal(calls.filter(([name]) => name.startsWith("session.ui.handle")).length, 1)
  await host.close()
})
