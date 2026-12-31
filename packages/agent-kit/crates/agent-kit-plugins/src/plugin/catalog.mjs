// Every transform receives a fresh view. Return data copies so a plugin
// cannot mutate a published view or edit a definition through a stale handle.
const clone = structuredClone
const valid = id => typeof id === "string" && id.trim().length > 0
const object = value => value !== null && typeof value === "object" && !Array.isArray(value)
const list = map => clone([...map.values()])

function add(map, id, value) {
  if (!valid(id) || map.has(id) || !object(value)) throw Error()
  map.set(id, clone(value))
}

function modify(map, id, edit, fallback) {
  const item = clone(map.get(id) ?? fallback)
  if (!item || !valid(id) || edit(item)?.then || item.id !== id) throw Error()
  map.set(id, clone(item))
}

function identified(records) {
  const map = new Map()
  for (const record of records) add(map, record.id, record)
  return map
}

function view(map) {
  return { list: () => list(map), get: id => clone(map.get(id)) }
}

function byName(pairs, domain) {
  const map = new Map()
  for (const [id, config] of pairs) add(map, id, config)
  const editor = {
    list: () => clone([...map.entries()]),
    get: id => clone(map.get(id)),
    remove(id) { map.delete(id) }
  }
  if (domain === "mcp") {
    editor.set = (id, config) => {
      if (!valid(id) || !object(config)) throw Error()
      map.set(id, clone(config))
    }
    editor.update = (id, edit) => {
      if (!map.has(id)) throw Error()
      const draft = editor.get(id)
      if (edit(draft)?.then) throw Error()
      editor.set(id, draft)
    }
  } else {
    editor.add = (id, config) => add(map, id, config)
  }
  return { editor, commit: editor.list }
}

function named(records, domain) {
  const map = identified(records)
  const editor = {
    ...view(map),
    update: (id, edit) => modify(map, id, edit, domain === "integration" ? { id, methods: [] } : undefined),
    remove(id) { map.delete(id) }
  }
  if (domain === "skill") {
    editor.add = skill => add(map, skill.id, skill)
  } else {
    const methods = id => map.get(id).methods
    editor.method = {
      list: id => clone(methods(id)),
      update({ integrationID, method }) {
        if (!valid(method.type) || !valid(method.id)) throw Error()
        const entries = methods(integrationID)
        const i = entries.findIndex(m => m.id === method.id && m.type === method.type)
        entries[i < 0 ? entries.length : i] = clone(method)
      },
      remove(id, method) {
        const entries = methods(id)
        const i = entries.findIndex(m => m.id === method.id && m.type === method.type)
        if (i >= 0) entries.splice(i, 1)
      }
    }
  }
  return { editor, commit: editor.list }
}

function inventory(records) {
  const providers = new Map()
  const models = new Map()
  const bindings = new Map()
  function definitions(provider, items) {
    if (!providers.has(provider)) throw Error()
    const values = identified(items)
    for (const model of values.values()) if (model.providerID !== provider) throw Error()
    models.set(provider, values)
  }
  function insert({ info, models, sourceConnection }) {
    add(providers, info.id, info)
    definitions(info.id, models)
    if (sourceConnection != null) bindings.set(info.id, clone(sourceConnection))
  }
  for (const record of records) insert(record)
  const get = id => providers.has(id) ? clone({
    provider: providers.get(id), models: models.get(id), sourceConnection: bindings.get(id)
  }) : undefined
  const reader = { get, list: () => [...providers.keys()].map(get) }
  const editor = {
    ...reader, add: insert,
    update: (id, edit) => modify(providers, id, edit),
    remove(id) { providers.delete(id); models.delete(id); bindings.delete(id) },
    models: {
      set: definitions,
      update(provider, id, edit) {
        modify(models.get(provider), id, edit)
        if (models.get(provider).get(id).providerID !== provider) throw Error()
      },
      remove(provider, id) { models.get(provider).delete(id) }
    }
  }
  return { editor, reader, commit: () => reader.list().map(record => ({
    info: record.provider,
    models: [...record.models.values()],
    sourceConnection: record.sourceConnection
  })) }
}

function sameBinding(a, b) {
  if (a == null) return true
  if (a.type !== b?.type) return false
  if (a.type === "credential") return valid(a.id) && a.id === b.id
  return a.type === "env" && valid(a.name) && a.name === b.name
}

