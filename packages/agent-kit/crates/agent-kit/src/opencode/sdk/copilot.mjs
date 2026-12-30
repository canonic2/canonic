// The host owns transport, credentials, catalog overlays and publication.
// Use one instance per account, base URL and location. Pass the published
// CopilotModels and Effect modules from the application's installation.
function requireCurrent(condition) {
  if (!condition) throw new Error("Copilot catalog unavailable")
}

export function copilot({ CopilotModels, Effect, http, baseURL, headers, authorize, current, diagnose }) {
  let root
  try { root = typeof baseURL === "string" && new URL(baseURL) } catch { /* Private URL. */ }
  requireCurrent(root && ["http:", "https:"].includes(root.protocol) && !root.username && !root.password &&
    !/[?#]/.test(root.href) && typeof current === "function" && typeof authorize === "function" &&
    typeof headers === "function" && typeof http?.execute === "function")
  const base = root.href.replace(/\/$/, "")
  const closed = new AbortController()
  let active
  function live() {
    let allowed = false
    try { allowed = !closed.signal.aborted && current() === true } catch { /* Private account state. */ }
    requireCurrent(allowed && !closed.signal.aborted)
  }

  // Publish a pending Auto entry only if the application chooses to.
  function pending(tiers) {
    live()
    try {
      return CopilotModels.pendingAuto(base, tiers)
    } catch {
      throw new Error("Copilot catalog unavailable")
    }
  }

  async function refresh({ existing = [], tiers, signal } = {}) {
    live()
    const request = new AbortController()
    const stop = AbortSignal.any([closed.signal, request.signal, ...(signal ? [signal] : [])])
    requireCurrent(!stop.aborted)
    const previous = active
    active = request
    previous?.abort()
    const check = () => {
      live()
      requireCurrent(active === request && !stop.aborted)
    }
    async function wait(pending) {
      let cancel
      const stopped = new Promise((_, reject) => {
        cancel = () => reject(new Error("Copilot catalog cancelled"))
        if (stop.aborted) cancel()
        else stop.addEventListener("abort", cancel, { once: true })
      })
      try {
        return await Promise.race([pending, stopped])
      } finally {
        stop.removeEventListener("abort", cancel)
      }
    }
    async function read(path, load) {
      check()
      const target = Object.freeze({ url: base + path, method: "GET" })
      requireCurrent(await wait(authorize(target, stop)) === true)
      check()
      const auth = await wait(headers(target, stop))
      check()
      const value = await wait(Effect.runPromise(load(http, base, auth), { signal: stop }))
      check()
      return value
    }
    try {
      check()
      const known = structuredClone(existing)
      requireCurrent(tiers === undefined || Array.isArray(tiers))
      const chosen = tiers?.slice()
      const models = await read("/models", CopilotModels.load)
      const levels = chosen ?? await read("/meta", CopilotModels.loadTiers)
      check()
      requireCurrent(levels.every(id => typeof id === "string" && id.trim()) &&
        new Set(levels).size === levels.length)
      const inventory = CopilotModels.derive(base, models, known)
      const auto = CopilotModels.autoModel(base, models, levels)
      check()
      // Keep the Auto choice separate. A server may also return an ID
      // named auto. Model settings and inherited headers remain private.
      return { models: inventory, auto, tiers: levels }
    } catch (error) {
      try { diagnose?.(error) } catch { /* Only a private diagnostics sink sees upstream errors. */ }
      throw new Error("Copilot catalog unavailable")
    } finally {
      if (active === request) active = undefined
    }
  }

  return { pending, refresh, close() { closed.abort() } }
}
