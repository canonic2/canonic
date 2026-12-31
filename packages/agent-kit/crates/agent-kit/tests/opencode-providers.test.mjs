// A disposable Node process. No network, ambient credentials, agent or SDK host.
import assert from "node:assert/strict"
import { readFileSync, readdirSync } from "node:fs"
import { isAbsolute, join } from "node:path"
import { test } from "node:test"
import { pathToFileURL } from "node:url"
import { ChatReasoning, GeminiFinish, bedrockReasoning, connect, connections, inventory, modelCatalog, Failure, retryAfterMs, spendLimit, svgUsage } from "../../agent-kit-opencode-client/src/opencode/api/catalog/provider.mjs"
import { reply } from "./support/opencode-wire.mjs"
import { mediaReply } from "./support/opencode-media.mjs"

const root = process.argv[2]
assert.ok(isAbsolute(root))
const pkg = join(root, "node_modules", "@opencode", "ai")
const metadata = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"))
assert.equal(metadata.name, "@opencode/ai")
assert.equal(metadata.version, "2.7.0")
const load = name => {
  const path = metadata.exports[name].import
  assert.ok(path.startsWith("./") && !path.includes(".."))
  return import(pathToFileURL(join(pkg, path)))
}

process.env = Object.create(null)
globalThis.fetch = () => assert.fail("Unexpected network operation")
const { AI, Media } = await load(".")
const providers = await load("./providers")
test("HTTP delay hints preserve zero and ignore negative or nonfinite overrides", () => {
  const at = 784111775100
  const date = "Sun, 06 Nov 1994 08:49:37 GMT"
  for (const [ms, retry, expected] of [
    ["0", "60", 0], ["-50", "60", 60000], ["NaN", date, 1900],
    ["Infinity", "0.01", 10], ["2.3", "60", 3], ["", "-5", undefined],
    ["-9", "", undefined], ["", "1.0001", 1001], ["", "bad date", undefined],
  ]) {
    const headers = new Headers({ "Retry-After-Ms": ms, "Retry-After": retry })
    assert.equal(retryAfterMs(headers, at), expected)
  }
  assert.equal(retryAfterMs(new Headers({ "Retry-After": date }), at + 3000), 0)
})
const baseURL = "https://provider.invalid/v1"
function build(name) {
  const options = { apiKey: "fixture", baseURL }
  if (name === "amazonBedrock") options.region = "us-east-1"
  if (name === "googleVertex") options.apiKey = false
  if (name.startsWith("cloudflare")) options.baseURL = "https://provider.invalid/ai/v1"
  if (name === "cloudflareAIGateway") options.gatewayApiKey = "fixture"
  return providers[name](options)
}
function sample(name, kind) {
  switch (kind) {
    case "chat": return { prompt: "agent fixture" }
    case "embedding": return { values: ["agent fixture"] }
    case "image":
    case "video": return { prompt: "agent fixture" }
    case "speech": return name === "deepgram" ? { text: "agent fixture" }
      : { text: "agent fixture", voice: "sample" }
    case "decision": return {
      input: [{ type: "text", text: "agent fixture" }],
      questions: [{ name: "ready", type: "predicate", instructions: "Is this ready?" }],
    }
    case "transcription": return {
      audio: name === "assemblyai" ? Media.url("https://media.invalid/fixture.wav")
        : Media.bytes(new TextEncoder().encode("fixture"), "audio/wav"),
    }
    default: assert.fail(kind)
  }
}

function transport(provider, reply, extra) {
  const calls = []
  const failures = []
  const client = connect({
    AI, provider, current: () => true, authorize: () => true,
    diagnose(error) {
      const messages = new Set([calls.at(-1)?.url.pathname])
      for (let depth = 0; error && depth < 6; depth++, error = error.cause) {
        messages.add(error.message)
      }
      failures.push([...messages].filter(Boolean).join(" | ").slice(0, 520))
    },
    async transport(request) {
      const body = await request.text()
      calls.push({ url: new URL(request.url), method: request.method, body })
      return reply(request)
    },
    ...extra,
  })
  return { client, calls, failures }
}

const refused = () => Response.json({ error: { message: "private-message" } }, { status: 400 })
test("invalid credential headers stop at request construction without leaking their value", async () => {
  const provider = build("openai")
  const marker = "synthetic-private-value"
  const stages = []
  let rejected
  const { client, calls, failures } = transport(provider, refused, {
    authorize({ stage }) { stages.push(stage); return true },
    AI: {
      make({ fetch }) {
        return AI.make({
          async fetch(url, init) {
            // A custom signing plugin produces a malformed header after model selection.
            try {
              return await fetch(url, { ...init, headers: { "x-api-key": marker + "\nline" } })
            } catch (error) {
              rejected = error
              throw error
            }
          },
        })
      },
    },
  })
  try {
    const route = { provider: provider.id, model: "sample", kind: "chat" }
    await assert.rejects(client.run(route, "text", { prompt: "fixture" }),
      error => error instanceof Failure && !error.message.includes(marker))
    assert.ok(rejected instanceof Failure)
    assert.equal(rejected.reason, "failed")
    assert.equal(rejected.cause, undefined)
    assert.ok(!failures.join().includes(marker))
    assert.deepEqual(stages, ["call"])
    assert.equal(calls.length, 0)
  } finally { await client.close() }
})

assert.equal(Object.keys(providers).length, 38)
const catalogs = join(pkg, "dist", "providers", "catalog")
const files = readdirSync(catalogs).filter(name => name.endsWith(".json"))
assert.equal(files.length, 33)
const owners = new Map(Object.keys(providers).map(name => [build(name).id, name]))
for (const file of files) {
  // The package ships moonshot.json under the provider ID moonshotai.
  const id = file === "moonshot.json" ? "moonshotai" : file.slice(0, -5)
  test("bind every bundled model before dispatch: " + id, async () => {
    const name = owners.get(id)
    assert.ok(name, id)
    const provider = build(name)
    const groups = JSON.parse(readFileSync(join(catalogs, file), "utf8"))
    const rows = modelCatalog(provider, groups)
    assert.equal(rows.length, Object.values(groups).reduce((n, models) => n + Object.keys(models).length, 0))
    assert.deepEqual(new Set(rows.map(row => row.route.model)), new Set(inventory(provider).models))
    let selected
    const { client, calls } = transport(provider, refused, {
      catalog: groups,
      authorize(event) { selected = event; return false },
    })
    try {
      for (const { route, definition } of rows) {
        selected = undefined
        await assert.rejects(client.run(route, "generate", sample(name, route.kind)),
          error => error instanceof Failure && error.reason === "declined", JSON.stringify(route))
        assert.equal(selected.stage, "call")
        assert.deepEqual(selected.route, route)
        const bound = selected.args[0].model
        assert.equal(bound.api.name, route.api)
        assert.equal(bound.kind, route.kind === "chat" ? "language" : route.kind)
        if (route.kind === "chat") {
          assert.deepEqual(bound.limits, definition.limits)
          assert.deepEqual(bound.cost, definition.cost)
        }
      }
      assert.equal(calls.length, 0)
      console.log("Catalog routes", id, rows.length, [...new Set(rows.map(row => row.route.kind))].sort().join(","))
    } finally { await client.close() }
  })
}

