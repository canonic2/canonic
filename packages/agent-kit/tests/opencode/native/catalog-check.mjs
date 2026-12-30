// Compare two dated views with the installed compiled catalog reader.
import assert from "node:assert/strict"
import { gzipSync } from "node:zlib"
import { ModelsDev } from "@opencode/core/models-dev"
import { Effect, References } from "effect"
import { open } from "./catalog.mjs"

const base = {
  type: "chat", name: "Example", release_date: "2026-01-01",
  modalities: { input: ["text/plain", "image/png"], output: ["text/plain"] },
  capabilities: { tools: { supported: true }, reasoning: { supported: false } },
  api: { messages: { sdk: { opencodeai: "@opencode/ai/providers/anthropic" } } },
  limit: { context: 16000, output: 1000 },
}
const models = {
  basic: { ...base, id: "basic",
    capabilities: { ...base.capabilities, service_tier: ["priority"] },
    cost: {
      text: {
        input: { price: 2, overrides: [{ when: { context: { gt: 4096 } }, price: 5 }] },
        output: { price: 4 },
      },
      multipliers: [
        { when: { service_tier: { equals: "priority" }, date: { lt: "2026-03-01" } }, factor: 1.5 },
        { when: { service_tier: { equals: "priority" } }, factor: 2 },
      ],
    },
  },
  unknown: { ...base, id: "unknown",
    cost: { text: { input: { price: 1, unit: "second" }, output: { price: 1 } } },
  },
}

export async function compare() {
  const text = JSON.stringify({ sample: { id: "sample", name: "Sample", env: [], models } })
  const run = (effect, options) => Effect.runPromise(
    effect.pipe(Effect.provideService(References.MinimumLogLevel, "Error")), options,
  )
  const options = { ModelsDev, run, scope: "offline", revision: "test", current: () => true, maxBytes: 65536 }
  const session = await open(options)
  const response = { status: 200, text, etag: '"offline"' }
  await session.refresh({ now: 0, interval: 1000, request: () => response })
  const reopened = await open({ ...options, checkpoint: session.checkpoint() })
  session.close()
  const { snapshots, dateCosts } = await run(ModelsDev.decodeSnapshotForCompile(text))
  const compiled = { base: gzipSync(JSON.stringify(snapshots)).toString("base64"), dateCosts }
  const views = []
  for (const day of ["2026-02-28", "2026-03-01"]) {
    const official = await run(ModelsDev.decodeCompiledSnapshot(compiled, day))
    const view = reopened.view(day, { speeds: true, promotions: true })
    assert.deepEqual(JSON.parse(JSON.stringify(view)), JSON.parse(JSON.stringify(ModelsDev.view(official, true, true))))
    views.push(view)
  }
  reopened.close()
  return views
}
