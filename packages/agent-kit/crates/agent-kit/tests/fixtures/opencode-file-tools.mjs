// Drive the actual SDK tool loop with fixed, reviewed inputs. No network,
// shell commands or dynamic function bodies are available to this model.
import { readFileSync } from "node:fs"
const plan = JSON.parse(readFileSync(new URL("./steps.json", import.meta.url), "utf8"))
const refused = () => new Response(null, { status: 400 })

function emit(delta, finish) {
  const chunk = (delta, finish_reason) => "data: " + JSON.stringify({
    id: "fixture", model: plan.model, choices: [{ index: 0, delta, finish_reason }]
  }) + "\n\n"
  return new Response(chunk({ role: "assistant", ...delta }, null) + chunk({}, finish) + "data: [DONE]\n\n",
    { headers: { "content-type": "text/event-stream" } })
}

export default async function fetch(input, init) {
  const request = new Request(input, init)
  if (request.url !== "https://model.invalid/v1/chat/completions" || request.method !== "POST" ||
      request.headers.get("authorization") !== "Bearer offline") return refused()
  const { messages, model, tools, stream } = await request.json()
  if (!stream || model !== plan.model || !Array.isArray(tools) ||
      !messages.some(m => m.role === "user" && JSON.stringify(m.content).includes("file tool fixture"))) {
    return refused()
  }
  const names = new Map(tools.map(t => [t.function.name, t.function.parameters]))
  for (const [name, fields] of Object.entries(plan.offers)) {
    const schema = names.get(name)
    if (fields === null ? !!schema : !schema ||
        Object.keys(schema.properties ?? {}).sort().join() !== fields.join()) return refused()
  }
  const replies = messages.filter(message => message.role === "tool")
  if (replies.length > plan.steps.length) return refused()
  for (const [index, reply] of replies.entries()) {
    if (reply.tool_call_id !== "case_" + index ||
        !plan.steps[index].contains.every(text => JSON.stringify(reply.content).includes(text))) return refused()
  }
  const step = plan.steps[replies.length]
  if (!step) return emit({ content: "file checks completed" }, "stop")
  return emit({ tool_calls: [{
    index: 0, id: "case_" + replies.length, type: "function",
    function: { name: step.name, arguments: JSON.stringify(step.args) }
  }] }, "tool_calls")
}