test("catalog membership is scoped to one API and kind, with a private snapshot", async () => {
  const provider = build("openai")
  const [first, second] = inventory(provider).methods.chat
  const groups = {
    [first]: { shared: { limits: { context: 100 }, headers: { extra: "private" } } },
    [second]: { shared: {}, only: {} },
  }
  const { client, calls } = transport(provider, refused, {
    catalog: groups,
    authorize(event) {
      assert.equal(event.route.api, first)
      assert.equal(event.args[0].model.limits.context, 100)
      return false
    },
  })
  const rows = modelCatalog(provider, groups)
  assert.equal(rows.length, 3)
  assert.equal(JSON.stringify(rows).includes("private"), false)
  groups[first].shared.limits.context = 500
  rows[0].definition.limits.context = 800
  assert.throws(() => modelCatalog(provider, { missing: {} }), Failure)
  try {
    const target = { provider: provider.id, kind: "chat", model: "shared" }
    for (const extra of [{}, { api: first, model: "only" }, { model: "unlisted" }, { kind: "image" }]) {
      await assert.rejects(client.run({ ...target, ...extra }, "generate", {}),
        error => error instanceof Failure && error.reason === "unavailable")
    }
    await assert.rejects(client.run({ ...target, api: first }, "generate", {}),
      error => error instanceof Failure && error.reason === "declined")
    assert.equal(calls.length, 0)
  } finally { await client.close() }
})

const routes = Object.keys(providers).flatMap(name => {
  const { methods } = inventory(build(name))
  const entries = Object.entries(methods).flatMap(([kind, protocols]) =>
    protocols.map(api => ({ name, kind, api, label: [name, kind, api].join("/") })))
  assert.ok(entries.length, name)
  return entries
})
assert.equal(new Set(routes.map(route => route.label)).size, routes.length)
assert.equal(routes.length, 149)
function model(api) {
  return api === "google-transcription" ? "gemini-3.5-transcribe" : "fixture-model"
}
for (const { name, kind, api, label } of routes) {
  test("published adapter reaches the host and handles refusal: " + label, async () => {
    const provider = build(name)
    const list = inventory(provider)
    assert.ok(api)
    const target = { provider: list.provider, model: model(api), kind, api }
    const { client, calls, failures } = transport(provider, refused)
    try {
      const input = sample(name, kind)
      await assert.rejects(client.run(target, "generate", input),
        error => error instanceof Failure && !error.message.includes("private-message"))
      assert.equal(calls.length, 1, name + "/" + api + ": " + failures.join())
      const [call] = calls
      assert.equal(call.url.hostname, "provider.invalid")
      assert.equal(call.method, "POST")
      if (api === "google-transcription") {
        const { inlineData } = JSON.parse(call.body).contents[0].parts[0]
        assert.equal(inlineData.mimeType, "audio/wav")
        assert.equal(Buffer.from(inlineData.data, "base64").toString(), "fixture")
      } else assert.match(call.body, /fixture/)
    } finally { await client.close() }
  })
}

// Real preset defaults, observed before any network I/O. The native SDK
// uses the same table and event sequences. Never log request headers.
const presets = JSON.parse(readFileSync(new URL("./fixtures/opencode-presets.json", import.meta.url), "utf8"))
for (const [name, preset] of Object.entries(presets)) {
  test("built-in provider routes the selected model: " + name, async () => {
    const provider = providers[name]({ apiKey: "fixture", ...preset.settings })
    const { model, api, auth } = preset
    assert.equal(inventory(provider).provider, preset.provider)
    let authenticated = false
    const { client, calls } = transport(provider, request => {
      authenticated = request.headers.get(auth) === (auth === "authorization" ? "Bearer fixture" : "fixture")
      for (const [key, value] of Object.entries(preset.headers ?? {})) {
        assert.equal(request.headers.get(key), value, key)
      }
      return reply(api, root, events)
    })
    try {
      const target = { provider: preset.provider, model, kind: "chat", api }
      assert.equal(await client.run(target, "text", sample(name, "chat")), "AB")
      assert.equal(calls.length, 1)
      const [{ url }] = calls
      assert.equal(url.protocol, "https:")
      assert.equal(url.host, preset.host)
      assert.ok(url.pathname.endsWith(preset.path), url.pathname)
      assert.ok(authenticated, "unexpected credential scheme")
    } finally { await client.close() }
  })
}

const decisions = JSON.parse(readFileSync(new URL("./fixtures/opencode-decisions.json", import.meta.url), "utf8"))
test("System One correlates typed choices, score labels, individual refusals and charged usage", async () => {
  const provider = build("typesafeAI")
  const { client, calls } = transport(provider, () => Response.json(decisions.response))
  const target = { provider: provider.id, model: "fixture-model", kind: "decision", api: "system-one" }
  try {
    const output = await client.run(target, "generate", {
      input: [{type: "text", text: "input"}], questions: decisions.questions,
    })
    assert.equal(calls.length, 1)
    assert.deepEqual(JSON.parse(calls[0].body), { model: target.model, state: "input", questions: decisions.wire })
    assert.deepEqual(output.answers, decisions.answers)
    assert.deepEqual(JSON.parse(JSON.stringify(output.usage)), decisions.usage)
  } finally { await client.close() }
})

for (const fault of ["missing", "extra", "probability", "collision"]) {
  test("System One rejects " + fault + " without retry", async () => {
    const provider = build("typesafeAI")
    const { response, questions } = structuredClone(decisions)
    if (fault === "missing") delete response.answers.rate
    if (fault === "extra") response.answers.extra = response.answers.rate
    if (fault === "probability") response.answers.present.noul = 2
    if (fault === "collision") questions[1].choices[1].value = "true"
    const { client, calls } = transport(provider, () => Response.json(response))
    const target = { provider: provider.id, model: "fixture-model", kind: "decision", api: "system-one" }
    try {
      const request = { input: [{ type: "text", text: "example" }], questions }
      await assert.rejects(client.run(target, "generate", request), Failure)
      assert.equal(calls.length, fault === "collision" ? 0 : 1)
    } finally { await client.close() }
  })
}

const placements = JSON.parse(readFileSync(new URL("./fixtures/opencode-decision-placement.json", import.meta.url), "utf8"))
for (const { provider: name, input, fields } of placements) {
  test("System One " + name + " places " + input.length + " input parts", async () => {
    const provider = build(name)
    const api = name === "baseten" ? "baseten-system-one" : "system-one"
    const { client, calls, failures } = transport(provider, req => mediaReply("decision", api, req))
    try {
      const parts = input.map(part => {
        if ("text" in part) return { type: "text", text: part.text }
        if ("json" in part) return { type: "json", value: part.json }
        return { type: "media", media: Media.bytes(new Uint8Array([1, 2, 3]), part.mime),
          ...(part.filename === undefined ? {} : { filename: part.filename }) }
      })
      const target = { provider: provider.id, model: model(api), kind: "decision", api }
      const result = await client.run(target, "generate", { ...sample(name, "decision"), input: parts })
      assert.equal(result.answers[0].probability, 0.8)
      assert.equal(calls.length, 1)
      const { model: selected, questions, ...actual } = JSON.parse(calls[0].body)
      assert.equal(selected, target.model)
      assert.equal(questions.ready.type, "noul")
      assert.deepEqual(actual, fields)
      assert.deepEqual(failures, [])
    } finally { await client.close() }
  })
}

