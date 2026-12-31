// Create an isolated catalog for one execution. Never expose the host
// dispatcher to the realm. Rust independently admits every request.
((configuration, filePath) => {
  "use strict"
  const parse = JSON.parse
  const stringify = JSON.stringify
  const { names, body, fetch: canFetch, files, agents, limit, bindings } = parse(configuration)
  let queue = []
  let waiters = []
  let calls = 0
  let outcome
  const request = (name, args) => new Promise((resolve, reject) => {
    if (++calls > limit) {
      reject(new Error("call limit"))
      return
    }
    // Capture argument values at call time, before any sibling can mutate them.
    const input = parse(stringify(args))
    queue.push({ name, input })
    waiters.push({ resolve, reject })
  })
  const scope = Object.create(null)
  const logs = []
  if (bindings) {
    scope.tools = Object.create(null)
    scope.sessionID = bindings.sessionID
    if (bindings.inputs) scope.inputs = bindings.inputs
    scope.console = {
      log(...args) {
        logs.push(args.map(value => typeof value === "string" ? value : stringify(value) ?? String(value)).join(" "))
      }
    }
  }
  for (const name of names) {
    const path = name.split(".")
    const key = path.pop()
    let parent = bindings ? scope.tools : scope
    for (const part of path) parent = (parent[part] ??= Object.create(null))
    parent[key] = (args = {}) => request(name, args)
  }

  if (agents) {
    const call = (op, child, prompt, options = {}) =>
      request("@agent", { op, child, prompt, options })
    scope.agent = (prompt, options) => call("agent", undefined, prompt, options)
    scope.llm = (prompt, options) => call("llm", undefined, prompt, options)
    scope.agent.start = async (options) => {
      const id = await call("start", undefined, undefined, options)
      return {
        id,
        ask: (prompt, options) => call("ask", id, prompt, options),
        jobs: () => call("jobs", id),
        stop: async () => { await call("stop", id) },
        close: async () => { await call("close", id) }
      }
    }
  }

  function decode(hex) {
    const output = new Uint8Array(hex.length / 2)
    for (let i = 0; i < output.length; i++) output[i] = parseInt(hex.slice(2 * i, 2 * i + 2), 16)
    return output
  }
  const handles = new WeakMap()
  const downloads = new WeakMap()
  const transfers = new WeakMap()
  if (files) {
    // Keep these bindings outside the function parameters so a script
    // can still use a local declaration or a tool with the same name.
    if (!globalThis.URL) {
      globalThis.URL = class URL {
        constructor(href) {
          this.href = String(href)
          if (!/^[a-z][a-z0-9+.-]*:/i.test(this.href)) throw new TypeError("invalid URL")
        }
        toString() { return this.href }
      }
    }
    function bound(value) {
      if (value === undefined) return undefined
      if (typeof value !== "number") throw new TypeError("expected byte offset")
      return Math.max(Number.MIN_SAFE_INTEGER, Math.min(Number.MAX_SAFE_INTEGER, Math.trunc(value) || 0))
    }
    function literal(value) {
      if (typeof value === "string") return { text: value }
      if (value instanceof ArrayBuffer) value = new Uint8Array(value)
      if (value instanceof Uint8Array) return { bytes: Array.from(value) }
    }
    function reference(path, slices) {
      const handle = { path, slices }
      const send = (op, data) => request("@file", { op, handle, data })
      async function change(op, value) {
        if (slices.length) throw new TypeError("read-only slice")
        if (op === "delete") {
          await send(op)
          return
        }
        const source = handles.get(value)
        if (source) return send(op, { file: source })
        const take = transfers.get(value)
        if (take) return send(op, { response: take() })
        let input = literal(value)
        if (!input) {
          for (const method of ["bytes", "arrayBuffer", "text"]) {
            if (typeof value?.[method] !== "function") continue
            input = literal(await value[method]())
            break
          }
        }
        if (!input) throw new TypeError("unsupported file source")
        return send(op, input)
      }
      const ref = {
        path,
        text: () => send("text"),
        json: async () => parse(await send("text")),
        bytes: async () => decode(await send("bytes")),
        exists: () => send("exists"),
        stat: () => send("stat"),
        slice: (start, end) => reference(path, [...slices, { start: bound(start), end: bound(end) }]),
        write: value => change("write", value),
        append: value => change("append", value),
        delete: () => change("delete")
      }
      handles.set(ref, handle)
      return ref
    }
    globalThis.file = input => {
      const path = input instanceof URL || (typeof input === "string" && input.startsWith("file:"))
        ? filePath(String(input)) : input
      if (typeof path !== "string" || !path || path.includes("\0")) throw new TypeError("invalid file path")
      return reference(path, [])
    }
  }

  // Each reader is tied to this realm and an already authorized HTTP
  // response. The opaque token never forms part of the response JSON.
  function stream(token, state) {
    const read = mode => request("@file", { response: token, mode })
    const cancel = async () => {
      if (!state.done) {
        state.used = state.done = true
        await read("cancel")
      }
    }
    return {
      get locked() { return state.owner !== undefined },
      async cancel() {
        if (this.locked) throw new TypeError("body locked")
        await cancel()
      },
      getReader() {
        if (this.locked) throw new TypeError("body locked")
        const owner = state.owner = {}
        const check = () => {
          if (owner !== state.owner) throw new TypeError("reader released")
        }
        return {
          releaseLock() {
            if (owner === state.owner) state.owner = undefined
          },
          async cancel() {
            check()
            await cancel()
          },
          async read() {
            check()
            if (state.done) return { done: true }
            state.used = true
            const hex = await read("next")
            if (hex !== null) return { done: false, value: decode(hex) }
            state.done = true
            return { done: true }
          }
        }
      }
    }
  }

  if (canFetch) {
    scope.fetch = async (url, init = {}) => {
      const source = handles.get(init.body)
      let response
      if (source) {
        const { body, ...options } = init
        if (init.signal != null) throw new TypeError("unexpected signal")
        response = await request("@file", { url: String(url), init: options, handle: source })
      } else {
        response = await request("fetch", { url: String(url), init })
      }
      const token = downloads.get(response)
      const state = { used: false, done: false }
      function take() {
        if (state.used || state.owner) throw new TypeError("body unavailable")
        state.done = state.used = true
        return token
      }
      async function text() {
        take()
        return token === undefined ? response.body : request("@file", { response: token, mode: "text" })
      }
      const result = {
        get bodyUsed() { return state.used },
        url: response.url,
        redirected: response.redirected === true,
        status: response.status,
        ok: response.status >= 200 && response.status < 300,
        headers: { get(name) { return response.headers?.[String(name).toLowerCase()] ?? null } },
        text,
        async json() { return parse(await text()) }
      }
      if (token !== undefined) {
        result.body = stream(token, state)
        result.bytes = async () => decode(await request("@file", { response: take(), mode: "bytes" }))
        result.arrayBuffer = async () => (await result.bytes()).buffer
        transfers.set(result, take)
      }
      return result
    }
  }

  const AsyncFunction = (async () => {}).constructor
  const run = new AsyncFunction(...Object.keys(scope), '"use strict";\n' + body)
  run(...Object.values(scope)).then(
    value => {
      try { outcome = stringify({ result: value === undefined ? null : value, logs }) }
      catch { outcome = '{"failed":true}' }
    },
    () => { outcome = '{"failed":true}' }
  )

  return (input) => {
    if (input !== "") {
      const replies = parse(input)
      const pending = waiters
      waiters = []
      for (let i = 0; i < replies.length; i++) {
        if (replies[i].stream !== undefined) downloads.set(replies[i].value, replies[i].stream)
        if (replies[i].ok) pending[i].resolve(replies[i].value)
        else pending[i].reject(new Error("tool request refused"))
      }
      return ""
    }
    if (outcome !== undefined) {
      if (queue.length) return '{"failed":true}'
      return outcome
    }
    const batch = stringify({ calls: queue })
    queue = []
    return batch
  }
})
