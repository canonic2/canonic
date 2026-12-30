// Use one connection per approved provider, credential and location.
// The host supplies an initialized provider and the only HTTP transport.
const constructors = new Map([
  ["chat", "model"], ["image", "image"], ["video", "video"],
  ["decision", "decision"], ["embedding", "embedding"],
  ["speech", "speech"], ["transcription", "transcription"],
])

export class Failure extends Error {
  constructor(reason) {
    super("Provider " + reason)
    this.reason = reason
  }
}

function check(condition, reason = "unavailable") {
  if (!condition) throw new Failure(reason)
}

// Parse a bounded error payload only. A throttled request can also
// report rate_limit_error, so inspect the structured spending code.
export function spendLimit(body) {
  if (typeof body === "string") {
    try { body = JSON.parse(body) } catch { return false }
  }
  const problem = body?.error
  return [problem?.details?.error_code, problem?.code, problem?.type, body?.code].some(code =>
    typeof code === "string" && ["contract_spend_limit_reached", "enforced_spend_limit_reached"].includes(code.toLowerCase()))
}

const policyStops = new Set(["SAFETY", "IMAGE_SAFETY", "RECITATION", "IMAGE_RECITATION",
  "BLOCKLIST", "PROHIBITED_CONTENT", "IMAGE_PROHIBITED_CONTENT", "SPII", "MODEL_ARMOR",
  "LANGUAGE", "ESCALATION", "PUP_LIMITED_DISABLED"])