const mediaPresets = JSON.parse(readFileSync(new URL("./fixtures/opencode-media-presets.json", import.meta.url), "utf8"))
assert.equal(new Set([...Object.keys(presets), ...Object.keys(mediaPresets)]).size, Object.keys(providers).length)
for (const [name, preset] of Object.entries(mediaPresets)) {
  test("built-in media provider routes the selected model: " + name, async () => {
    const { kind, api, model, provider } = preset
    const selected = providers[name]({ apiKey: "fixture" })
    const { client, calls, failures } = transport(selected, request => {
      assert.ok(request.url.startsWith(preset.base), "unexpected media endpoint")
      assert.equal(request.headers.get(preset.header), preset.value)
      return mediaReply(kind, api, request)
    }, { jobScope: "workspace/account" })
    try {
      const target = { kind, api, model, provider }
      const input = sample(name, kind)
      if (kind === "video" || name === "assemblyai") {
        const job = await client.startJob(target, input)
        assert.equal((await job.status()).status, "completed")
        const output = await job.result()
        if (kind === "video") assert.equal(output.videos.length, 1)
        else assert.equal(output.text, "sample text")
      } else {
        const output = await client.run(target, "generate", input)
        if (kind === "speech") assert.deepEqual([...output.audio.source.data], [1, 3, 2])
        else if (kind === "decision") assert.equal(output.answers[0].probability, 0.8)
        else assert.equal(output.text, "sample text")
      }
      assert.ok(calls.length > 0)
    } finally {
      await client.close()
      assert.deepEqual(failures, [])
    }
  })
}

function events(...items) {
  const bytes = new TextEncoder().encode(items.map(data => "data: " + JSON.stringify(data) + "\n\n").join(""))
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(bytes.slice(0, 15))
      controller.enqueue(bytes.slice(15))
      controller.close()
    },
  })
  return new Response(stream, { headers: { "content-type": "text/event-stream" } })
}

const chat = { provider: "openai-compatible", model: "sample", kind: "chat" }
const prompt = { prompt: "agent fixture" }

test("scalar chat reasoning wins while the signed native detail stays intact", async () => {
  const { client } = transport(build("openaiCompatible"), () => reply("chat-reasoning", root, events))
  try {
    const display = new ChatReasoning()
    const seen = []
    const raw = []
    for await (const event of client.stream(chat, { ...prompt, includeRaw: true })) {
      if (event.type !== "raw") continue
      const delta = event.data.choices[0].delta
      raw.push(delta)
      const text = display.push(delta)
      if (text) seen.push(text)
    }
    assert.deepEqual(seen, ["first ", "second"])
    assert.equal(raw[2].reasoning_details[0].signature, "opaque")
    assert.equal(new ChatReasoning().push(raw[2]), "first second")
  } finally { await client.close() }
})

test("custom chat fields keep precedence after a fallback", () => {
  for (const key of ["", "content", "role", "tool_calls", "refusal"]) {
    assert.throws(() => new ChatReasoning(key), Failure)
  }
  const display = new ChatReasoning("vendor")
  const details = { reasoning: "", reasoning_details: [
    { type: "encrypted", text: "hidden" }, { type: "summary", summary: "a" },
    { type: "reasoning.summary", summary: "b" },
  ] }
  assert.equal(display.push(details), "ab")
  assert.equal(display.push({ reasoning: "c" }), "c")
  assert.equal(display.push({ vendor: "d", reasoning: "e" }), "d")
  assert.equal(display.push(details), undefined)
})

function chunks() {
  return reply("chat-completions", root, events)
}

test("typed spend limits are distinct from transient throttling in Anthropic errors", async () => {
  const target = { provider: "anthropic", model: "sample", kind: "chat", api: "messages" }
  const problem = code => ({ type: "error", error: { type: "rate_limit_error", message: "private", details: { error_code: code } } })
  assert.equal(spendLimit("contract_spend_limit_reached"), false)
  assert.equal(spendLimit(problem("ramp_limit_exceeded")), false)
  assert.equal(spendLimit(problem("enforced_spend_limit_reached")), true)
  const { client, calls } = transport(build("anthropic"), () =>
    Response.json(problem("contract_spend_limit_reached"), { status: 429 }))
  try {
    await assert.rejects(client.run(target, "generate", prompt),
      error => error instanceof Failure && error.reason === "quota-exceeded" && !error.message.includes("private"))
    assert.equal(calls.length, 1)
  } finally { await client.close() }
})

for (const [api, field, mode] of [
  ["generate-content", "cacheControl", "OFF"],
  ["interactions", "cache_control", "off"],
]) {
  for (const name of ["google", "googleVertex"]) {
    test(name + " explicit cache policy on " + api, async () => {
      const provider = build(name)
      const target = { provider: provider.id, api, kind: "chat", model: "sample" }
      const { client, calls } = transport(provider, () => reply(api, root, events))
      try {
        for (const cache of [undefined, "auto", "none"]) {
          const body = Object.freeze({ fixture: true })
          const input = { ...prompt, http: { body } }
          if (cache) input.cache = cache
          await client.run(target, "generate", input)
          const sent = JSON.parse(calls.at(-1).body)
          assert.equal(sent.fixture, true)
          for (const key of ["cacheControl", "cache_control"]) {
            const optedOut = name === "google" && cache === "none" && key === field
            assert.deepEqual(sent[key], optedOut ? { mode } : undefined)
            assert.equal(sent.generationConfig?.[key], undefined)
            assert.equal(sent.generation_config?.[key], undefined)
          }
        }
        if (name === "google") {
          const http = { body: { [field]: { mode: "explicit" } } }
          await Array.fromAsync(client.stream(target, { ...prompt, cache: "none", http }))
          assert.equal(JSON.parse(calls.at(-1).body)[field].mode, "explicit")
        }
      } finally { await client.close() }
    })
  }
}

test("Gemini retains policy codes and only projects details from approved raw frames", async () => {
  const provider = build("google")
  const target = { provider: provider.id, api: "generate-content", kind: "chat", model: "sample" }
  const { client } = transport(provider, () => reply("gemini-policy", root, events))
  try {
    const generated = await client.run(target, "generate", prompt)
    assert.equal(generated.finish.reason, "content-filter")
    assert.equal(generated.finish.raw, "ESCALATION")
    const stream = await Array.fromAsync(client.stream(target, { ...prompt, includeRaw: true }))
    const done = stream.find(item => item.type === "finish")
    assert.equal(done.reason, "content-filter")
    assert.equal(done.raw, "ESCALATION")
    assert.equal(done.detail, "private notice")
  } finally { await client.close() }
})

test("Gemini clears continuation detail and preserves unknown termination reasons", () => {
  const finish = new GeminiFinish()
  for (const finishMessage of ["private", "", null]) finish.observe({ candidates: [{ finishMessage }] })
  assert.deepEqual(finish.apply({ raw: "PUP_LIMITED_DISABLED", reason: "unknown" }),
    { raw: "PUP_LIMITED_DISABLED", reason: "content-filter", detail: "private" })
  finish.observe({ candidates: [{ finishReason: "CONTINUATION" }] })
  const other = { raw: "IMAGE_OTHER", reason: "unknown" }
  assert.equal(finish.apply(other), other)
  assert.throws(() => finish.observe({ candidates: [{ finishMessage: 4 }] }), Failure)
})

