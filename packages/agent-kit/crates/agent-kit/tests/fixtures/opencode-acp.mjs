import { createInterface } from "node:readline"
import assert from "node:assert/strict"

const send = body => console.log(JSON.stringify({ jsonrpc: "2.0", ...body }))
let prompt
let cancelled = false
const awaiting = new Set()
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line)
  switch (method) {
    case "initialize":
      assert.deepEqual(process.argv.slice(2), ["acp"])
      assert.deepEqual(params.clientCapabilities.elicitation.form, {})
      send({ id, result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [{ id: "opencode-login" }] } })
      break
    case "session/new":
      send({ id, result: { sessionId: "one", configOptions: [] } })
      break
    case "session/prompt":
      prompt = id
      awaiting.add("choice")
      awaiting.add("question")
      send({ id: "choice", method: "session/request_permission", params: {
        sessionId: "one", toolCall: { toolCallId: "call" }, options: [{ optionId: "once", kind: "allow_once" }]
      } })
      send({ id: "question", method: "elicitation/create", params: {
        sessionId: "one", mode: "form", message: "Name?", requestedSchema: {
          type: "object", properties: { name: { type: "string" } }, required: ["name"]
        }
      } })
      break
    case "session/cancel":
      assert.equal(params.sessionId, "one")
      cancelled = true
      break
    default:
      assert.ok(cancelled && awaiting.delete(id))
      if (id === "choice") assert.deepEqual(result, { outcome: { outcome: "cancelled" } })
      else assert.deepEqual(result, { action: "cancel" })
      if (awaiting.size === 0) send({ id: prompt, result: { stopReason: "cancelled" } })
  }
}
assert.ok(cancelled && awaiting.size === 0)
