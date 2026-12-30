// Build an Effect router from the same endpoint objects as the published
// clients. Services and handlers come from the application. No listener,
// filesystem or implicit client credentials are installed by this module.
export function layer({
  api, Effect, HttpApiBuilder, HttpRouter, HttpServerResponse, mounts, middleware
}) {
  const selected = new Map()
  for (const mount of mounts) {
    const { method, path, handle } = mount
    if (typeof method !== "string" || typeof path !== "string" || typeof handle !== "function") {
      throw Error("Invalid OpenCode mount")
    }
    const key = method + " " + path
    if (selected.has(key)) throw Error("Duplicate OpenCode mount")
    selected.set(key, { method, path, handle })
  }
  const routes = []
  for (const group of Object.values(api.groups)) {
    for (const endpoint of Object.values(group.endpoints)) {
      const { method } = endpoint
      const path = endpoint.path.replace(/\/:([A-Za-z0-9_]+)/g, "/{$1}")
      const key = method + " " + path
      const mount = selected.get(key)
      if (!mount || mount.method !== method || mount.path !== path) {
        // Unmounted literals must still shadow dynamic patterns such as
        // GET /api/session/{sessionID} for GET /api/session/active.
        routes.push(Effect.succeed(HttpRouter.route(method, endpoint.path,
          HttpServerResponse.empty({ status: 404 }))))
        continue
      }
      selected.delete(key)
      const descriptor = Object.freeze({ method, path, group: group.identifier, id: endpoint.identifier })
      let build = HttpApiBuilder.endpoint(api, group.identifier, endpoint.identifier, mount.handle)
      for (const service of endpoint.middlewares) {
        const implementation = middleware?.(service, descriptor)
        if (typeof implementation !== "function") throw Error("Missing OpenCode middleware")
        build = Effect.provideService(build, service, implementation)
      }
      routes.push(Effect.map(build, handler => HttpRouter.route(method, endpoint.path, handler)))
    }
  }
  if (selected.size) throw Error("Unknown OpenCode mount")
  return HttpRouter.addAll(Effect.all(routes))
}

// Use as the fetch implementation of a generated client. A fresh host
// instance owns one scope. The host supplies any additional Effect layers.
export function serve({ origin, Layer, services, ...options }) {
  const url = new URL(origin)
  if (!["http:", "https:"].includes(url.protocol) || url.origin !== origin) {
    throw Error("Invalid OpenCode host origin")
  }
  const routes = layer(options)
  const app = options.HttpRouter.toWebHandler(Layer.provide(routes, services), { disableLogger: true })
  const lifetime = new AbortController()
  let shutdown
  return {
    async fetch(input, init) {
      try {
        const request = new Request(input, init)
        const target = new URL(request.url)
        if (target.origin !== origin || target.protocol !== url.protocol) throw Error()
        const signal = AbortSignal.any([request.signal, lifetime.signal])
        signal.throwIfAborted()
        const response = await app.handler(new Request(request, { signal }))
        if (signal.aborted) {
          await response.body?.cancel()
          throw Error()
        }
        return response
      } catch {
        throw Error("OpenCode host unavailable")
      }
    },
    close() {
      if (!shutdown) {
        shutdown = Promise.resolve().then(() => app.dispose())
        lifetime.abort()
      }
      return shutdown
    }
  }
}