test("Mistral reasoning is a subtotal in generated and streamed usage", async () => {
  const provider = build("mistral")
  const target = { provider: provider.id, api: "mistral-chat", model: "sample", kind: "chat" }
  const { client } = transport(provider, () => reply(target.api, root, events))
  const verify = usage => {
    assert.equal(usage.reasoningTokens, 6)
    assert.equal(usage.native.mistral.completion_tokens_details.reasoning_tokens, 6)
    assert.equal(usage.outputTokens, 8)
    assert.equal(usage.totalTokens, 13)
  }
  try {
    verify((await client.run(target, "generate", prompt)).usage)
    const records = await Array.fromAsync(client.stream(target, prompt))
    verify(records.find(event => event.type === "finish").usage)
  } finally { await client.close() }
})

const responses = { provider: "openai", model: "sample", api: "responses", kind: "chat" }
test("reasoning overlays match the installed 2.7.0 implementation across protocols", async () => {
  const cases = JSON.parse(readFileSync(new URL("support/opencode-reasoning.json", import.meta.url), "utf8"))
  const { lowerReasoning } = await import(pathToFileURL(join(pkg, "dist", "reasoning.js")))
  for (const [protocol, level, info, expected] of cases) {
    assert.deepEqual(lowerReasoning(level, info, protocol) ?? null, expected, protocol + " " + level)
  }
})

const updatesTable = JSON.parse(readFileSync(new URL("support/opencode-updates.json", import.meta.url), "utf8"))
for (const [index, row] of updatesTable.entries()) {
  test("native update support " + index + " " + row.api + " " + row.id, async () => {
    const { id, capabilities = {}, compatibility = {}, native = {}, body = {}, expect } = row
    if (["responses", "open-responses"].includes(row.api)) {
      const file = row.api === "responses" ? "openai-responses.js" : "open-responses.js"
      const { protocol } = await import(pathToFileURL(join(pkg, "dist/protocols", file)))
      assert.equal(protocol.supportsEffortUpdates({ model: { id, capabilities }, native, http: { body } }), expect[1])
      return
    }
    if (row.api === "interactions") {
      const { protocol } = await import(pathToFileURL(join(pkg, "dist/protocols/google-interactions.js")))
      assert.equal(protocol.toolUpdates.placeable({ model: { id, capabilities } }), expect[0])
      return
    }
    const api = row.api === "mantle" ? "messages" : row.api
    const provider = build(row.api === "messages" ? "anthropic" : "amazonBedrock")
    const catalog = { [api]: { [id]: { capabilities, compatibility } } }
    const target = { provider: provider.id, model: id, api, kind: "chat" }
    const { client, calls } = transport(provider, () => reply(api, root, events), { catalog })
    try {
      const messages = [{ role: "user", content: "first" }]
      if (api === "messages") messages.push(
        { role: "system", content: [{ type: "text", text: "host update" }] },
        { role: "assistant", content: "acknowledged" },
        { role: "system", content: [{ type: "effort", previous: "low" }] },
        { role: "user", content: "next" },
      )
      await client.run(target, "generate", { messages, native, http: { body } })
      assert.equal(calls.length, 1)
      const sent = JSON.parse(calls[0].body)
      const thinking = api === "messages" ? sent.thinking : sent.additionalModelRequestFields?.thinking
      assert.equal(thinking?.block_binding?.prefix_mismatch_behavior === "drop_block", expect[2])
      if (api === "messages") {
        const changes = sent.messages.filter(message => message.role === "system")
        assert.equal(changes.some(message => message.content.some(p => p.text === "host update")), expect[0])
        const reset = changes.find(message => message.output_config)?.output_config.effort
        assert.equal(reset !== undefined, expect[1])
        assert.equal(reset ?? null, expect[3])
        if (expect[1]) assert.equal(sent.output_config.effort, "low")
      }
    } finally { await client.close() }
  })
}

test("compatibility preserves cache denials and rejects malformed capability overrides before approval", async () => {
  const provider = build("openaiCompatible")
  const api = "chat-completions"
  const compatibility = { streamUsage: false, supportsPromptCacheKey: true }
  const catalog = { [api]: {
    sample: { compatibility, capabilities: { cache: false } },
    custom: { compatibility: { ...compatibility, cacheFormat: "alibaba" } },
    invalid: { compatibility: { supportsSystemUpdates: "no" } },
  } }
  const models = []
  const { client, calls } = transport(provider, () => reply(api, root, events), {
    catalog, authorize(event) {
      if (event.stage === "call") models.push(event.args[0].model.capabilities)
      return true
    },
  })
  const run = model => client.run({ provider: provider.id, kind: "chat", api, model }, "generate", prompt)
  try {
    await run("sample")
    await run("custom")
    await assert.rejects(run("invalid"), Failure)
    assert.equal(models.length, 2)
    assert.equal(models[0].cache, false)
    assert.deepEqual(models[1].cache.explicit.targets, ["system", "messages"])
    assert.equal(models[1].cache.affinity, true)
    assert.equal(calls.length, 2)
    for (const call of calls) assert.equal(JSON.parse(call.body).stream_options, undefined)
  } finally { await client.close() }
})

const offered = name => ({ name, description: "fixture", inputSchema: { type: "object", properties: {} } })
const update = (add, remove = []) => ({ role: "system", content: [], tools: { add: add.map(offered), remove } })
const requestWithUpdates = {
  tools: [offered("read")],
  messages: [{ role: "user", content: "test" }, update(["write"]), { role: "assistant", content: "next" },
    { role: "user", content: "more" }, update([], ["read"])],
}
const changes = ["add", "replace", "remove"]

test("Bedrock Converse preserves the caller's model-specific reasoning fields", async () => {
  const table = JSON.parse(readFileSync(new URL("support/opencode-bedrock.json", import.meta.url), "utf8"))
  const provider = build("amazonBedrock")
  const { client, calls } = transport(provider, () => reply("converse", root, events))
  try {
    for (const [model, setting, expected] of table) {
      const overlay = bedrockReasoning(model, setting, true)
      const route = { provider: provider.id, model, kind: "chat", api: "converse" }
      assert.deepEqual(overlay.body.additionalModelRequestFields, expected)
      await client.run(route, "generate", { ...prompt, http: overlay })
      const sent = JSON.parse(calls.at(-1).body)
      for (const [key, value] of Object.entries(expected)) {
        assert.deepEqual(sent.additionalModelRequestFields[key], value, model)
      }
    }
    assert.deepEqual(bedrockReasoning("us.anthropic.claude", 4096),
      { settings: { thinking: { type: "enabled", budgetTokens: 4096 } } })
    assert.throws(() => bedrockReasoning("", true), Failure)
  } finally { await client.close() }
})

