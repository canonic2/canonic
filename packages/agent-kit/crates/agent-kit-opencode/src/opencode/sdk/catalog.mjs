// The application controls I/O, storage, timing and decoding dependencies.
// Keep a separate catalog per approved source and runtime revision.
export class Failure extends Error {
  constructor(reason) {
    super("Model catalog " + reason)
    this.reason = reason
  }
}

function check(ok, reason) {
  if (!ok) throw new Failure(reason)
}

const valid = value => typeof value === "string" && value.trim().length > 0
const timestamp = value => Number.isSafeInteger(value) && value >= 0
const tag = value => value === undefined ||
  (valid(value) && value.length <= 4096 && !/[\x00-\x1f\x7f]/.test(value))

function matches(when, day) {
  return !when ||
    ((when.lt === undefined || day < when.lt) && (when.lte === undefined || day <= when.lte) &&
    (when.gt === undefined || day > when.gt) && (when.gte === undefined || day >= when.gte))
}

// Reprice a private copy of the selected view. The decoder supplies the
// actual rates, promotion metadata and fallback order for each model.
function select(codec, compiled, day, speeds, promotions) {
  check(typeof day === "string" && /^\d{4}-\d\d-\d\d$/.test(day) &&
    Number.isFinite(Date.parse(day)) && new Date(day).toISOString().startsWith(day), "date")
  const selected = structuredClone(codec.view(compiled.snapshots, speeds, promotions))
  const index = new Map(selected.map(row => [row.info.id,
    new Map(row.models.map(model => [model.id, model]))]))
  for (const row of compiled.dateCosts) {
    const model = index.get(row.providerID)?.get(row.modelID)
    if (!model) continue
    const choice = row.cases.find(item => matches(item.date, day))
    if (!choice) continue
    model.cost = structuredClone(choice.cost)
    const features = { ...model.experimental }
    if (promotions && choice.promotion) features.promotion = structuredClone(choice.promotion)
    else delete features.promotion
    if (Object.keys(features).length) model.experimental = features
    else delete model.experimental
  }
  return selected
}

export async function open({ ModelsDev, run, scope, revision, current, maxBytes, checkpoint, signal }) {
  check(valid(scope) && valid(revision) && Number.isSafeInteger(maxBytes) && maxBytes > 0 &&
    typeof current === "function" && typeof run === "function" &&
    typeof ModelsDev?.decodeSnapshotForCompile === "function" &&
    typeof ModelsDev.view === "function", "configuration")
  let cache, active
  const controller = new AbortController()
  const lifetime = signal ? AbortSignal.any([signal, controller.signal]) : controller.signal

  function live(cancel = lifetime) {
    if (lifetime.aborted || current() !== true) {
      cache = undefined
      controller.abort()
      throw new Failure("closed")
    }
    check(!cancel.aborted, "cancelled")
  }

  async function decode(text, cancel) {
    check(valid(text) && text.length <= maxBytes && new TextEncoder().encode(text).length <= maxBytes, "size")
    let compiled
    try {
      compiled = await run(ModelsDev.decodeSnapshotForCompile(text), { signal: cancel })
    } catch {
      live(cancel)
      throw new Failure("decode")
    }
    live(cancel)
    check(compiled?.snapshots?.length > 0 && Array.isArray(compiled.dateCosts), "empty")
    return compiled
  }

  live()
  if (checkpoint !== undefined) {
    check(checkpoint?.scope === scope && checkpoint.revision === revision &&
      timestamp(checkpoint.updated) && tag(checkpoint.etag), "checkpoint")
    const { text, updated, etag } = checkpoint
    cache = { text, updated, etag, compiled: await decode(text, lifetime) }
  }

  return Object.freeze({
    async refresh({ now, interval, request, force = false, signal }) {
      const cancel = signal ? AbortSignal.any([signal, lifetime]) : lifetime
      live(cancel)
      check(!active, "busy")
      check(timestamp(now) && timestamp(interval) && typeof request === "function", "configuration")
      if (!force && cache && now >= cache.updated && now - cache.updated < interval) return "fresh"
      active = true
      try {
        const etag = force ? undefined : cache?.etag
        let response
        try {
          response = await request({ scope, revision, etag, signal: cancel })
        } catch {
          live(cancel)
          throw new Failure("transport")
        }
        live(cancel)
        check(tag(response?.etag), "response")
        if (response?.status === 304 && etag !== undefined) {
          cache = { ...cache, updated: now, etag: response.etag ?? etag }
          return "unchanged"
        }
        check(response?.status === 200, "response")
        const { text, etag: next } = response
        if (!force && cache && text === cache.text) {
          cache = { ...cache, updated: now, etag: next }
          return "unchanged"
        }
        const compiled = await decode(text, cancel)
        live(cancel)
        cache = { updated: now, text, etag: next, compiled }
        return "refreshed"
      } finally {
        active = false
      }
    },
    view(day, { speeds = false, promotions = false } = {}) {
      live()
      check(cache, "empty")
      return select(ModelsDev, cache.compiled, day, speeds, promotions)
    },
    checkpoint() {
      live()
      check(cache, "empty")
      const { text, updated, etag } = cache
      return { scope, revision, text, updated, etag }
    },
    close() {
      controller.abort()
      cache = undefined
    },
  })
}
