// Offline Messages transport. Record only the selected branch and token counts.
import { appendFileSync } from "node:fs"

const note = (phase, usage) => appendFileSync(new URL("./warming.log", import.meta.url),
  JSON.stringify({ phase, usage }) + "\n")
let answered = false
let attempts = 0

function reply(text, read, write, propose = false) {
  const usage = { input_tokens: 8, cache_read_input_tokens: read, cache_creation_input_tokens: write }
  const frames = [
    { type: "message_start", message: { id: "msg_" + attempts, type: "message",
      role: "assistant", model: "sample", content: [], usage } },
    { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
    { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } },
    { type: "content_block_stop", index: 0 },
  ]
  if (propose) {
    const input = { path: "discard.txt", content: "transient" }
    frames.push(
      { type: "content_block_start", index: 1, content_block: {
        type: "tool_use", id: "tool_warm", name: "write", input: {} } },
      { type: "content_block_delta", index: 1, delta: {
        type: "input_json_delta", partial_json: JSON.stringify(input) } },
      { type: "content_block_stop", index: 1 },
    )
  }
  frames.push(
    { type: "message_delta", delta: { stop_reason: propose ? "tool_use" : "end_turn" },
      usage: { output_tokens: 6 } },
    { type: "message_stop" },
  )
  const data = frames.map(frame => "event: " + frame.type + "\ndata: " + JSON.stringify(frame) + "\n\n")
  return new Response(data.join(""), { headers: { "content-type": "text/event-stream" } })
}

export default async function fetch(input, init) {
  const request = new Request(input, init)
  const url = new URL(request.url)
  if (url.origin !== "https://model.invalid" || url.pathname !== "/v1/messages" ||
      request.method !== "POST" || request.headers.get("x-api-key") !== "offline") {
    return new Response(null, { status: 400 })
  }
  const body = await request.json()
  if (body.model !== "sample" || !body.stream || !Array.isArray(body.messages)) return new Response(null, { status: 422 })
  const history = JSON.stringify(body.messages)
  const last = body.messages.at(-1)
  const has = text => last?.role === "user" && JSON.stringify(last.content).includes(text)
  if (has("ordinary warming fixture") && !history.includes("warm this fixture") && !answered) {
    note("start")
    // Keep the tracked generation busy past the first interval.
    await new Promise(resolve => setTimeout(resolve, 750))
    answered = true
    note("answer")
    return reply("ordinary result", 0, 0)
  }
  if (!answered || !has("warm this fixture") || !history.includes("ordinary result") ||
      history.includes("transient result") || history.split("warm this fixture").length !== 2) {
    note("unexpected")
    return new Response(null, { status: 409 })
  }
  attempts++
  const hit = attempts === 1
  const read = hit ? 20 : 0
  note(hit ? "hit" : "miss", { cache_read_input_tokens: read, cache_creation_input_tokens: 4 })
  return reply("transient result", read, 4, hit)
}