test("OpenAI image SVG MIME and native accounting stay independent", async () => {
  const document = JSON.parse(readFileSync(new URL("support/opencode-svg.json", import.meta.url), "utf8"))
  const provider = build("openai")
  const frame = { output_format: "svg", b64_json: document.data[0].b64_json }
  const { client, calls } = transport(provider, () => JSON.parse(calls.at(-1).body).stream
    ? events(
        { ...frame, type: "image_generation.partial_image", partial_image_index: 0 },
        { ...frame, type: "image_generation.completed" },
      )
    : Response.json(document))
  const route = { provider: provider.id, model: "gpt-image-2", kind: "image", api: "openai-images" }
  try {
    for (const totals of [21, undefined]) {
      const result = await client.run(route, "generate", { ...prompt, native: { outputFormat: "svg" } })
      const projected = svgUsage(provider.id, document, result)
      assert.equal(projected.images[0].mediaType, "image/svg+xml")
      assert.equal(projected.images[0].inline().mediaType, "image/svg+xml")
      assert.equal(projected.usage.totalTokens, totals)
      assert.deepEqual(projected.usage.native.openai.svg_usage, document.svg_usage)
      assert.throws(() => svgUsage(provider.id, { svg_usage: { model: "other" } }, projected), Failure)
      delete document.usage
    }
    const stream = await Array.fromAsync(client.stream(route, prompt))
    assert.deepEqual(stream.filter(event => event.image).map(event => event.image.mediaType),
      ["image/svg+xml", "image/svg+xml"])
  } finally { await client.close() }
})

test("Responses constrains freeform execute headers separately from file access", async () => {
  const tool = JSON.parse(readFileSync(new URL("support/opencode-execute.json", import.meta.url), "utf8"))
  const capabilities = { tools: { freeform: ["text", "lark"] } }
  const catalog = { responses: { sample: { capabilities } } }
  const { client, calls } = transport(build("openai"), () => reply("responses", root, events), { catalog })
  try {
    await client.run(responses, "generate", { ...prompt, tools: [tool] })
    const [offered] = JSON.parse(calls[0].body).tools
    assert.equal(offered.type, "custom")
    assert.equal(offered.format.syntax, "lark")
    assert.match(offered.format.definition, /@options:/)
    assert.match(offered.format.definition, /timeout/)
    assert.match(offered.format.definition, /background/)
    assert.equal(tool.description, "Run")
  } finally { await client.close() }
})

test("Responses notices can be enabled for one call, with changes folded on the next call", async () => {
  const capabilities = { tools: { updates: changes } }
  const catalog = { responses: { sample: { capabilities } } }
  const { client, calls } = transport(build("openai"), () => reply("responses", root, events), { catalog })
  try {
    await assert.rejects(client.run(responses, "text", requestWithUpdates), Failure)
    assert.equal(calls.length, 0)
    await client.run(responses, "generate", requestWithUpdates, { toolUpdates: true })
    const first = JSON.parse(calls[0].body)
    assert.deepEqual(first.input.filter(m => m.type === "additional_tools").map(m => m.tools.map(t => t.name)),
      [["read"], ["write"]])
    assert.ok(first.input.some(m => m.role === "developer" && typeof m.content === "string" && m.content.includes("read")))
    await client.run(responses, "generate", requestWithUpdates)
    const current = JSON.parse(calls[1].body)
    assert.deepEqual(current.tools.map(t => t.name), ["write"])
    assert.ok(!current.input.some(m => m.role === "developer"))
    assert.deepEqual(requestWithUpdates.tools.map(t => t.name), ["read"])
    await assert.rejects(client.run(responses, "generate", requestWithUpdates, { toolUpdates: "yes" }), Failure)
    assert.equal(calls.length, 2)
  } finally { await client.close() }
})

test("a model-driven connection respects individual refusals and explicit empty compatibility", async () => {
  const capabilities = { tools: { updates: changes } }
  const catalog = { responses: { sample: { capabilities },
    fixed: { capabilities, compatibility: { supportsToolUpdates: [] } } } }
  assert.throws(() => transport(build("openai"), chunks, { toolUpdates: "yes" }), Failure)
  const { client, calls } = transport(build("openai"), () => reply("responses", root, events),
    { catalog, toolUpdates: true })
  try {
    await client.run(responses, "generate", requestWithUpdates)
    await client.run(responses, "generate", requestWithUpdates, { toolUpdates: false })
    await client.run({ ...responses, model: "fixed" }, "generate", requestWithUpdates)
    await client.run(responses, "generate", requestWithUpdates)
    const sent = calls.map(call => JSON.parse(call.body))
    assert.deepEqual(sent.map(body => body.input.some(m => m.type === "additional_tools")),
      [true, false, false, true])
    for (const body of sent.slice(1, 3)) assert.deepEqual(body.tools.map(t => t.name), ["write"])
  } finally { await client.close() }
})

test("Messages honors explicit compatibility, both change kinds and the empty-user fallback", async () => {
  const capabilities = { systemUpdates: true, tools: { updates: [] } }
  const compatibility = { supportsToolUpdates: changes }
  const catalog = { messages: { sample: { capabilities, compatibility } } }
  const target = { provider: "anthropic", model: "sample", kind: "chat", api: "messages" }
  const { client, calls } = transport(build("anthropic"), () => reply("messages", root, events), { catalog })
  try {
    for await (const _ of client.stream(target, requestWithUpdates, { toolUpdates: true })) { /* drain */ }
    const sent = JSON.parse(calls[0].body)
    const blocks = sent.messages.filter(m => m.role === "system").flatMap(m => m.content)
    assert.deepEqual(blocks.map(b => b.type), ["tool_addition", "tool_removal"])
    assert.equal(blocks[0].tool.definition.name, "write")
    assert.equal(blocks[1].tool.name, "read")
    const messages = [{ role: "user", content: "start" }, { role: "assistant", content: "ok" },
      { role: "user", content: "   " }, update(["write"])]
    await client.run(target, "generate", { tools: [offered("read")], messages }, { toolUpdates: true })
    const merged = JSON.parse(calls[1].body)
    assert.deepEqual(merged.tools.map(t => t.name), ["read", "write"])
    assert.ok(!merged.messages.some(m => m.role === "system"))
  } finally { await client.close() }
})

test("portable reasoning respects catalog limits, explicit native settings and unsupported models", async () => {
  const capabilities = { reasoning: { supported: true, effort: ["low", "high"] } }
  const catalog = { responses: { sample: { capabilities }, off: { capabilities: { reasoning: { supported: false } } } } }
  const { client, calls } = transport(build("openai"), () => reply("responses", root, events), { catalog })
  try {
    for (const [reasoning, effort] of [["none", "low"], ["medium", "high"], ["max", "high"]]) {
      await client.run(responses, "text", { ...prompt, reasoning })
      assert.equal(JSON.parse(calls.at(-1).body).reasoning.effort, effort)
    }
    await client.run(responses, "text", { ...prompt, reasoning: "medium", native: { reasoningEffort: "low" } })
    assert.equal(JSON.parse(calls.at(-1).body).reasoning.effort, "low")
    await client.run({ ...responses, model: "off" }, "text", { ...prompt, reasoning: "high" })
    assert.equal(JSON.parse(calls.at(-1).body).reasoning?.effort, undefined)
  } finally { await client.close() }
})

const checkpoint = { type: "compaction", id: "cp_one", encrypted_content: "opaque" }
function completed(item = checkpoint) {
  return { type: "response.completed", response: { id: "resp_1", status: "completed", output: [item] } }
}

