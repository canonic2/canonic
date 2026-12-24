// Use a single host-selected Effect 4 runtime. All registrations and
// forks live until the host explicitly closes this plugin's scope.
import { pathToFileURL } from "node:url"

export async function loadEffect(entry, plugin, context) {
  if (typeof plugin.effect !== "function") throw Error()
  const { Effect, Exit, Scope, Schema, Stream } = await import(pathToFileURL(entry).href)
  const scope = await Effect.runPromise(Scope.make())
  let closed = false
  const run = (value, signal) => {
    if (closed || !Effect.isEffect(value)) throw Error()
    return Effect.runPromise(Scope.provide(value, scope), { signal })
  }
  const operation = thunk => Effect.tryPromise({ try: thunk, catch: () => Error("Host action failed") })
  const scoped = (install, expose) => Effect.gen(function* () {
    const item = yield* operation(install)
    let released = false
    const dispose = operation(async () => {
      if (released) return
      released = true
      await item.dispose()
    })
    yield* Effect.addFinalizer(() => dispose)
    return { dispose, ...expose?.(item) }
  })
  const callback = fn => (...args) => run(fn(...args))

  function tool(definition) {
    const { input, output, execute } = definition
    const inputCodec = Schema.isSchema(input) ? Schema.toCodecJson(input) : undefined
    const outputCodec = Schema.isSchema(output) ? Schema.toCodecJson(output) : undefined
    const document = inputCodec && Schema.toJsonSchemaDocument(input)
    const schema = document ? { ...document.schema, $defs: document.definitions } : input
    return {
      ...definition, input: schema,
      async execute(raw, api) {
        const data = inputCodec ? await run(Schema.decodeUnknownEffect(inputCodec)(raw)) : raw
        const result = await run(execute(data, {
          ...api,
          progress: value => operation(() => api.progress(value))
        }), api.signal)
        if (!outputCodec) return result
        return { ...result, output: await run(Schema.encodeUnknownEffect(outputCodec)(result.output)) }
      }
    }
  }

  // Editors are synchronous. Convert only callbacks which run later.
  function editor(name, edit) {
    if (["vcs", "websearch", "worktree"].includes(name)) {
      return api => edit({
        ...api,
        add(value) {
          const bound = { ...value }
          for (const [key, fn] of Object.entries(value)) {
            if (typeof fn === "function") {
              bound[key] = (input, context) => run(fn.call(value, input), context.signal)
            }
          }
          api.add(bound)
        }
      })
    }
    if (name !== "tool" && name !== "command") return edit
    return api => edit({
      ...api,
      add: value => api.add(name === "tool"
        ? tool(value)
        : { ...value, execute: callback(value.execute) })
    })
  }

  function domain(api, name) {
    const result = Object.create(null)
    for (const [key, value] of Object.entries(api)) {
      if (typeof value === "function") {
        result[key] = (...args) => operation(() => value(...args))
      } else if (value && typeof value === "object") {
        result[key] = domain(value, name + "." + key)
      }
    }
    if (api.hook) result.hook = (key, fn) => scoped(() => api.hook(key, callback(fn)))
    if (api.transform) result.transform = edit => scoped(() => api.transform(editor(name, edit)))
    return result
  }

  const rpc = effectRpc({ Effect, Schema, Stream }, context.rpc, scoped, run, operation)

  async function close(exit) {
    if (closed) return
    closed = true
    await Effect.runPromise(Scope.close(scope, exit))
  }
  try {
    const ctx = Object.create(null)
    for (const [name, api] of Object.entries(context)) {
      if (name === "rpc") ctx.rpc = rpc
      else if (name === "event" && api.subscribe) {
        ctx.event = domain(api, name)
        ctx.event.subscribe = options => Stream.fromAsyncIterable(
          api.subscribe(options), () => Error("Plugin event stream failed")
        )
      } else if (["app", "options", "location"].includes(name)) ctx[name] = api
      else ctx[name] = domain(api, name)
    }
    await run(plugin.effect(ctx))
    return () => close(Exit.succeed(undefined))
  } catch (error) {
    await close(Exit.fail(error))
    throw error
  }
}

