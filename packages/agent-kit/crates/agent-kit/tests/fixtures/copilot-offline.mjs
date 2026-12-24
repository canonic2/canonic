// Loaded only in the temporary Seatbelt home. No credentials or GitHub API.
import assert from "node:assert/strict"
import { once } from "node:events"
import { createServer } from "node:http"
import { pathToFileURL } from "node:url"
import { randomUUID } from "node:crypto"
import { childRuns, open } from "./bridge.mjs"

const [entry, binary, port] = process.argv.slice(2)
const { CopilotClient, RuntimeConnection } = await import(pathToFileURL(entry).href)
const stage = message => console.log("QA " + message)
const trace = []
let project
let turn = "first"
let child
let calls = 0
let phase
let overlap
let held
let release
let firstDone
let failure
let notify = () => {}
const model = "gpt-5"
const alias = "offline/" + model

async function select(body) {
  const tools = body.tools?.map(tool => tool.function) ?? []
  const ask = (name, args) => {
    const tool = tools.find(tool => tool.name === name)
    if (!tool) {
      stage("missing tool " + name)
      throw new Error("tool unavailable")
    }
    stage("calling " + name)
    return { tool_calls: [{ index: 0, type: "function", id: randomUUID(),
      function: { name, arguments: JSON.stringify(args) } }] }
  }
  const text = JSON.stringify(body.messages)
  if (text.includes("QA worker definition")) {
    if (overlap && !text.includes("second assignment")) {
      const barrier = new Promise(resolve => { release = resolve })
      held = true
      notify()
      await barrier
    }
    stage("child completion")
    return { content: text.includes("second assignment") ? "beta-result" : "alpha-result" }
  }
  if (phase === 0 && text.includes("first parent request")) {
    phase++
    return ask("task", {
      agent_type: "qa-worker", description: "QA worker", prompt: "first assignment",
      mode: "background", name: "worker-one"
    })
  }
  if (phase === 1 && text.includes("second parent request")) {
    phase++
    if (overlap) {
      stage("later parent active")
      release()
      await firstDone.promise
    }
    return ask("write_agent", { agent_id: child, message: "second assignment" })
  }
  return { content: "parent-result" }
}

const server = createServer(async (req, res) => {
  try {
    assert.equal(req.method, "POST")
    assert.ok(req.url.endsWith("/chat/completions"))
    assert.ok(++calls <= 18)
    let raw = ""
    req.setEncoding("utf8")
    for await (const chunk of req) {
      raw += chunk
      assert.ok(raw.length <= 2 ** 20)
    }
    const body = JSON.parse(raw)
    const reply = await select(body)
    const base = { id: randomUUID(), model, created: Math.floor(Date.now() / 1000) }
    const reason = reply.tool_calls ? "tool_calls" : "stop"
    const usage = { prompt_tokens: 100, completion_tokens: 12, total_tokens: 112 }
    if (body.stream) {
      res.writeHead(200, { "Content-Type": "text/event-stream" })
      const write = (delta, finish_reason) => res.write("data: " + JSON.stringify({
        ...base, object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason }],
        ...(finish_reason ? { usage } : {})
      }) + "\n\n")
      write({ role: "assistant", ...reply }, null)
      write({}, reason)
      res.end("data: [DONE]\n\n")
    } else {
      res.writeHead(200, { "Content-Type": "application/json" })
      res.end(JSON.stringify({ ...base, object: "chat.completion", usage,
        choices: [{ index: 0, message: { role: "assistant", ...reply }, finish_reason: reason }] }))
    }
  } catch (error) {
    failure = error
    stage("model rejected request")
    res.writeHead(400).end()
    notify()
  }
})

function onEvent(event) {
  try {
    if (event.type === "tool.execution_complete") {
      stage("tool " + (event.data.success ? "success" : "failure"))
      if (!event.data.success) failure = new Error("native tool failed")
    }
    if (event.type === "session.error") {
      stage("session error")
      throw new Error("provider failed")
    }
    if (event.type === "subagent.started") child = event.agentId
    trace.push(...project(event, { run: turn, lane: "local", node: turn }))
    if (event.type === "subagent.completed") firstDone.resolve()
  } catch (error) {
    failure = error
  }
  notify()
}

async function waitForChild() {
  const ready = () => overlap && turn === "first" ? held && trace.some(item => item.kind === "prompt")
    : trace.some(item => item.kind === "status" && item.run === turn && item.status === "completed")
  let timer
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("child timeout")), 16000)
  })
  try {
    while (!ready()) {
      if (failure) throw failure
      await Promise.race([new Promise(resolve => { notify = resolve }), timeout])
    }
  } finally {
    clearTimeout(timer)
  }
}

server.listen(Number(port), "127.0.0.1")
await once(server, "listening")
const client = new CopilotClient({
  mode: "empty", github: { useLoggedInUser: false },
  runtime: RuntimeConnection.forSpawnedStdio({
    path: binary, baseDirectory: process.env.COPILOT_HOME, workingDirectory: process.cwd()
  })
})
async function exercise() {
  project = childRuns({ maxEvents: 500 })
  trace.length = 0
  phase = 0
  child = undefined
  held = false
  firstDone = Promise.withResolvers()
  const host = await open(client, { mode: "create", sessionId: randomUUID(), options: {
    workingDirectory: process.cwd(), github: { capi: { enabled: false } },
    tools: { availableTools: ["task", "write_agent", "read_agent"] },
    agents: { localDiscoveryOnly: true, definitions: [{
      name: "qa-worker", description: "Local worker", prompt: "QA worker definition",
      model: alias, tools: []
    }] },
    inference: {
      providers: [{ name: "offline", type: "openai", baseUrl: "http://127.0.0.1:" + port + "/v1" }],
      models: [{ provider: "offline", id: model }]
    },
    model: alias, events: { onEvent },
    permissions: { onRequest: async () => ({ kind: "denied-interactively-by-user" }) }
  } })
  stage("session ready")
  for (turn of ["first", "second"]) {
    await host.send({ prompt: turn + " parent request", clientTurnId: turn })
    await waitForChild()
    stage(turn + " checkpoint")
  }
  const replies = trace.filter(x => x.event?.type === "assistant.message")
  assert.deepEqual(replies.map(x => [x.child, x.run, x.event.data.content]),
    [[child, "first", "alpha-result"], [child, "second", "beta-result"]])
  assert.equal(phase, 2)
  assert.deepEqual(trace.filter(item => item.kind !== "reply").map(item =>
    [item.run, item.kind === "status" ? item.status : item.kind]),
    [["first", "running"], ["first", "prompt"], ["first", "completed"],
      ["second", "running"], ["second", "prompt"], ["second", "completed"]])
  const history = await host.session.getEvents()
  const stored = history.filter(item => item.agentId === child && item.type === "assistant.message")
  stage("stored replies " + stored.length)
  assert.deepEqual(stored.map(item => item.data.content), ["alpha-result", "beta-result"])
  await host.close()
}
try {
  await client.start()
  stage("runtime ready")
  for (overlap of [false, true]) await exercise()
  stage("reused child, two replies")
} finally {
  await client.forceStop()
  server.closeAllConnections()
  server.close()
}