for (const mechanism of ["trigger", "endpoint"]) {
  test("scoped native compaction and replay via " + mechanism, async () => {
    const trigger = mechanism === "trigger"
    let live = true, allowReplay = false
    const { client, calls, failures } = transport(build("openai"), () => {
      if (calls.length === 2) return reply("responses", root, events)
      return trigger ? events(
        { type: "response.created", response: { id: "resp_1" } },
        { type: "response.output_item.done", output_index: 0, item: checkpoint },
        completed(),
      ) : Response.json({ object: "response.compaction", output: [
        { type: "message", role: "developer", content: "do not replay" },
        checkpoint,
        { type: "message", role: "user", content: [{ type: "input_text", text: "retained" }] },
      ] })
    }, {
      current: () => live,
      authorize: event => event.stage !== "replay" || allowReplay,
    })
    try {
      assert.deepEqual(client.compactionMethods(responses), ["trigger", "endpoint"])
      const input = trigger ? prompt : { ...prompt, http: { body: { stream: true, store: true } } }
      const handle = await client.compact(responses, input, { mechanism })
      assert.equal(handle.responseID, trigger ? "resp_1" : undefined)
      assert.deepEqual(handle.route, responses)
      const first = JSON.parse(calls[0].body)
      assert.equal(calls[0].url.pathname, trigger ? "/v1/responses" : "/v1/responses/compact")
      if (trigger) assert.equal(first.input.at(-1).type, "compaction_trigger")
      else {
        assert.equal(first.stream, undefined)
        assert.equal(first.store, undefined)
      }
      await assert.rejects(handle.replay(responses), { reason: "declined" })
      allowReplay = true
      await assert.rejects(handle.replay({ ...responses, model: "other" }), { reason: "checkpoint identity" })
      await assert.rejects(handle.replay(responses, { signal: AbortSignal.abort() }), { reason: "cancelled" })
      const copy = await handle.replay(responses)
      copy[0].content[0].encrypted = "changed"
      const messages = await handle.replay(responses)
      assert.equal(messages.length, trigger ? 1 : 2)
      assert.equal(messages[0].content[0].encrypted, "opaque")
      messages.push({ role: "user", content: [{ type: "text", text: "continue" }] })
      await client.run(responses, "text", { messages })
      assert.match(calls[1].body, /"encrypted_content":"opaque"/)
      assert.doesNotMatch(calls[1].body, /do not replay|changed/)
      if (!trigger) assert.match(calls[1].body, /retained/)
      live = false
      await assert.rejects(handle.replay(responses), { reason: "revoked" })
      await client.close()
      await assert.rejects(handle.replay(responses), { reason: "cancelled" })
      assert.equal(calls.length, 2)
      assert.deepEqual(failures, [])
    } finally { await client.close() }
  })
}

test("missing and inconsistent checkpoints cannot be replayed", async () => {
  const invalid = [
    [{ type: "response.incomplete" }],
    [{ type: "response.created", response: { id: "resp_other" } }, completed()],
    [completed({ ...checkpoint, encrypted_content: "" })],
    [{ type: "response.output_item.done", output_index: 0, item: checkpoint },
      completed({ ...checkpoint, encrypted_content: "conflict" })],
    [{ type: "response.output_item.done", output_index: 1, item: checkpoint }, completed()],
  ]
  const { client, calls } = transport(build("openai"), () => events(...invalid[calls.length - 1]))
  try {
    await assert.rejects(client.compact(responses, prompt), { reason: "unavailable" })
    assert.equal(calls.length, 0)
    for (const _ of invalid) {
      await assert.rejects(client.compact(responses, prompt, { mechanism: "trigger" }),
        error => error instanceof Failure && !error.message.includes("opaque"))
    }
    assert.equal(calls.length, invalid.length)
  } finally { await client.close() }
})

test("Messages in-band compaction carries the host edit and returns replayable text", async () => {
  const target = { provider: "anthropic", model: "sample", kind: "chat", api: "messages" }
  const native = { contextManagement: { edits: [{
    type: "compact_20260112", trigger: { type: "input_tokens", value: 50000 },
    pauseAfterCompaction: true, instructions: "host summary",
  }] } }
  const { client, calls } = transport(build("anthropic"), request => {
    assert.match(request.headers.get("anthropic-beta"), /compact-2026-01-12/)
    if (calls.length > 1) return reply("messages", root, events)
    return reply("messages", root, (start, _block, _delta, stop, finish, end) => events(
      start,
      { type: "content_block_start", index: 0, content_block: { type: "compaction", content: null } },
      { type: "content_block_delta", index: 0, delta: { type: "compaction_delta", content: "resume here" } },
      stop, finish, end,
    ))
  })
  try {
    assert.deepEqual(client.compactionMethods(target), [])
    await assert.rejects(client.compact(target, prompt, { mechanism: "endpoint" }), { reason: "unavailable" })
    const parts = []
    for await (const event of client.stream(target, { ...prompt, native })) {
      if (event.type === "compaction") parts.push(event)
    }
    assert.equal(parts.length, 1)
    assert.equal(parts[0].text, "resume here")
    assert.equal(parts[0].provider, target.provider)
    const edit = JSON.parse(calls[0].body).context_management.edits[0]
    assert.equal(edit.instructions, "host summary")
    assert.equal(edit.pause_after_compaction, true)
    await client.run(target, "text", { messages: [
      { role: "assistant", content: parts },
      { role: "user", content: [{ type: "text", text: "continue" }] },
    ] })
    const body = JSON.parse(calls[1].body)
    assert.equal(body.context_management, undefined)
    assert.deepEqual(body.messages[0].content, [{ type: "compaction", content: "resume here" }])
  } finally { await client.close() }
})

test("collect and stream preserve the host input and native finish", async () => {
  const { client, calls, failures } = transport(build("openaiCompatible"), chunks)
  try {
    const route = chat
    const text = await client.run(route, "text", prompt)
    assert.equal(text, "AB")
    const records = []
    for await (const event of client.stream(route, prompt)) records.push(event)
    assert.equal(records.filter(e => e.type === "text-delta").map(e => e.text).join(""), "AB")
    assert.ok(records.some(event => event.type === "finish"))
    assert.equal(calls.length, 2)
    for (const call of calls) {
      assert.deepEqual(JSON.parse(call.body).messages, [{ role: "user", content: prompt.prompt }])
    }
  } finally {
    await client.close()
    assert.deepEqual(failures, [])
  }
})

test("model and account checks gate transport and close cancels pending work", async () => {
  let live = true
  let mode = "allow"
  const stages = []
  const entered = Promise.withResolvers()
  const { client, calls } = transport(build("openaiCompatible"), async request => {
    entered.resolve(request.signal)
    return new Promise((_, reject) => {
      request.signal.addEventListener("abort", () => reject(request.signal.reason), { once: true })
    })
  }, {
    // A custom SDK transport can lose the per-call signal. Closing
    // the connection must still abort the admitted HTTP request.
    AI: { make: ({ fetch }) => AI.make({ fetch: (url, init) => fetch(url, { ...init, signal: null }) }) },
    current: () => live,
    authorize(event) {
      stages.push(event.stage)
      if (mode === "revoke") live = false
      return mode !== event.stage
    },
  })
  try {
    for (const change of [{ provider: "other" }, { api: "other" }, { kind: "unknown" }]) {
      await assert.rejects(client.run({ ...chat, ...change }, "text", prompt), Failure)
    }
    await assert.rejects(client.run(chat, "text", { ...prompt, model: {} }), Failure)
    assert.deepEqual(stages, [])
    mode = "revoke"
    await assert.rejects(client.run(chat, "text", prompt), { reason: "revoked" })
    live = true
    mode = "http"
    await assert.rejects(client.run(chat, "text", prompt), Failure)
    assert.deepEqual(stages, ["call", "call", "http"])
    assert.deepEqual(calls, [])
    mode = "allow"
    const run = assert.rejects(client.run(chat, "text", prompt), { reason: "cancelled" })
    const signal = await entered.promise
    assert.equal(signal.aborted, false)
    const done = client.close()
    assert.equal(signal.aborted, true)
    assert.equal(client.close(), done)
    await Promise.all([done, run])
    await assert.rejects(client.run(chat, "text", prompt), { reason: "cancelled" })
    assert.equal(calls.length, 1)
  } finally { await client.close() }
})