function candidates(records, active, preferred) {
  const models = new Map()
  const source = inventory(records).reader
  for (const { provider, models: entries, sourceConnection } of source.list()) {
    const id = provider.id
    if (provider.activation === "disabled" || !Object.hasOwn(active, id)) continue
    if (!sameBinding(sourceConnection, active[id])) continue
    models.set(id, entries)
  }
  let selection = clone(preferred)
  const editor = {
    provider: source,
    default: {
      get: () => clone(selection),
      set(providerID, modelID) { selection = { providerID, modelID } }
    },
    list(id) {
      if (id !== undefined) return list(models.get(id) ?? new Map())
      return [...models.values()].flatMap(list)
    },
    get(provider, id) { return clone(models.get(provider)?.get(id)) },
    update(provider, id, edit) {
      const entries = models.get(provider)
      if (!entries) throw Error()
      modify(entries, id, edit, { providerID: provider, id, modelID: id, enabled: true })
      if (entries.get(id).providerID !== provider) throw Error()
    },
    remove(provider, id) { models.get(provider)?.delete(id) }
  }
  function commit() {
    const available = editor.list().filter(model => model.enabled !== false)
    const selected = available.find(m => m.providerID === selection?.providerID && m.id === selection?.modelID)
    return { available, preferred: selected && clone(selection), providers: [...models.keys()] }
  }
  return { editor, commit }
}

// Captured plugin state changes only when the caller reloads its domain.
// An earlier publication is a copy and cannot be changed by a later replay.
export function catalogs(base) {
  const transforms = new Map()
  const cache = new Map()
  const domain = {}
  function invalidate(name) {
    cache.delete(name)
    if (name === "provider") cache.delete("model")
  }
  function rebuild(name) {
    if (cache.has(name)) return cache.get(name)
    let state
    if (name === "provider") state = inventory(base.providers ?? [])
    else if (name === "model") state = candidates(rebuild("provider"), base.active ?? {}, base.preferred)
    else if (name === "mcp" || name === "reference") state = byName(base[name] ?? [], name)
    else state = named(base[name] ?? [], name)
    for (const transform of transforms.get(name)) {
      if (transform(state.editor)?.then) throw Error()
    }
    const value = state.commit()
    cache.set(name, value)
    return value
  }
  for (const name of ["provider", "model", "integration", "reference", "mcp", "skill"]) {
    const callbacks = new Set()
    transforms.set(name, callbacks)
    domain[name] = {
      async transform(edit) {
        if (typeof edit !== "function") throw Error()
        callbacks.add(edit)
        invalidate(name)
        return { async dispose() { callbacks.delete(edit); invalidate(name) } }
      },
      async reload() { invalidate(name) }
    }
  }
  function snapshot() {
    const model = rebuild("model")
    return {
      providers: rebuild("provider"),
      models: model.available, active: model.providers, preferred: model.preferred,
      integration: rebuild("integration"), mcp: rebuild("mcp"),
      reference: rebuild("reference"), skill: rebuild("skill")
    }
  }
  return { domain, snapshot, replace(value) { base = value; cache.clear(); return snapshot() } }
}

export function commands() {
  const transforms = new Set()
  let available
  let revision = 0
  function invalidate() {
    available = undefined
    revision++
  }
  function registry() {
    if (available) return available
    const entries = new Map()
    const editor = {
      add({ name, description, execute }) {
        if (!valid(name) || entries.has(name) || typeof execute !== "function") throw Error()
        entries.set(name, { name, description, execute })
      }
    }
    for (const edit of transforms) if (edit(editor)?.then) throw Error()
    available = entries
    return available
  }
  const domain = {
    async transform(edit) {
      if (typeof edit !== "function") throw Error()
      transforms.add(edit)
      invalidate()
      return { async dispose() { transforms.delete(edit); invalidate() } }
    },
    async reload() { invalidate() }
  }
  function list() {
    return [...registry().values()].map(({ name, description }) => ({ name, description }))
  }
  async function execute({ name, input, revision: approved }) {
    if (approved !== revision) throw Error()
    const entry = registry().get(name)
    if (!entry) throw Error()
    await entry.execute(input)
    return {}
  }
  return { domain, list, execute, review: () => ({ entries: list(), revision }) }
}

function method(target, segments, operation, request) {
  const name = segments.pop()
  for (const key of segments) {
    if (!Object.hasOwn(target, key)) target[key] = Object.create(null)
    target = target[key]
    if (!object(target)) throw Error()
  }
  if (Object.hasOwn(target, name)) throw Error()
  target[name] = async (...args) => {
    const options = args.at(1)
    if (operation !== "storage.set" && options?.signal) {
      options.signal.throwIfAborted()
      args[1] = { ...options, signal: undefined }
    }
    const result = await request({ service: operation, args })
    if (!result || result.denied) throw Error("Host refused plugin action")
    return result.value
  }
}

// Never infer access from a name. These functions only send proposals back to
// the application that selected the plugin and location for this process.
export function services(ctx, request, allowed) {
  for (const operation of allowed) {
    const segments = operation.split(".")
    if (segments.length < 2 || segments.some(s =>
        !/^[A-Za-z][A-Za-z0-9_]*$/.test(s) || ["constructor", "prototype", "then"].includes(s))) throw Error()
    method(ctx, segments, operation, request)
  }
}