// One private projection per Generate Content stream. Use raw frames
// only when the host has explicitly opted into provider metadata.
export class GeminiFinish {
  #detail
  reset() { this.#detail = undefined }
  observe(frame) {
    const first = frame?.candidates?.[0]
    const detail = first?.finishMessage
    check(detail == null || typeof detail === "string", "invalid finish")
    if (detail) this.#detail = detail
    if (first?.finishReason === "CONTINUATION") this.reset()
  }
  apply(finish) {
    const reason = policyStops.has(finish.raw) ? "content-filter" : finish.reason
    if (this.#detail && finish.detail == null) return { ...finish, reason, detail: this.#detail }
    return finish.reason === reason ? finish : { ...finish, reason }
  }
  project(event) {
    if (event.type === "raw") this.observe(event.data)
    if (event.type === "step-start") this.reset()
    if (event.type !== "finish" && event.type !== "step-finish") return event
    const result = this.apply(event)
    if (event.type === "finish") this.reset()
    return result
  }
}

// Feed approved choices[i].delta records for one choice and attempt.
// Keep signed details on the original event for any authorized replay.
export class ChatReasoning {
  #preferred
  #scalar = false
  constructor(field) {
    if (field !== undefined) {
      check(typeof field === "string" && field.trim() && !["role", "content", "refusal", "tool_calls"].includes(field))
      this.#preferred = field
    }
  }
  push(delta) {
    if (!delta || typeof delta !== "object") return
    for (const name of [this.#preferred, "reasoning_content", "reasoning", "reasoning_text"]) {
      if (!name || !Object.hasOwn(delta, name)) continue
      const value = delta[name]
      if (typeof value !== "string" || !value.length) continue
      this.#preferred ??= name
      this.#scalar = true
      return value
    }
    if (this.#scalar || !Array.isArray(delta.reasoning_details)) return
    let display = ""
    for (const part of delta.reasoning_details) {
      const piece = part?.type === "reasoning.text" ? part.text
        : ["reasoning.summary", "summary"].includes(part?.type) ? part.summary : undefined
      if (typeof piece === "string") display += piece
    }
    return display || undefined
  }
}

// Read the original response headers before translating an SDK error.
// The application still decides whether a retry is appropriate.
export function retryAfterMs(headers, now) {
  const limit = value => Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.ceil(value)))
  const milliseconds = headers.get("retry-after-ms")?.trim()
  if (milliseconds) {
    const delay = Number(milliseconds)
    if (Number.isFinite(delay) && delay >= 0) return limit(delay)
  }
  const raw = headers.get("retry-after")?.trim()
  if (!raw) return undefined
  const seconds = Number(raw)
  if (Number.isFinite(seconds)) return seconds < 0 ? undefined : limit(1000 * seconds)
  const date = Date.parse(raw)
  return Number.isFinite(date) && Number.isFinite(now) ? limit(date - now) : undefined
}

function valid(value) {
  return typeof value === "string" && value.trim() !== ""
}

// Stop waiting even if the host ignores abort. Observe late failures as
// well. A cancelled wait cannot establish whether a write took effect.
async function interruptible(pending, signal) {
  const stopped = Promise.withResolvers()
  const cancel = () => stopped.reject(new Failure("cancelled"))
  signal.addEventListener("abort", cancel, { once: true })
  try {
    if (signal.aborted) cancel()
    return await Promise.race([stopped.promise, pending])
  } finally {
    signal.removeEventListener("abort", cancel)
  }
}

export function inventory(provider) {
  check(valid(provider.id))
  const methods = Object.create(null)
  for (const [kind, method] of constructors) {
    if (typeof provider[method] !== "function") continue
    const apis = provider.apis?.[kind === "chat" ? "language" : kind]
    methods[kind] = [apis ?? []].flat().map(api => api.name).filter(valid)
  }
  return { provider: provider.id, methods, models: [...(provider.models ?? [])] }
}

// The provider's flat ID list loses API and modality. Use the host's
// reviewed per-API definitions to retain both, even for a shared ID.
function catalogIndex(snapshot, groups) {
  const index = new Map()
  const record = value => value && typeof value === "object" && !Array.isArray(value)
  check(record(groups))
  const facts = ["capabilities", "compatibility", "limits", "modalities", "cost"]
  for (const [api, models] of Object.entries(groups)) {
    const matches = Object.keys(snapshot.methods).filter(kind => snapshot.methods[kind].includes(api))
    check(matches.length === 1 && record(models))
    const [kind] = matches
    for (const [model, source] of Object.entries(models)) {
      check(valid(model) && record(source))
      const definition = { api }
      for (const key of facts) {
        if (Object.hasOwn(source, key)) definition[key] = structuredClone(source[key])
      }
      const route = Object.freeze({ provider: snapshot.provider, model, api, kind })
      if (!index.has(model)) index.set(model, [])
      index.get(model).push({ route, definition })
    }
  }
  return index
}

export function modelCatalog(provider, groups) {
  const index = catalogIndex(inventory(provider), groups)
  return [...index.values()].flat()
}

// Preserve caller overlays, including invalid inputs for SDK validation.
// Only the Developer API accepts an instruction to disable implicit caching.
function cachePolicy(route, input) {
  if (route.kind !== "chat" || route.provider !== "google" || input.cache !== "none") return input
  const generate = route.api === "generate-content"
  if (!generate && route.api !== "interactions") return input
  const field = generate ? "cacheControl" : "cache_control"
  const http = input.http
  const body = http?.body
  const current = body?.[field]
  for (const value of [http, body, current]) {
    if (value !== undefined && (!value || typeof value !== "object" || Array.isArray(value))) return input
  }
  const control = { mode: generate ? "OFF" : "off", ...current }
  return { ...input, http: { ...http, body: { ...body, [field]: control } } }
}

// The SDK reads these settings from model capabilities. Preserve explicit
// false, the model's existing facts and the caller's per-call tool policy.
function languageModel(model, enabled) {
  const options = model.compatibility ?? {}
  const base = model.capabilities ?? {}
  const changes = {}
  for (const [option, field] of [
    ["supportsEffortUpdates", "updates"],
    ["supportsThinkingBlockBinding", "blockBinding"],
  ]) {
    if (!Object.hasOwn(options, option)) continue
    check(typeof options[option] === "boolean")
    changes.reasoning ??= { ...base.reasoning }
    changes.reasoning[field] = options[option]
  }
  for (const [option, field] of [["supportsSystemUpdates", "systemUpdates"], ["streamUsage", "streamUsage"]]) {
    if (!Object.hasOwn(options, option)) continue
    check(typeof options[option] === "boolean")
    changes[field] = options[option]
  }
  if (Object.hasOwn(options, "cacheFormat")) {
    check(["anthropic", "alibaba"].includes(options.cacheFormat))
    const targets = options.cacheFormat === "alibaba" ? ["system", "messages"] : ["tools", "system", "messages"]
    changes.cache = { ...base.cache, explicit: { targets } }
  }
  if (Object.hasOwn(options, "supportsPromptCacheKey")) {
    check(typeof options.supportsPromptCacheKey === "boolean")
    if (base.cache !== false) {
      changes.cache ??= { ...base.cache }
      changes.cache.affinity = options.supportsPromptCacheKey
    }
  }
  // The SDK folds tool changes unless the host opts into notices.
  const updates = options.supportsToolUpdates === undefined ? base.tools?.updates : options.supportsToolUpdates
  if (enabled && updates !== undefined) {
    check(Array.isArray(updates) && updates.every(kind => ["add", "remove", "replace"].includes(kind)))
    changes.tools = { ...base.tools, updates: [...updates] }
  } else if (base.tools?.updates !== undefined) {
    changes.tools = { ...base.tools }
    delete changes.tools.updates
  }
  if (Object.keys(changes).length === 0) return model
  return { ...model, capabilities: { ...base, ...changes } }
}

// Supply typed settings as native options and the body as an explicit
// request overlay. The host still approves the final signed wire request.
export function bedrockReasoning(model, setting, adaptive = false) {
  check(valid(model) && typeof adaptive === "boolean", "invalid reasoning")
  const claude = model.includes("anthropic")
  const nova = model.includes("amazon.nova")
  const thinking = { type: "adaptive", display: "summarized" }
  const wire = additionalModelRequestFields => ({ body: { additionalModelRequestFields } })
  if (typeof setting === "boolean") {
    if (claude) return wire({ thinking: setting ? thinking : { type: "disabled" } })
    if (nova) return wire({ reasoningConfig: { type: setting ? "enabled" : "disabled" } })
    return wire({ reasoning_effort: setting ? "high" : "none" })
  }
  if (Number.isSafeInteger(setting) && setting >= 0) {
    const config = { type: "enabled", budgetTokens: setting }
    return claude ? { settings: { thinking: config } } : wire({ reasoningConfig: config })
  }
  check(valid(setting), "invalid reasoning")
  if (claude) return wire({ output_config: { effort: setting }, ...(adaptive && { thinking }) })
  if (nova) return wire({ reasoningConfig: { type: "enabled", maxReasoningEffort: setting } })
  if (model.includes("amazon.ergo") || model.includes("xai.")
    || (model.includes("openai.") && !model.includes("openai.gpt-oss"))) {
    return wire({ reasoning: { effort: setting } })
  }
  return wire({ reasoning_effort: setting })
}

// Apply the companion model's counters to the SDK result from the same
// approved, bounded HTTP document. Leave the generated-image totals intact.
export function svgUsage(provider, document, result) {
  check(valid(provider) && document && typeof document === "object" && !Array.isArray(document), "invalid usage")
  const extra = document.svg_usage
  if (extra == null) return result
  check(typeof extra === "object" && !Array.isArray(extra)
    && (extra.model === undefined || typeof extra.model === "string"), "invalid usage")
  for (const field of ["input_tokens", "output_tokens", "reasoning_tokens", "total_tokens"]) {
    const value = extra[field]
    check(value === undefined || (Number.isSafeInteger(value) && value >= 0), "invalid usage")
  }
  const usage = result.usage ?? {}
  const native = usage.native ?? {}
  const fields = Object.hasOwn(native, provider) ? native[provider] : {}
  const previous = fields.svg_usage
  check(previous == null || JSON.stringify(previous) === JSON.stringify(extra), "conflicting usage")
  return { ...result, usage: { ...usage, native: {
    ...native, [provider]: { ...fields, svg_usage: structuredClone(extra) },
  } } }
}

// Update the fresh SDK asset in place so it retains its private source
// state and methods, including URL retrieval under the host's policy.
function imageType(result) {
  const normalize = image => {
    if (image?.mediaType !== "image/svg") return
    image.mediaType = "image/svg+xml"
    if (image.source?.mediaType === "image/svg") image.source = { ...image.source, mediaType: image.mediaType }
  }
  if (Array.isArray(result?.images)) result.images.forEach(normalize)
  normalize(result?.image)
  return result
}

// The 2.7 SDK carries this output subtotal only in native metadata.
function usageFor(route, result) {
  if (route.api === "openai-images") return imageType(result)
  if (route.api !== "mistral-chat" || !result?.usage || result.usage.reasoningTokens != null) return result
  const usage = result.usage
  const count = usage.native?.mistral?.completion_tokens_details?.reasoning_tokens
  if (!Number.isSafeInteger(count) || count < 0) return result
  return { ...result, usage: { ...usage, reasoningTokens: count } }
}

export function connect({ AI, provider, transport, authorize, current, webSocket, diagnose, jobScope, catalog,
  toolUpdates: modelUpdates = false }) {
  check(typeof modelUpdates === "boolean")
  const snapshot = inventory(provider)
  const index = catalog === undefined ? undefined : catalogIndex(snapshot, catalog)
  check(typeof transport === "function" && typeof authorize === "function" && typeof current === "function")
  const stop = new AbortController()
  function active(signal) {
    check(!stop.signal.aborted && !signal?.aborted, "cancelled")
    check(current() === true && provider.id === snapshot.provider, "revoked")
  }
  function lifetime(signal) {
    return signal ? AbortSignal.any([signal, stop.signal]) : stop.signal
  }
  async function admit(event, signal) {
    active(signal)
    check(await interruptible(authorize(event, signal), signal) === true, "declined")
    active(signal)
  }
  const client = AI.make({
    webSocket,
    async fetch(url, init) {
      // Fetch validation errors can quote a credential. Keep them out of
      // SDK error chains, including the host's private diagnostics.
      let request
      try {
        const source = init?.signal === undefined && url instanceof Request ? url.signal : init?.signal
        request = new Request(url, { ...init, signal: lifetime(source) })
      } catch { throw new Failure("failed") }
      const { signal } = request
      await admit({ stage: "http", request }, signal)
      active(signal)
      return interruptible(transport(request), signal)
    },
  })

  function bind(target) {
    const { provider: id, model, kind, api } = target
    const method = constructors.get(kind)
    check(id === snapshot.provider && valid(model) && method && snapshot.methods[kind])
    check(api === undefined || (valid(api) && snapshot.methods[kind].includes(api)))
    let definition = api === undefined ? undefined : { api }
    if (index) {
      const choices = index.get(model)?.filter(({ route }) =>
        route.kind === kind && (api === undefined || route.api === api))
      check(choices?.length === 1)
      definition = structuredClone(choices[0].definition)
    }
    const selected = definition?.api
    const bound = definition === undefined ? provider[method](model) : provider[method](model, definition)
    check(bound.id === model && bound.provider === id && (!selected || bound.api?.name === selected))
    if (index) check(bound.kind === (kind === "chat" ? "language" : kind))
    return { bound, route: Object.freeze({ provider: id, model, kind, api: bound.api?.name }) }
  }

  async function prepare(target, action, input, options, requireCompaction = false) {
    active(options.signal)
    check(!options.webSocket || (webSocket && typeof webSocket !== "boolean"))
    const { bound, route } = bind(target)
    const { kind } = route
    if (requireCompaction) check(methods(bound, route).includes(options.mechanism))
    const signal = lifetime(options.signal)
    const { toolUpdates = kind === "chat" && modelUpdates, ...rest } = options
    check(typeof toolUpdates === "boolean" && (!toolUpdates || kind === "chat"))
    const params = { ...rest, signal }
    // 2.7 moved these unary calls onto the client. Keep the route and
    // action stable for policy and never retry an invocation on another API.
    const direct = kind === "embedding" ? "embed" : kind === "decision" ? "decide" : undefined
    const flat = action === "generate" && direct && typeof client[direct] === "function"
    const operation = kind === "chat" || flat ? client : client[kind]
    const method = flat ? direct : action
    check(typeof operation?.[method] === "function")
    const job = ["status", "result", "cancel"].includes(action)
    if (job) check(valid(input))
    else check(input && typeof input === "object" && !Object.hasOwn(input, "model"))
    const model = kind === "chat" ? languageModel(bound, toolUpdates) : bound
    const args = job ? [bound, input, params] : [{ ...cachePolicy(route, input), model }, params]
    await admit({ stage: "call", route, action, args }, signal)
    return {
      route, signal,
      start() {
        active(signal)
        return operation[method](...args)
      },
    }
  }

  function report(error) {
    try { diagnose?.(error) } catch { /* Private diagnostics are optional. */ }
  }
  function failure(error, signal) {
    if (error instanceof Failure) return error
    report(error)
    if (stop.signal.aborted || signal?.aborted) return new Failure("cancelled")
    if (spendLimit(error?.reason?.body)) return new Failure("quota-exceeded")
    return new Failure("failed")
  }
  async function run(target, action, input, options = {}) {
    try {
      const allowed = target.kind === "chat"
        ? ["text", "generate", "compact"]
        : ["generate", "start", "status", "result", "cancel"]
      check(allowed.includes(action))
      const call = await prepare(target, action, input, options)
      const result = await interruptible(call.start(), call.signal)
      active(call.signal)
      if (call.route.api === "generate-content" && result?.finish) {
        return { ...result, finish: new GeminiFinish().apply(result.finish) }
      }
      return usageFor(call.route, result)
    } catch (error) { throw failure(error, options.signal) }
  }
  function methods(bound, route) {
    if (route.kind !== "chat" || typeof client.canCompact !== "function") return []
    return ["trigger", "endpoint"].filter(mechanism => client.canCompact(bound, { mechanism }))
  }

  function compactionMethods(target) {
    try {
      active()
      const { bound, route } = bind(target)
      const result = methods(bound, route)
      active()
      return result
    } catch (error) { throw failure(error) }
  }

  // A native checkpoint belongs to this connection and its resolved
  // provider, model and API. The caller owns retention and storage.
  async function compact(target, input, options = {}) {
    try {
      const { mechanism } = options
      const call = await prepare(target, "compact", input, { ...options, mechanism }, true)
      const result = await interruptible(call.start(), call.signal)
      active(call.signal)
      const { route } = call
      let messages
      if (mechanism === "trigger") {
        check(valid(result.responseID) && result.checkpoint?.type === "compaction" && valid(result.checkpoint.id))
        messages = [{ role: "assistant", content: [result.checkpoint] }]
      } else {
        check(Array.isArray(result.replacement))
        messages = result.replacement
      }
      const parts = messages.flatMap(message => message.content).filter(part => part?.type === "compaction")
      check(parts.length > 0 && parts.every(part => part.provider === route.provider && valid(part.encrypted)))
      async function replay(next, { signal } = {}) {
        try {
          active(signal)
          const selected = bind(next).route
          check(Object.keys(route).every(key => route[key] === selected[key]), "checkpoint identity")
          await admit({ stage: "replay", route, mechanism }, lifetime(signal))
          active(signal)
          return structuredClone(messages)
        } catch (error) { throw failure(error, signal) }
      }
      return Object.freeze({ route, mechanism, usage: result.usage, responseID: result.responseID, replay })
    } catch (error) { throw failure(error, options.signal) }
  }

  async function* stream(target, input, options = {}, action = "stream") {
    try {
      check(action === "stream" || (target.kind === "chat" && action === "loop"))
      const call = await prepare(target, action, input, options)
      const gemini = call.route.api === "generate-content" ? new GeminiFinish() : undefined
      const events = call.start()
      const iterator = events[Symbol.asyncIterator]?.() ?? events[Symbol.iterator]()
      let finished = false
      try {
        while (!finished) {
          active(call.signal)
          const event = await interruptible(iterator.next(), call.signal)
          active(call.signal)
          finished = event.done
          if (!finished) yield gemini ? gemini.project(event.value) : usageFor(call.route, event.value)
        }
      } finally {
        // A generator's return() can queue behind its own blocked next().
        if (!finished && iterator.return) await interruptible(iterator.return(), call.signal)
        active(call.signal)
      }
    } catch (error) { throw failure(error, options.signal) }
  }
  function observed(status, fallback) {
    switch (status) {
      case "completed": case "failed": case "cancelled": case "canceled": case "expired": return status
      case "queued": case "running": case "pending": case "in_progress": return "open"
      default: return fallback
    }
  }

  function track(route, id, receipt) {
    check(valid(id))
    const ticket = Object.freeze({ scope: jobScope, ...route, id })
    let pending = false
    // A bare job ID acknowledges submission. An unfamiliar explicit
    // status needs reconciliation before this handle can issue a write.
    let state = receipt && receipt.status === undefined ? "open" : observed(receipt?.status, "unknown")
    async function submit(action, options) {
      try { active(options?.signal) }
      catch (error) { throw failure(error, options?.signal) }
      check(!pending, "busy")
      check((action === "status" && (state === "open" || state === "unknown"))
        || (action === "cancel" && state === "open")
        || (action === "result" && state === "completed"), "job state")
      pending = true
      // A lost cancellation reply requires a fresh status before another write.
      if (action === "cancel" || action === "status") state = "unknown"
      try {
        const value = await run(route, action, id, options)
        if (action === "cancel") state = "cancelled"
        else if (action === "result") state = "completed"
        else {
          check(value?.id === undefined || value.id === id, "job identity")
          state = observed(value?.status, "unknown")
        }
        return value
      } finally { pending = false }
    }
    return Object.freeze({
      ticket, receipt,
      status: options => submit("status", options),
      result: options => submit("result", options),
      cancel: options => submit("cancel", options),
    })
  }

  async function startJob(target, input, options = {}) {
    try {
      check(valid(jobScope) && target.kind !== "chat")
      const call = await prepare(target, "start", input, options)
      check(valid(call.route.api))
      const receipt = await interruptible(call.start(), call.signal)
      active(call.signal)
      return track(call.route, receipt?.id, receipt)
    } catch (error) { throw failure(error, options.signal) }
  }

  async function resumeJob(target, ticket, options = {}) {
    try {
      active(options.signal)
      check(valid(jobScope))
      const { route } = bind(target)
      check(route.kind !== "chat" && valid(route.api) && typeof client[route.kind]?.start === "function")
      const id = ticket?.id
      check(valid(id) && ticket.scope === jobScope && Object.keys(route).every(key => ticket[key] === route[key]))
      await admit({ stage: "resume", route, id, scope: jobScope }, lifetime(options.signal))
      active(options.signal)
      return track(route, id)
    } catch (error) { throw failure(error, options.signal) }
  }

  let closing
  return {
    run, stream, compactionMethods, compact, startJob, resumeJob,
    close() {
      if (!closing) {
        closing = Promise.resolve().then(() => client.dispose()).catch(error => {
          report(error)
          throw new Failure("cleanup failed")
        })
        stop.abort()
      }
      return closing
    },
  }
}

// One host-selected key per trust domain. Replacement immediately
// revokes the old handle. Slow setup can never republish a stale handle.
export function connections() {
  const entries = new Map()
  const retiring = new Set()
  let closing

  function retire(entry) {
    if (!entry) return Promise.resolve()
    if (entry.done) return entry.done
    entry.done = Promise.resolve().then(async () => {
      await entry.ready
      try { await entry.client?.close() }
      finally { await entry.release?.() }
    }).catch(() => { throw new Failure("cleanup failed") })
    retiring.add(entry.done)
    const forget = () => retiring.delete(entry.done)
    entry.done.then(forget, forget)
    entry.stop.abort()
    return entry.done
  }

  async function replace(key, configure) {
    check(valid(key) && !closing && typeof configure === "function")
    const old = entries.get(key)
    const entry = { stop: new AbortController() }
    entries.set(key, entry)
    const selected = () => entries.get(key) === entry && !entry.stop.signal.aborted
    const prior = Promise.resolve().then(() => retire(old))
    entry.ready = prior.then(async () => {
      if (!selected()) return
      const options = await configure(entry.stop.signal)
      entry.release = options.release
      if (!selected()) return
      check(typeof options.current === "function")
      entry.client = connect({
        ...options,
        current: () => selected() && options.current() === true,
      })
    }).catch(error => {
      entry.error = error instanceof Failure ? error : new Failure("setup failed")
    })
    old?.stop.abort()
    await entry.ready
    if (entry.error) {
      if (selected()) entries.delete(key)
      await retire(entry)
      throw entry.error
    }
    check(selected() && entry.client, "revoked")
    return entry.client
  }

  return {
    replace,
    get(key) { return entries.get(key)?.client },
    remove(key) {
      const entry = entries.get(key)
      entries.delete(key)
      return retire(entry)
    },
    close() {
      if (!closing) {
        const active = [...entries.values()]
        entries.clear()
        const pending = [...retiring]
        closing = Promise.resolve().then(async () => {
          const results = await Promise.allSettled([...active.map(retire), ...pending])
          if (results.some(result => result.status === "rejected")) throw new Failure("cleanup failed")
        })
        for (const entry of active) entry.stop.abort()
      }
      return closing
    },
  }
}