for (const stage of ["call", "http", "transport"]) {
  test("abort interrupts an uncooperative " + stage + " and discards late results", async () => {
    const entered = Promise.withResolvers()
    const resume = Promise.withResolvers()
    const stop = new AbortController()
    const { client, calls } = transport(build("openaiCompatible"), () => {
      entered.resolve()
      return resume.promise
    }, {
      authorize(event, signal) {
        if (event.stage !== stage) return true
        entered.resolve(signal)
        return resume.promise
      },
    })
    try {
      const result = assert.rejects(client.run(chat, "text", prompt, { signal: stop.signal }),
        { reason: "cancelled" })
      const signal = await entered.promise
      stop.abort()
      await result
      if (signal) assert.ok(signal.aborted)
      resume.resolve(stage === "transport" ? chunks() : true)
      await new Promise(resolve => setImmediate(resolve))
      assert.equal(calls.length, stage === "transport" ? 1 : 0)
    } finally {
      resume.resolve(false)
      await client.close()
    }
  })
}

test("close interrupts a stalled read even when iterator cleanup is blocked", async () => {
  const entered = Promise.withResolvers()
  const blocked = Promise.withResolvers()
  let returned = 0
  const iterator = {
    [Symbol.asyncIterator]() { return this },
    next() {
      entered.resolve()
      return blocked.promise
    },
    return() {
      returned++
      return blocked.promise
    },
  }
  const { client } = transport(build("openaiCompatible"), chunks, {
    AI: { make: () => ({ stream: () => iterator, dispose() {} }) },
  })
  const stream = client.stream(chat, prompt)
  const result = assert.rejects(stream.next(), { reason: "cancelled" })
  await entered.promise
  await client.close()
  await result
  assert.equal(returned, 1)
  blocked.reject(Error("late private failure"))
  assert.ok((await stream.next()).done)
})

test("both unary SDK shapes retain the admitted route without retrying a failed call", async () => {
  const provider = build("openai")
  for (const [kind, method] of [["embedding", "embed"], ["decision", "decide"]]) {
    const target = { provider: provider.id, kind, model: "fixture" }
    const stages = []
    let nested = 0
    let direct = 0
    const sdk = {
      dispose() {},
      [kind]: { generate(input) { nested++; return input.model.id } },
    }
    const { client } = transport(provider, refused, {
      AI: { make: () => sdk },
      authorize({ stage, route, action }) {
        stages.push([stage, route.kind, action])
        return true
      },
    })
    try {
      const input = sample("openai", kind)
      assert.equal(await client.run(target, "generate", input), "fixture")
      sdk[method] = () => { direct++; throw Error("private") }
      await assert.rejects(client.run(target, "generate", input), { reason: "failed" })
      assert.equal(nested, 1)
      assert.equal(direct, 1)
      assert.deepEqual(stages, [["call", kind, "generate"], ["call", kind, "generate"]])
    } finally { await client.close() }
  }
})

test("native embedding result retains its order and consumes no chat input", async () => {
  const provider = build("openai")
  const { client, calls, failures } = transport(provider, () => Response.json({
    object: "list", model: "text-embedding-3-small",
    data: [{ index: 0, object: "embedding", embedding: [0.3, 0.5] }],
    usage: { prompt_tokens: 2, total_tokens: 2 },
  }))
  try {
    const output = await client.run({ provider: provider.id, kind: "embedding", model: "text-embedding-3-small" },
      "generate", sample("openai", "embedding"))
    assert.deepEqual(output.embeddings, [[0.3, 0.5]])
    assert.equal(calls.length, 1)
    assert.equal(JSON.parse(calls[0].body).messages, undefined)
  } finally {
    await client.close()
    assert.deepEqual(failures, [])
  }
})

for (const { name, kind, api, label } of routes) {
  test("published adapter decodes native success: " + label, async () => {
    const provider = build(name)
    const list = inventory(provider)
    const target = { provider: list.provider, kind, model: model(api), api }
    const { client, calls, failures } = transport(provider, request => {
      if (kind === "chat") return reply(api, root, events)
      return mediaReply(kind, api, request)
    }, { jobScope: "workspace/account" })
    try {
      const input = sample(name, kind)
      if (kind === "chat") {
        assert.equal(await client.run(target, "text", input), "AB")
      } else if (kind === "embedding") {
        const result = await client.run(target, "generate", input)
        assert.deepEqual(result.embeddings, [[0.25, 0.5]])
      } else if (kind === "image") {
        const result = await client.run(target, "generate", input)
        assert.equal(result.images.length, 1)
        const { source } = result.images[0]
        if (["zai-images", "alibaba-images"].includes(api)) {
          assert.equal(source.type, "url")
          assert.equal(String(source.url), "https://media.invalid/result.png")
        } else assert.deepEqual([...source.data], [1, 2, 3])
      } else if (kind === "speech") {
        const result = await client.run(target, "generate", input)
        assert.equal(result.audio.source.type, "bytes")
        assert.deepEqual([...result.audio.source.data], [1, 3, 2])
      } else if (kind === "decision") {
        const result = await client.run(target, "generate", input)
        assert.equal(result.answers[0].probability, 0.8)
      } else if (kind === "transcription" && name !== "assemblyai") {
        const result = await client.run(target, "generate", input)
        assert.equal(result.text, "sample text")
      } else {
        const job = await client.startJob(target, input)
        assert.equal(job.ticket.id, "job-1")
        const status = await job.status()
        assert.equal(status.status, "completed")
        const result = await job.result()
        if (kind === "transcription") {
          assert.equal(result.text, "sample text")
        } else {
          assert.equal(result.videos[0].source.type, "url")
          const expected = api === "meta-video" ? baseURL + "/videos/job-1/content" : "https://media.invalid/result.mp4"
          assert.equal(String(result.videos[0].source.url), expected)
        }
        if (api === "seedance-video") {
          await client.run(target, "cancel", "another-job")
          assert.equal(calls.at(-1).method, "DELETE")
          assert.match(calls.at(-1).url.pathname, /another-job$/)
        }
        assert.match(calls[1].url.href, /job-1/)
      }
      assert.ok(calls.length > 0)
      assert.ok(calls.every(call => call.url.hostname === "provider.invalid"))
    } finally {
      await client.close()
      assert.deepEqual(failures, [])
    }
  })
}

