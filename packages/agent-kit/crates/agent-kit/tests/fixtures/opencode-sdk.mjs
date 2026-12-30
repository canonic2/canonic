import { writeFile } from "node:fs/promises"

export default { id: "reviewed" }

function host(config) {
  const listeners = new Set()
  const plugins = (config.plugins ?? []).map(p => p.id)
  let cancelled = 0
  let pending
  let controller
  const session = {
    async instance(input) {
      const key = config.instances.key(input)
      const { plugins } = await config.instances.configure(key)
      for (const plugin of plugins) await plugin.setup()
      return plugins.map(plugin => plugin.id)
    },
    async enqueue({ id }) {
      controller = new AbortController()
      pending = config.fetch("https://model.invalid/" + id, {
        method: "POST", body: id, signal: controller.signal,
      }).then(r => r.text()).catch(() => "interrupted")
      return "queued"
    },
    async collect() { return pending },
    async interrupt() { controller.abort() },
    async settings() {
      const reply = await config.fetch("https://unexpected.invalid/")
      return { plugins, path: config.database?.path, enabled: config.flag, status: reply.status }
    },
    async transport({ id }, { signal, headers }) {
      const request = new Request(config.baseUrl + "/api/session/" + id, {
        headers: { ...config.headers, ...headers }, signal
      })
      return (await config.fetch(request)).json()
    },
    async create(input, { signal, headers }) {
      if (this !== session || !signal) throw new Error("bad receiver")
      return { input, plugins, headers, base: config.baseUrl, auth: config.headers?.authorization, cancelled }
    },
    async prompt(input) {
      for (const receive of listeners) receive(input)
      listeners.clear()
    },
    async reject() { throw new Error("private credential") },
    async wait(input, { signal }) {
      await new Promise(resolve => signal.addEventListener("abort", () => { cancelled++; resolve() }))
    },
    async read({ bytes }) { return bytes.subarray(1) },
    async *items() { yield false; yield null; yield 0 }
  }
  return {
    session,
    vcs: {
      async init({location, provider}) {
        if (provider !== "git" || location.directory !== "/p") throw new Error()
      }
    },
    debug: {
      location: {
        async evict() { throw new Error("uncertain write") }
      }
    },
    file: {
      async list({ location, path }) {
        return { location: path === "wrong" ? { directory: "/other" } : location, data: path ?? null }
      }
    },
    plugin: Object.assign(async plugin => { plugins.push(plugin.id) }, {
      async list({ location }) { return { location, data: plugins } },
      async check() {},
      async update() {},
      async gui() {},
      async internal() { throw new Error("not an operation") }
    }),
    event: {
      async *subscribe({ types, signal }) {
        yield { type: "server.connected", types }
        const record = await new Promise(resolve => {
          listeners.add(resolve)
          signal.addEventListener("abort", () => { listeners.delete(resolve); resolve() })
        })
        if (record) yield record
      }
    },
    rpc(contract) {
      return {
        async search(input, { location }) { return { id: contract.id, input, location } },
        events: { async *subscribe(name) { yield { name } } }
      }
    },
    async close() {
      if (listeners.size) throw new Error("active stream")
      if (pending) await pending
      await writeFile("closed", String(cancelled))
    }
  }
}

export const OpenCode = { create: host, make: host }
