// This module never sends a network request. Only the configured model
// and a synthetic user message can produce the expected reply.
// Only a fresh host can finish a previously submitted video.
let submitted = false
let overflowed = false

export default async function fetch(input, init) {
  const request = new Request(input, init)
  if (request.method === "GET" && request.url === "https://model.invalid/v1/videos/video-fixture" &&
      request.headers.get("authorization") === "Bearer offline") {
    return Response.json(submitted ? { status: "pending" } :
      { status: "done", video: { url: "https://asset.invalid/sample.mp4" } })
  }
  if (request.method === "GET" && request.url === "https://asset.invalid/sample.mp4" &&
      !request.headers.has("authorization")) {
    // A file type box exercises storage and byte transfer without playback.
    const bytes = Uint8Array.from([0, 0, 0, 20, 102, 116, 121, 112, 105, 115, 111, 109,
      0, 0, 2, 0, 105, 115, 111, 109])
    return new Response(bytes, { headers: { "content-type": "video/mp4" } })
  }
  if (request.method !== "POST" ||
      request.headers.get("authorization") !== "Bearer offline") {
    return new Response(null, { status: 403 })
  }
  if (request.url === "https://model.invalid/v1/realtime/client_secrets") {
    const { session } = await request.json()
    if (session.model !== "voice-hosted" || session.instructions !== "fixture") {
      return new Response(null, { status: 400 })
    }
    return Response.json({ value: "ephemeral", expires_at: Math.floor(Date.now() / 1000) + 60 })
  }
  if (request.url === "https://model.invalid/v1/realtime/calls?dcid=4") {
    const data = await request.formData()
    if (data.get("sdp") !== "fixture-offer" || JSON.parse(data.get("session")).model !== "voice-hosted") {
      return new Response(null, { status: 400 })
    }
    return new Response("fixture-answer", { headers: { "content-type": "application/sdp" } })
  }
  if (request.url === "https://model.invalid/v1/videos/generations") {
    const { model, prompt, duration, generate_audio } = await request.json()
    if (submitted || model !== "clip" || prompt !== "fixture motion" || duration !== 5 || generate_audio !== false) {
      return new Response(null, { status: 400 })
    }
    submitted = true
    return Response.json({ request_id: "video-fixture" })
  }
  if (request.url === "https://model.invalid/v1/images/generations") {
    const { model, prompt } = await request.json()
    if (model !== "gpt-image-1" || prompt !== "fixture pixel") return new Response(null, { status: 400 })
    const pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    return Response.json({ data: [{ b64_json: pixel }], output_format: "png" })
  }
  if (request.url === "https://model.invalid/v1/audio/speech") {
    const body = await request.json()
    if (body.model !== "gpt-4o-mini-tts" || body.input !== "fixture sound" ||
        body.response_format !== "pcm" || body.voice !== "alloy" || body.speed !== 1.25 || body.stream_format !== "sse") {
      return new Response(null, { status: 400 })
    }
    const frames = [{ type: "speech.audio.delta", audio: "AQI=" },
      { type: "speech.audio.delta", audio: "AwQ=" }, { type: "speech.audio.done" }]
    const data = frames.map(frame => "data: " + JSON.stringify(frame) + "\n\n").join("")
    return new Response(data, { headers: { "content-type": "text/event-stream" } })
  }
  if (request.url === "https://model.invalid/v1/audio/transcriptions") {
    const form = await request.formData()
    if (form.get("model") !== "whisper-1" || form.get("response_format") !== "verbose_json" ||
        form.get("language") !== "en" || form.get("file")?.size !== 3) return new Response(null, { status: 400 })
    return Response.json({ text: "example", words: [{ word: "example", start: 0.25, end: 1.25 }] })
  }
  if (request.url === "https://model.invalid/v1/decisions") {
    const { model, input, questions } = await request.json()
    if (model !== "judge" || input[0].content[0].text !== "example" ||
        questions[1].choices[0].value !== true || questions[1].choices[1].value !== "true") {
      return new Response(null, { status: 400 })
    }
    // The provider returns named results out of order. The SDK restores request order.
    return Response.json({ model, answers: [
      { name: "extra", type: "refusal" },
      { name: "grade", type: "score", score: 0.5, confidence: 0.5, probabilities: [
        { value: 0, label: "low", probability: 0.5 }, { value: 1, label: "high", probability: 0.5 }] },
      { name: "pick", type: "choice", choice: "true", confidence: 1, probabilities: [
        { value: true, probability: 0 }, { value: "true", probability: 1 }] },
      { name: "match", type: "predicate", probability: 0.75 }
    ] })
  }
  if (request.url !== "https://model.invalid/v1/chat/completions") {
    return new Response(null, { status: 403 })
  }
  const { model, messages, stream, tools } = await request.json()
  if (model !== "sample" || !stream ||
      !messages.some(m => m.role === "user" && JSON.stringify(m.content).includes("fixture question"))) {
    return new Response(null, { status: 400 })
  }
  const attached = messages.find(m => m.role === "user" && JSON.stringify(m.content).includes("asset fixture question"))
  if (attached && (!Array.isArray(attached.content) ||
      !attached.content.some(p => p.type === "image_url" && p.image_url.url.startsWith("data:image/")))) {
    return new Response(null, { status: 400 })
  }
  const lookup = tools?.find(tool => tool.function?.name === "lookup")
  const job = messages.some(message => message.role === "user" &&
    JSON.stringify(message.content).includes("background fixture question"))
  const blocking = messages.some(message => message.role === "user" &&
    JSON.stringify(message.content).includes("blocking background fixture question"))
  const call = messages.find(message => message.role === "tool" && (job || message.tool_call_id === "call_one"))
  if (job && !call && !tools?.some(tool => tool.function?.name === "shell")) {
    return new Response(null, { status: 400 })
  }
  if (call && !job && !JSON.stringify(call.content).includes("value from host")) {
    return new Response(null, { status: 400 })
  }
  // The service checks for a section heading and retries a malformed summary.
  const history = JSON.stringify(messages)
  let watch
  if (history.includes("watch-guide-") && globalThis.process?.env?.WATCH_GUIDE === "1") {
    const current = history.includes("guide-version-final")
    const intermediate = history.includes("guide-version-intermediate")
    watch = intermediate ? "intermediate" : current ? "final" : "baseline"
    if (history.includes("watch-guide-arm fixture question")) {
      // Signal after assembling the immutable request. Let the Rust
      // test update the private project before this answer completes.
      const { readFile, writeFile } = await import("node:fs/promises")
      await writeFile("guide-armed", "", { flag: "wx", mode: 0o600 })
      const deadline = performance.now() + 5000
      while (await readFile("AGENTS.md", "utf8") !== "guide-version-final") {
        if (performance.now() > deadline) throw Error("missing guide update")
        await new Promise(resolve => setTimeout(resolve, 10))
      }
    }
  }
  const guidance = [...history.matchAll(/guide-step-([1-6]) fixture question/g)].at(-1)
  if (guidance) {
    const step = Number(guidance[1])
    if (!history.includes("project-instruction-sample") ||
        (step >= 2 && step <= 4 && !history.includes("alpha-instruction")) ||
        (step >= 5 && (history.includes("alpha-instruction") ||
          !history.includes("Retain the offline checkpoint."))) ||
        (step >= 4 && !history.includes("beta-instruction"))) {
      return new Response(null, { status: 400 })
    }
  }
  const resumed = messages.some(m => m.role === "user" &&
    JSON.stringify(m.content).includes("Retain the offline checkpoint."))
  const compact = !resumed && messages.some(m => m.role === "user" &&
    JSON.stringify(m.content).includes("## Objective") && JSON.stringify(m.content).includes("## Decisions"))
  const overflow = history.includes("overflow continuation fixture question")
  if (!compact && !resumed && overflow) {
    if (overflowed) return new Response(null, { status: 400 })
    overflowed = true
    return Response.json({ error: {
      code: "context_length_exceeded", type: "invalid_request_error",
      message: "Maximum context length is 64000 tokens"
    } }, { status: 400 })
  }
  const choices = watch ? [
    { delta: { role: "assistant", content: watch }, finish_reason: "stop" }
  ] : compact ? [
    { delta: { role: "assistant", content: "## Objective\nRetain the offline checkpoint." }, finish_reason: "stop" }
  ] : resumed && (overflowed || history.includes("measured continuation fixture question")) ? [
    { delta: { role: "assistant", content: "checkpoint resumed" } },
    { delta: {}, finish_reason: "stop" }
  ] : call ? [
    { delta: { role: "assistant", content: "tool returned" }, finish_reason: "stop" }
  ] : lookup || job ? [
    { delta: { role: "assistant", tool_calls: [{
      index: 0, id: "call_one", type: "function",
      function: job
        ? { name: "shell", arguments: JSON.stringify({ command: "/bin/sleep 18", background: !blocking }) }
        : { name: "lookup", arguments: JSON.stringify({ key: "one" }) }
    }] } },
    { delta: {}, finish_reason: "tool_calls" }
  ] : [
    { delta: { role: "assistant", content: "offline " } },
    { delta: { content: "answer" }, finish_reason: "stop" },
  ]
  const measured = !compact && !resumed && history.includes("measured seed fixture question")
  const frames = choices.map(choice => JSON.stringify({
    id: "one", model, choices: [{ index: 0, ...choice }],
    usage: measured && choice.finish_reason === "stop"
      ? { prompt_tokens: 50000, completion_tokens: 2, total_tokens: 50002 } : undefined
  }))
  const body = [...frames, "[DONE]"].map(frame => "data: " + frame + "\n\n").join("")
  return new Response(body, { headers: { "content-type": "text/event-stream" } })
}
