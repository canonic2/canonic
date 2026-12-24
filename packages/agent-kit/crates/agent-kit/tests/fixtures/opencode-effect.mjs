// This test process receives the same reviewed runtime as the host.
const { Effect, Fiber, Schema, Stream } = await import(process.argv[2])
const amount = Schema.Struct({ value: Schema.NumberFromString })
const contract = {
  id: "counter",
  methods: {
    add: { input: amount, output: amount, errors: { negative: Schema.NumberFromString } }
  },
  events: { changed: { schema: amount } }
}
const counter = process.argv[4] ? (await import(process.argv[4])).Rpc.define(contract) : contract

const definition = {
  id: "sample.effects",
  effect: ctx => Effect.gen(function* () {
    const events = []
    yield* Effect.addFinalizer(() => ctx.storage.set("unloaded", true))
    yield* ctx.storage.set("loaded", ctx.options.profile)
    if (ctx.options.reject) return yield* Effect.fail("setup refused")
    const search = yield* ctx.websearch.transform(editor => {
      editor.add({
        id: "notes", name: "Notes",
        execute: ({ query }) => Effect.succeed([{ title: query, content: "result" }])
      })
      editor.default.set("notes")
    })
    const registration = ctx.options.remote ? undefined : yield* ctx.rpc.register(counter, {
      add({ value }, context) {
        if (value === 88) return ctx.storage.get("interrupt").pipe(Effect.flatMap(() => Effect.never))
        if (value < 0) return Effect.fail(context.error("negative", "Below zero", value))
        if (value === 99) return Effect.fail(Error("private"))
        if (value === 100) return Effect.succeed({ value: "invalid" })
        return Effect.succeed({ value: value + 1 })
      }
    })
    const client = ctx.rpc(counter)
    const observed = []
    const first = yield* client.events.subscribe("changed").pipe(
      Stream.take(1),
      Stream.runForEach(event => Effect.sync(() => observed.push(event.data))),
      Effect.forkScoped
    )
    yield* ctx.event.subscribe({ types: ["config.updated"] }).pipe(
      Stream.runForEach(event => Effect.sync(() => events.push(event.id))),
      Effect.forkScoped
    )
    yield* ctx.session.hook("context", event => Effect.gen(function* () {
      event.observed = [...events]
      if (event.dispose) yield* search.dispose
      if (event.input) {
        event.result = yield* client.add(event.input).pipe(Effect.catch(error => Effect.succeed(error)))
        if (event.emit) yield* registration.events.emit("changed", event.result)
      }
      if (event.emit || event.observe) {
        yield* Fiber.join(first)
        event.changes = [...observed]
      }
    }))
    yield* ctx.agent.transform(editor => editor.update("demo", record => {
      record.description = "Example"
    }))
    yield* ctx.tool.transform(editor => {
      editor.add({
        name: "double",
        description: "Double an integer",
        input: Schema.Struct({ value: Schema.Int }),
        output: Schema.Struct({ twice: Schema.Int }),
        execute: ({ value }, api) => Effect.gen(function* () {
          if (value === 88) {
            yield* ctx.storage.get("interrupt")
            return yield* Effect.never
          }
          yield* api.progress({ value })
          const factor = yield* ctx.storage.get("factor")
          return { output: { twice: value * factor } }
        })
      })
    })
  })
}

export default process.argv[3]
  ? (await import(process.argv[3])).Plugin.define(definition)
  : definition
