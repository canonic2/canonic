import { createInterface } from "node:readline"

const send = body => console.log(JSON.stringify({ jsonrpc: "2.0", ...body }))
const state = (sessionId, state) => send({
  method: "session/update", params: { sessionId, update: { sessionUpdate: "state_update", state } }
})
let held
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line)
  switch (method) {
    case "initialize":
      if (params.protocolVersion !== 2) throw Error()
      send({ id, result: {
        protocolVersion: 2, capabilities: { session: { status: {} }, providers: {}, auth: { status: {} } },
        info: { name: "acme", version: "2" }, authMethods: [{ type: "agent", methodId: "acme" }]
      } })
      break
    case "session/status":
      if (params.sessionId !== "a") throw Error()
      send({ id, result: { status: "saved" } })
      break
    case "session/close":
      if (params.sessionId === "disconnected") process.exit(0)
      if (params.sessionId === "refused") {
        send({ id, error: { code: -32603, message: "private provider failure" } })
      } else {
        if (params.sessionId !== "dedicated") throw Error()
        send({ method: "acme/closing", params: {} })
        send({ id, result: {} })
      }
      break
    case "auth/status":
      send({ id, result: { state: "unknown" } })
      break
    case "providers/list":
      send({ id, result: { providers: [{ providerId: "acme" }] } })
      break
    case "session/list":
      if (params.cursor === "broken") send({ id: id + 1, result: {} })
      else send({ id, result: { sessions: [] } })
      break
    case "session/prompt":
      if (params.sessionId === "form") {
        held = id
        send({ id: "fields", method: "elicitation/create", params: {
          sessionId: "form", message: "Plan the next run",
          requestedSchema: { type: "object", required: ["region", "time"], properties: {
            region: { type: "string", title: "Where?", enum: ["west", "east"] },
            time: { type: "integer", title: "At what hour?", minimum: 0, maximum: 23 }
          } }
        } })
        break
      }
      if (params.sessionId === "a") {
        held = id
        break
      }
      if (!held || params.sessionId !== "b") throw Error()
      send({ id, result: { messageId: "second" } })
      state("a", "running")
      send({ id: held, result: { messageId: "first" } })
      state("b", "requires_action")
      send({ id: "permission", method: "session/request_permission", params: { sessionId: "b" } })
      break
    case "session/cancel":
      state(params.sessionId, "idle")
      break
    default:
      if (id === "fields") {
        if (result.action !== "accept" || result.content.region !== "west" || result.content.time !== 8) throw Error()
        send({ id: held, result: { messageId: "confirmed" } })
        state("form", "idle")
        break
      }
      if (id === "permission") {
        if (result.outcome.outcome !== "cancelled") throw Error()
        send({ id: "edit", method: "session/request_permission", params: {
          sessionId: "b", toolCall: { toolCallId: "change", kind: "edit", locations: [{ path: "acme.txt" }] },
          options: [{ optionId: "save", kind: "allow_always", name: "Always" },
            { optionId: "once", kind: "allow_once", name: "Once" }]
        } })
        break
      }
      if (id !== "edit" || result.outcome.outcome !== "selected" || result.outcome.optionId !== "once") throw Error()
      state("b", "idle")
  }
}
