// Compare the Rust policy against the unmodified installed release.
// Only window settings and synthetic catalog data cross this boundary.
import { calculateCeiling } from "@opencode/core/session/compaction"
import { isFree } from "@opencode/core/model"
import { OpenAIContextCapsPlugin } from "@opencode/core/plugin/provider/openai-context-caps"
import { Service as Credentials } from "@opencode/core/credential"
import { Service as Bus } from "@opencode/core/bus"
import { Service as Config } from "@opencode/core/config"
import { Service as ModelResolver } from "@opencode/core/model-resolver"
import { Plugin as Warming } from "@opencode/core/plugin/warming"
import { Ref } from "@opencode/schema/location"
import { Clock, Effect, Queue, References, Stream } from "effect"
import { TestClock } from "effect/testing"

function firstWarm({ cache, capabilities, location, event }) {
  if (event?.type === "session.moved") {
    Ref.make(location)
    Ref.make(event.data.location)
  }
  const model = { id: "one", providerID: "sample", settings: { cache } }
  const hooks = new Map()
  const sent = []
  const context = {
    model: { list: () => Effect.succeed({ data: [model] }) },
    location,
    session: {
      get: () => Effect.succeed({ time: {} }),
      hook: (name, hook) => Effect.sync(() => hooks.set(name, hook)),
      generate: () => Effect.gen(function* () {
        sent.push(yield* Clock.currentTimeMillis)
        return { tokens: { cache: { read: 0, write: 1 } } }
      }),
    },
  }
  return Effect.runPromise(Effect.gen(function* () {
    const events = yield* Queue.unbounded()
    yield* Warming.effect({ ...context, event: {
      subscribe: ({ types }) => Stream.fromQueue(events).pipe(Stream.filter(record => types.includes(record.type))),
    } })
    const start = yield* Clock.currentTimeMillis
    yield* hooks.get("generate")({ sessionID: "ses_one", model, messages: [] })
    if (event) {
      yield* Queue.offer(events, event)
      yield* Effect.yieldNow
    }
    yield* TestClock.adjust("30 minutes")
    if (sent.length > 1) throw new Error("warming continued after a cache miss")
    return sent.length ? sent[0] - start : null
  }).pipe(
    Effect.provideService(Config, {
      entries: () => Effect.succeed([{ type: "document", info: { warming: true } }]),
    }),
    Effect.provideService(ModelResolver, {
      resolveModel: () => Effect.succeed({ model: { capabilities } }),
    }),
    Effect.provideService(References.MinimumLogLevel, "Error"),
    Effect.scoped, Effect.provide(TestClock.layer()),
  ))
}

async function applyPolicy({ model, method }) {
  const models = new Map([[model.id, model]])
  const provider = { id: model.providerID }
  const context = {
    integration: { connection: { active: () => Effect.succeed(method ? { type: "credential", id: "fixture" } : undefined) } },
    model: { transform: update => Effect.sync(() => update({
      provider: { list: () => [{ provider, models }] },
      get: (id, name) => id === provider.id ? models.get(name) : undefined,
    })) },
    provider: { reload: () => Effect.void },
  }
  const credentials = { get: () => Effect.succeed({ value: { type: "oauth", methodID: method } }) }
  await Effect.runPromise(OpenAIContextCapsPlugin.effect(context).pipe(
    Effect.provideService(Credentials, credentials),
    Effect.provideService(Bus, { subscribe: () => Stream.empty }),
    Effect.scoped,
  ))
  return model.limit
}

const cases = JSON.parse(await Bun.stdin.text())
const ceilings = await Promise.all(cases.map(({ limit, buffer, model, method, cost, warming, catalog, gateway }) => {
  if (gateway) return import("./gateway-check.mjs").then(module => module.compare(gateway))
  if (catalog) return import("./catalog-check.mjs").then(module => module.compare())
  if (warming) return firstWarm(warming)
  if (cost !== undefined) return Number(isFree({ cost }))
  if (model) return applyPolicy({ model, method })
  const ceiling = calculateCeiling(limit, buffer ?? undefined)
  if (ceiling === Infinity) return null
  if (!Number.isSafeInteger(ceiling) || ceiling <= 0) throw new Error("unexpected ceiling")
  return ceiling
}))
console.log(JSON.stringify(ceilings))