test("a persisted job must match the approved account, API, provider and model", async () => {
  const route = { provider: "opencode", kind: "video", model: "sample", api: "seedance-video" }
  const jobScope = "workspace-a/account-1"
  const reply = request => mediaReply(route.kind, route.api, request)
  const first = transport(build("opencode"), reply, { jobScope })
  let ticket
  try {
    const handle = await first.client.startJob(route, prompt)
    assert.equal(handle.receipt.id, "job-1")
    assert.ok(Object.isFrozen(handle.ticket))
    ticket = JSON.parse(JSON.stringify(handle.ticket))
    assert.deepEqual(ticket, { ...route, scope: jobScope, id: "job-1" })
    assert.equal(first.calls.length, 1)
  } finally { await first.client.close() }

  let resume = false
  let current = true
  const stages = []
  const next = transport(build("opencode"), reply, {
    jobScope,
    current: () => current,
    authorize(event) {
      stages.push(event.stage)
      return event.stage !== "resume" || resume
    },
  })
  try {
    for (const change of [{ scope: "other" }, { kind: "image" }, { api: "xai-video" },
      { provider: "other" }, { model: "other" }, { id: "" }]) {
      await assert.rejects(next.client.resumeJob(route, { ...ticket, ...change }), Failure)
    }
    assert.deepEqual(stages, [])
    await assert.rejects(next.client.resumeJob(route, ticket), { reason: "declined" })
    resume = true
    const handle = await next.client.resumeJob(route, ticket)
    assert.deepEqual(stages, ["resume", "resume"])
    assert.deepEqual(next.calls, [])
    ticket.id = "replacement"
    await assert.rejects(handle.cancel(), { reason: "job state" })
    assert.equal((await handle.status()).status, "completed")
    assert.equal((await handle.result()).videos.length, 1)
    assert.deepEqual(stages.slice(2), ["call", "http", "call", "http"])
    assert.ok(next.calls.every(call => call.url.pathname.endsWith("/job-1")))
    await assert.rejects(handle.cancel(), { reason: "job state" })
    current = false
    await assert.rejects(handle.result(), { reason: "revoked" })
    assert.equal(next.calls.length, 2)
  } finally { await next.client.close() }
})

test("a lost cancellation has to be reconciled and is never automatically repeated", async () => {
  const target = { provider: "opencode", kind: "video", model: "sample", api: "seedance-video" }
  const started = Promise.withResolvers()
  const release = Promise.withResolvers()
  const { client, calls } = transport(build("opencode"), async request => {
    if (request.method === "DELETE") {
      started.resolve()
      await release.promise
      return refused()
    }
    return mediaReply(target.kind, target.api, request)
  }, { jobScope: "workspace/account" })
  try {
    const handle = await client.startJob(target, prompt)
    const attempt = assert.rejects(handle.cancel(), Failure)
    await started.promise
    await assert.rejects(handle.cancel(), { reason: "busy" })
    await assert.rejects(handle.status(), { reason: "busy" })
    release.resolve()
    await attempt
    await assert.rejects(handle.cancel(), { reason: "job state" })
    assert.equal((await handle.status()).status, "completed")
    await assert.rejects(handle.cancel(), { reason: "job state" })
    assert.deepEqual(calls.map(call => call.method), ["POST", "DELETE", "GET"])
  } finally {
    release.resolve()
    await client.close()
  }
})

test("a resumed job can cancel once after running is confirmed", async () => {
  const target = { provider: "opencode", kind: "video", model: "sample", api: "seedance-video" }
  const ticket = { ...target, scope: "account", id: "job-1" }
  const { client, calls } = transport(build("opencode"), request => request.method === "GET"
    ? Response.json({ id: ticket.id, status: "running" })
    : new Response(null, { status: 204 }), { jobScope: ticket.scope })
  try {
    const job = await client.resumeJob(target, ticket)
    await job.status()
    await job.cancel()
    await assert.rejects(job.cancel(), { reason: "job state" })
    await assert.rejects(job.result(), { reason: "job state" })
    assert.deepEqual(calls.map(call => call.method), ["GET", "DELETE"])
  } finally { await client.close() }
})

test("queued, unrecognized and expired outcomes never grant retrieval", async () => {
  const target = { provider: "opencode", kind: "video", model: "sample", api: "seedance-video" }
  const states = ["running", "unrecognized", "expired"]
  const video = {
    start: () => ({ id: "job-1", status: "queued" }),
    status: () => ({ id: "job-1", status: states.shift() }),
    cancel: () => assert.fail("unexpected cancellation"),
    result: () => assert.fail("unexpected retrieval"),
  }
  const { client } = transport(build("opencode"), chunks, {
    jobScope: "workspace/account", AI: { make: () => ({ video, dispose() {} }) },
  })
  try {
    const job = await client.startJob(target, prompt)
    await assert.rejects(job.result(), { reason: "job state" })
    assert.equal((await job.status()).status, "running")
    assert.equal((await job.status()).status, "unrecognized")
    await assert.rejects(job.cancel(), { reason: "job state" })
    assert.equal((await job.status()).status, "expired")
    for (const method of ["result", "cancel", "status"]) {
      await assert.rejects(job[method](), { reason: "job state" })
    }
  } finally { await client.close() }
})

test("credential replacement suppresses buffered provider events", async () => {
  let current = true
  const { client, calls } = transport(build("openaiCompatible"), chunks, { current: () => current })
  try {
    const stream = client.stream(chat, prompt)
    let event
    do {
      event = await stream.next()
      assert.equal(event.done, false)
    } while (event.value.type !== "text-delta")
    assert.equal(event.value.text, "A")
    current = false
    await assert.rejects(stream.next(), { reason: "revoked" })
    assert.equal((await stream.next()).done, true)
    assert.equal(calls.length, 1)
  } finally { await client.close() }
})

test("a superseded account cannot finish binding or keep a live handle", async () => {
  const pool = connections()
  const releases = []
  const configure = name => ({
    AI, provider: build("openaiCompatible"), transport: chunks,
    current: () => true, authorize: () => true,
    release: () => releases.push(name),
  })
  const started = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const old = pool.replace("workspace", async signal => {
    started.resolve(signal)
    await finish.promise
    return configure("old")
  })
  const signal = await started.promise
  const next = pool.replace("workspace", () => configure("new"))
  assert.ok(signal.aborted)
  finish.resolve()
  await assert.rejects(old, { reason: "revoked" })
  const fresh = await next
  assert.equal(pool.get("workspace"), fresh)
  assert.deepEqual(releases, ["old"])
  assert.equal(await fresh.run(chat, "text", prompt), "AB")
  await pool.remove("workspace")
  assert.equal(pool.get("workspace"), undefined)
  await assert.rejects(fresh.run(chat, "text", prompt), Failure)
  await pool.replace("other", () => configure("other"))
  await pool.close()
  await pool.close()
  await assert.rejects(pool.replace("closed", () => configure("missing")), Failure)
  assert.deepEqual(releases, ["old", "new", "other"])
})

test("cleanup errors are redacted and failed setup releases acquired state", async () => {
  const pool = connections()
  const releases = []
  await assert.rejects(pool.replace("a", () => ({
    current: () => true, release: () => releases.push("invalid"),
  })), { reason: "setup failed" })
  assert.deepEqual(releases, ["invalid"])
  await pool.replace("a", () => ({
    AI, provider: build("openaiCompatible"), current: () => true,
    transport: chunks, authorize: () => false,
    release() { throw Error("private detail") },
  }))
  await assert.rejects(pool.close(), { message: "Provider cleanup failed" })
})
