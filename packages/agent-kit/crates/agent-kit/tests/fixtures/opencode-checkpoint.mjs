// Synthetic model transport for the embedded SDK. Each restart creates
// a new instance. Only the session database can carry a checkpoint over.
let compacted = false

const denied = () => new Response(null, { status: 400 })
function events(...frames) {
  const data = frames.map(event => "data: " + JSON.stringify(event) + "\n\n").join("")
  return new Response(data, { headers: { "content-type": "text/event-stream" } })
}

function answer(text) {
  const item = { type: "message", id: "msg_test", role: "assistant", status: "in_progress", content: [] }
  return events(
    { type: "response.output_item.added", output_index: 0, item },
    { type: "response.output_text.delta", item_id: item.id, output_index: 0, content_index: 0, delta: text },
    { type: "response.completed", response: { id: "resp_test", status: "completed", output: [] } },
  )
}

export default async function fetch(input, init) {
  const request = new Request(input, init)
  if (request.method !== "POST" || request.headers.get("authorization") !== "Bearer offline") return denied()
  const url = new URL(request.url)
  if (url.origin !== "https://model.invalid") return denied()
  const body = await request.json()
  if (!Array.isArray(body.input)) return denied()
  const history = JSON.stringify(body.input)
  const checkpoint = { type: "compaction", id: "cp_one", encrypted_content: "opaque" }
  if (body.model === "other") {
    if (!history.includes("switch fixture question") || history.includes("opaque") ||
        !history.includes("seed fixture question") || !history.includes("original reply")) return denied()
    return answer("original history")
  }
  if (body.model !== "sample") return denied()
  if (url.pathname === "/v1/responses/compact") {
    if (!history.includes("seed fixture question") || body.stream !== undefined || body.store !== undefined) return denied()
    compacted = true
    return Response.json({ object: "response.compaction", output: [checkpoint] })
  }
  if (url.pathname !== "/v1/responses" || !body.stream) return denied()
  // The native plugin must promote the clock reminder for model input.
  // Do not depend on, capture or duplicate its instruction wording.
  if (history.includes("active mode probe")) {
    const cleared = history.includes("ordinary mode probe")
    const label = cleared ? "ordinary mode probe" : "active mode probe"
    const prompt = body.input.findLastIndex(item => item.role === "user" && JSON.stringify(item).includes(label))
    if (prompt < 0) return denied()
    // Messages appended to session history can precede the pending user
    // message in the provider request. Bound each turn by the last reply.
    const previous = body.input.findLastIndex(item =>
      item.role === "assistant" && JSON.stringify(item).includes("mode started"))
    if (cleared && (previous < 0 || previous >= prompt)) return denied()
    const markers = body.input.slice(previous + 1).filter(item =>
      JSON.stringify(item).includes("<current_time_reminder>"))
    if (cleared) return markers.length === 0 ? answer("mode cleared") : denied()
    if (markers.length !== 1) return new Response(null, { status: 422 })
    if (markers[0].role !== "developer") return new Response(null, { status: 415 })
    return answer("mode started")
  }
  if (body.input.at(-1)?.type === "compaction_trigger") {
    if (!history.includes("seed fixture question")) return denied()
    compacted = true
    return events(
      { type: "response.output_item.done", output_index: 0, item: checkpoint },
      { type: "response.completed", response: { id: "resp_checkpoint", status: "completed", output: [checkpoint] } },
    )
  }
  if (history.includes("resume fixture question")) {
    if (compacted || history.includes("original reply") ||
        !body.input.some(p => p.type === "compaction" && p.encrypted_content === "opaque")) return denied()
    return answer("resumed checkpoint")
  }
  return history.includes("seed fixture question") ? answer("original reply") : denied()
}