// Effect schemas distinguish the wire and decoded types. Keep the shared
// registry on wire values so other callers need no Effect runtime.
function effectRpc({ Effect, Schema, Stream }, connect, scoped, run, operation) {
  function convert(schema, direction) {
    if (!Schema.isSchema(schema)) return value => Effect.succeed(value)
    const codec = Schema.toCodecJson(schema)
    return direction === "encode"
      ? Schema.encodeUnknownEffect(codec)
      : Schema.decodeUnknownEffect(codec)
  }

  function standard(schema, direction) {
    if (!Schema.isSchema(schema)) return schema
    const apply = convert(schema, direction)
    return { "~standard": { async validate(raw) {
      return { value: await run(apply(raw)) }
    } } }
  }

  function map(record, fn) {
    if (!record || typeof record !== "object" || Array.isArray(record)) throw Error()
    return Object.fromEntries(Object.entries(record).map(([name, value]) => [name, fn(value)]))
  }

  function install(definition, handlers) {
    return connect.register({
      id: definition.id,
      methods: map(definition.methods, method => ({
        input: standard(method.input, "decode"),
        output: standard(method.output, "encode"),
        errors: method.errors === undefined ? {} : map(method.errors, s => standard(s, "encode"))
      })),
      events: map(definition.events, event => ({ schema: standard(event.schema, "encode") }))
    }, map(handlers, fn => {
      if (typeof fn !== "function") throw Error()
      return (input, context) => run(fn(input, context), context.signal)
    }))
  }

  const failure = type => ({ type, message: "RPC failed" })
  function method(call, contract) {
    const encode = convert(contract.input, "encode")
    const decode = convert(contract.output, "decode")
    const errors = map(contract.errors === undefined ? {} : contract.errors, s => convert(s, "decode"))
    return input => Effect.gen(function* () {
      const argument = yield* encode(input).pipe(Effect.mapError(() => failure("rpc.invalid_input")))
      const output = yield* Effect.tryPromise({
        try: signal => call(argument, { signal }),
        catch: error => error
      }).pipe(Effect.catch(error => {
        if (error?._tag === "RpcError" && Object.hasOwn(errors, error.type)) {
          return errors[error.type](error.data).pipe(
            Effect.mapError(() => failure("rpc.invalid_output")),
            Effect.flatMap(data => Effect.fail({ type: error.type, message: error.message, data }))
          )
        }
        return Effect.fail(failure(error?.type?.startsWith("rpc.") ? error.type : "rpc.internal"))
      }))
      return yield* decode(output).pipe(Effect.mapError(() => failure("rpc.invalid_output")))
    })
  }

  function rpc(definition) {
    const client = connect(definition)
    const methods = Object.create(null)
    for (const [name, contract] of Object.entries(definition.methods)) {
      methods[name] = method(client[name], contract)
    }
    const decoders = map(definition.events, event => convert(event.schema, "decode"))
    const decodeEvent = name => event => decoders[name](event.data).pipe(
      Effect.mapError(() => failure("rpc.invalid_output")),
      Effect.map(data => ({ ...event, data }))
    )
    methods.events = {
      subscribe: name => Stream.fromAsyncIterable({
        [Symbol.asyncIterator]: () => client.events.subscribe(name)
      }, () => failure("rpc.internal")).pipe(Stream.mapEffect(decodeEvent(name))),
      on: (name, fn) => scoped(async () => {
        const stop = client.events.on(name, event => run(decodeEvent(name)(event).pipe(Effect.flatMap(fn))))
        return { dispose: async () => stop() }
      })
    }
    return methods
  }

  rpc.register = (definition, handlers) => scoped(
    () => install(definition, handlers),
    registration => ({ events: {
      emit: (name, value) => operation(() => registration.events.emit(name, value))
    } })
  )
  return rpc
}
