// Opaque result bytes and reserved URLs for in-memory provider comparisons.
const videoURL = "https://media.invalid/result.mp4"
const imageURL = "https://media.invalid/result.png"
const audio = "AQMC"
const image = "AQID"
const job = "job-1"
const words = "sample text"

function content(part) {
  return { candidates: [{ index: 0, finishReason: "STOP", content: {
    role: "model", parts: [part],
  } }] }
}

function interaction(part) {
  return { object: "interaction", id: job, status: "completed", model: "sample",
    steps: [{ type: "model_output", content: [part] }] }
}

function embedding(api) {
  const vector = [0.25, 0.5]
  switch (api) {
    case "google-vertex-predict-embeddings":
      return { predictions: [{ embeddings: { values: vector, statistics: { token_count: 2 } } }] }
    case "google-vertex-embed-content":
      return { embedding: { values: vector } }
    case "google-embed-content":
      return { embeddings: [{ values: vector }] }
    case "openai-embeddings":
      return { object: "list", model: "sample", data: [{ object: "embedding", index: 0, embedding: vector }],
        usage: { prompt_tokens: 2, total_tokens: 2 } }
    default: throw Error(api)
  }
}

function decision(api) {
  const answers = { ready: { type: "noul", noul: 0.8 } }
  switch (api) {
    case "openai-decisions":
      return { id: "decision-1", model: "sample", object: "decision", created_at: 10,
        answers: [{ type: "predicate", name: "ready", probability: 0.8 }] }
    case "cloudflare-run-decisions":
      return { success: true, errors: [], messages: [], result: { model: "sample", answers } }
    default: return { model: "sample", answers }
  }
}

function picture(api) {
  switch (api) {
    case "google-images":
      return content({ inlineData: { mimeType: "image/png", data: image } })
    case "interactions-images":
      return interaction({ type: "image", mime_type: "image/png", data: image })
    case "alibaba-images":
      return { request_id: "sample", output: { choices: [{ finish_reason: "stop",
        message: { role: "assistant", content: [{ image: imageURL }] } }] } }
    case "cloudflare-workers-ai-images":
      return { success: true, errors: [], messages: [], result: { image } }
    case "minimax-images":
      return { base_resp: { status_code: 0, status_msg: "success" }, data: { image_base64: [image] } }
    case "zai-images":
      return { created: 10, data: [{ url: imageURL }] }
    default: return { created: 10, data: [{ b64_json: image }] }
  }
}

function transcription(api, request) {
  switch (api) {
    case "assemblyai-transcription":
      return request.method === "POST" ? { id: job, status: "queued" }
        : { id: job, status: "completed", text: words }
    case "deepgram-transcription":
      return { results: { channels: [{ alternatives: [{ transcript: words, confidence: 1, words: [] }] }] } }
    case "elevenlabs-transcription":
      return { language_code: "eng", language_probability: 1, text: words, words: [] }
    case "google-transcription":
      return content({ audioTranscription: { text: words, speakerLabel: "spk_1" } })
    case "openai-transcription": return { text: words }
    default: throw Error(api)
  }
}

function video(api, request) {
  const start = request.method === "POST"
  switch (api) {
    case "google-interactions-video":
      return start ? { id: job, object: "interaction", model: "sample", status: "in_progress", steps: [] }
        : interaction({ type: "video", uri: videoURL, mime_type: "video/mp4" })
    case "xai-video":
      return start ? { request_id: job } : { status: "done", video: { url: videoURL, duration: 5, respect_moderation: true } }
    case "openrouter-video":
      return { id: job, status: start ? "queued" : "completed", unsigned_urls: start ? [] : [videoURL] }
    case "meta-video":
      return { id: job, status: start ? "queued" : "completed" }
    case "minimax-video":
      return start ? { task_id: job, base_resp: { status_code: 0, status_msg: "success" } }
        : { task: { id: job, status: "succeeded", content: { url: videoURL } } }
    case "seedance-video":
      return start ? { id: job, status: "queued" } : { status: "succeeded", content: { video_url: videoURL } }
    default: throw Error(api)
  }
}

export function mediaReply(kind, api, request) {
  if (request.method === "DELETE") return new Response(null, { status: 204 })
  switch (kind) {
    case "decision": return Response.json(decision(api))
    case "image": return Response.json(picture(api))
    case "embedding": return Response.json(embedding(api))
    case "transcription": return Response.json(transcription(api, request))
    case "video": return Response.json(video(api, request))
    case "speech":
      if (api === "google-speech") {
        return Response.json(content({ inlineData: { mimeType: "audio/L16;codec=pcm;rate=24000", data: audio } }))
      }
      return new Response(Uint8Array.from([1, 3, 2]), { headers: { "content-type": "audio/mpeg" } })
    default: throw Error(kind)
  }
}
