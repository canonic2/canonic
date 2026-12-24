import { createInterface } from "node:readline"
import { existsSync, readSync, writeFileSync, writeSync } from "node:fs"
import { setTimeout } from "node:timers/promises"
import assert from "node:assert/strict"

if (process.argv[2] === "job") {
  assert.equal(process.argv[3], "one argument")
  assert.equal(process.env.MARK, "ok")
  assert.equal(process.env.HOME, undefined)
  assert.equal(readSync(0, Buffer.alloc(1)), 0)
  writeFileSync("ready", "")
  while (!existsSync("finish")) await setTimeout(10)
  writeSync(1, "λ" + process.env.MARK)
  writeSync(2, "✓")
  process.exit(9)
}

const send = frame => console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }))
let prompt
let target
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result, error } = JSON.parse(line)
  if (method === "initialize") {
    assert.equal(params.clientCapabilities.terminal, true)
    send({ id, result: { protocolVersion: 1, agentCapabilities: {} } })
  } else if (method === "session/new") {
    assert.ok(target)
    assert.equal(params.cwd, process.cwd())
    send({ id, result: { sessionId: "edited" } })
  } else if (method === "session/prompt" && params.sessionId === "edited") {
    assert.deepEqual(params.prompt, [{ type: "text", text: "changed" }])
    assert.ok(existsSync("ready") && !existsSync("finish"))
    send({ id, result: { stopReason: "end_turn" } })
  } else if (method === "session/prompt") {
    assert.equal(params.sessionId, "a")
    prompt = id
    send({ id: "create", method: "terminal/create", params: {
      sessionId: params.sessionId, command: "test", args: ["one argument"],
      cwd: process.cwd(), env: [{ name: "MARK", value: "ok" }], outputByteLimit: 6
    } })
  } else if (id === "create") {
    assert.ok(result.terminalId)
    target = { sessionId: "a", terminalId: result.terminalId }
    send({ id: "wait", method: "terminal/wait_for_exit", params: target })
  } else if (id === "wait") {
    assert.ok(existsSync("finish"))
    assert.deepEqual(result, { exitCode: 9, signal: null })
    send({ id: "read", method: "terminal/output", params: target })
  } else if (id === "read") {
    assert.deepEqual(result, { output: "ok✓", truncated: true, exitStatus: { exitCode: 9, signal: null } })
    send({ id: "free", method: "terminal/release", params: target })
  } else if (id === "free") {
    assert.deepEqual(result, {})
    send({ id: "late", method: "terminal/output", params: target })
  } else {
    assert.equal(id, "late")
    assert.equal(error.code, -32602)
    send({ id: prompt, result: { stopReason: "end_turn" } })
  }
}
