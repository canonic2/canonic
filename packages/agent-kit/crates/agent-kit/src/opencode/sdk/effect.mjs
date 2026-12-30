// Use schemas from the host's own installation. The wire format contains
// milliseconds and plain records where Effect needs typed objects.
function input(sdk, name, value) {
  const { Schema, Mcp, Session, SessionMessage } = sdk
  if (!Schema) return value
  const decode = (schema, field) => Schema.decodeUnknownSync(schema, { onExcessProperty: "error" })(field)
  if (name === "session.view" || name === "sessions.view") {
    return { ...value, idle: decode(Schema.DateTimeUtcFromMillis, value.idle) }
  }
  if (name === "experimental.mcp.add" && Mcp) {
    return { ...value, config: decode(Mcp.ServerConfig, value.config) }
  }
  if (name === "experimental.session.import" && Session && SessionMessage) {
    return {
      ...value, info: decode(Session.Info, value.info),
      messages: decode(Schema.Array(SessionMessage.Info), value.messages)
    }
  }
  return value
}

// All imports come from one reviewed SDK installation. Each host owns its
// scope, including plugin registrations. Each call owns its interruption.
export async function scoped(sdk, embedded, options) {
  const { Effect, Exit, FetchHttpClient, OpenCode, Scope, Stream } = sdk
  if (!Effect || !Exit || !Scope || !Stream || !embedded && !FetchHttpClient?.Fetch) throw new Error()
  const scope = await Effect.runPromise(Scope.make())
  const close = () => Effect.runPromise(Scope.close(scope, Exit.void))

  function run(task, signal, headers) {
    if (!embedded) {
      const send = options.fetch ?? globalThis.fetch
      const fetch = (input, init) => {
        const combined = new Headers(options.headers)
        for (const [name, value] of new Headers(init?.headers ?? input.headers)) combined.set(name, value)
        for (const [name, value] of new Headers(headers)) combined.set(name, value)
        return send(input, { ...init, headers: combined })
      }
      task = task.pipe(
        Effect.provide(FetchHttpClient.layer),
        Effect.provideService(FetchHttpClient.Fetch, fetch)
      )
    }
    return Effect.runPromise(Scope.provide(task, scope), { signal })
  }

  try {
    const client = await run(embedded
      ? OpenCode.create(options)
      : OpenCode.make({ baseUrl: options.baseUrl }))
    if (!client) throw new Error()
    const binary = !embedded && sdk.BinaryClient ? await sdk.BinaryClient.make(options) : undefined
    return {
      client, close, binary,
      input: (name, value) => input(sdk, name, value),
      plugin: definition => run(client.plugin(definition)),
      promisePlugin: typeof sdk.fromPromise === "function"
        ? definition => run(client.plugin(sdk.fromPromise(definition)))
        : undefined,
      evaluate(value, signal, headers) {
        if (Stream.isStream(value)) {
          return reader(Effect, Stream, value, task => run(task, signal, headers))
        }
        if (!Effect.isEffect(value)) throw new Error()
        return run(value, signal, headers)
      }
    }
  } catch (error) {
    await close()
    throw error
  }
}

// Start on the first pull. Hold at most one unconsumed value, resuming the
// producer on the next pull. Cancelling interrupts an idle read too.
function reader(Effect, Stream, stream, run) {
  return {
    [Symbol.asyncIterator]() {
      let running, resume
      let pending = Promise.withResolvers()
      return {
        async next() {
          if (!running) {
            const drain = Stream.runForEach(stream, value => Effect.promise(() =>
              new Promise(ack => {
                resume = ack
                pending.resolve({ value, done: false })
              })
            ))
            running = run(drain).then(
              () => pending.resolve({ done: true }),
              error => pending.resolve({ failed: true, error })
            )
          } else {
            pending = Promise.withResolvers()
            resume()
          }
          const item = await pending.promise
          if (item.failed) throw item.error
          return item
        },
        async return() {
          // The bridge aborts the ticket before waiting for finalizers.
          resume?.()
          await running
          return { done: true }
        }
      }
    }
  }
}
