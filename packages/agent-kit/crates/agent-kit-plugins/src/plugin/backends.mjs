// Keep executable provider objects private. The host reviews metadata and
// binds each operation to an exact registration before dispatch.
const methods = {
  worktree: ["create", "list", "remove"],
  vcs: ["info", "branches", "status", "diff"],
  websearch: ["execute"]
}

export function backends() {
  const domain = Object.create(null)
  const edits = new Map()
  const cache = new Map()
  let revision = 0

  function invalidate(name) {
    if (!Number.isSafeInteger(++revision)) throw Error()
    cache.delete(name)
  }

  for (const name of Object.keys(methods)) {
    const list = new Set()
    edits.set(name, list)
    domain[name] = {
      async transform(fn) {
        if (typeof fn !== "function") throw Error()
        const registration = { fn }
        list.add(registration)
        invalidate(name)
        return { async dispose() {
          if (list.delete(registration)) invalidate(name)
        } }
      },
      async reload() { invalidate(name) }
    }
  }

  function resolve(name) {
    if (cache.has(name)) return cache.get(name)
    const start = revision
    const definitions = new Map()
    let selected
    let active = true
    const editor = {
      add(value) {
        if (!active || typeof value?.id !== "string" || !value.id.trim()) throw Error()
        const actions = [...methods[name]]
        if (name === "vcs" && value.init !== undefined) actions.push("init")
        if (actions.some(action => typeof value[action] !== "function")) throw Error()
        const exposed = { id: value.id, actions }
        if (name === "worktree") selected = value.id
        else {
          if (typeof value.name !== "string" || !value.name.trim()) throw Error()
          exposed.name = value.name
        }
        const handlers = new Map(actions.map(action => [action, value[action].bind(value)]))
        definitions.set(value.id, { exposed, handlers })
      }
    }
    if (name !== "worktree") editor.default = {
      get: () => selected,
      set(id) {
        if (!active) throw Error()
        if (!(id === false && name === "websearch") &&
            !(typeof id === "string" && id.trim())) throw Error()
        selected = id
      }
    }
    try {
      for (const registration of edits.get(name)) {
        if (registration.fn(editor)?.then || revision !== start) throw Error()
      }
    } finally { active = false }
    const result = {
      definitions,
      list: { entries: [...definitions.values()].map(item => item.exposed), selected }
    }
    cache.set(name, result)
    return result
  }

  function inspect() {
    const start = revision
    const items = Object.fromEntries(Object.keys(methods).map(name => [name, resolve(name).list]))
    if (revision !== start) throw Error()
    return { revision, items }
  }

  async function dispatch({ name, id, action, input, reviewed }, signal) {
    if (reviewed !== revision || !cache.has(name)) return { status: "stale" }
    const run = cache.get(name).definitions.get(id)?.handlers.get(action)
    if (!run || typeof run !== "function") return { status: "missing" }
    try {
      signal.throwIfAborted()
      const value = await run(input, { signal })
      if (value === undefined && action !== "remove" && action !== "init") throw Error()
      return { status: "returned", value: value ?? null }
    } catch (error) {
      if (name === "worktree" && action === "remove" && error?.forceRequired === true && input.force === false) {
        return { status: "forceRequired" }
      }
      return { status: "failed" }
    }
  }
  return { domain, inspect, dispatch }
}
