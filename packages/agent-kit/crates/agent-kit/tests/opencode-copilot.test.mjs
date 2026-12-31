import { test } from "node:test"
import assert from "node:assert/strict"
import { copilot } from "../../agent-kit-opencode/src/opencode/sdk/copilot.mjs"

function fixture(extra) {
  const calls = []
  const client = copilot({
    baseURL: "https://catalog.invalid/zone/",
    http: { execute() {} },
    Effect: { runPromise: async value => value },
    CopilotModels: {
      load: (_http, base, auth) => { calls.push([base, auth]); return new Map() },
      derive: (_base, _remote, existing) => existing,
      loadTiers: () => ["one"],
      autoModel: () => undefined,
    },
    current: () => true,
    authorize: ({ url }) => url.startsWith("https://catalog.invalid/zone/"),
    headers: () => ({ fixture: "approved" }),
    ...extra,
  })
  return { client, calls }
}

test("requested tiers skip metadata and a denied origin cannot obtain headers", async () => {
  const seen = []
  const { client, calls } = fixture({
    authorize: ({ url }) => url.endsWith("/models"),
    headers: ({ url }) => { seen.push(url); return {} },
  })
  const existing = [{ id: "previous", settings: { key: 1 } }]
  const fresh = client.refresh({ existing, tiers: ["chosen"] })
  existing[0].settings.key = 2
  const result = await fresh
  assert.deepEqual(result.tiers, ["chosen"])
  assert.equal(result.models[0].settings.key, 1)
  assert.equal(result.auto, undefined)
  await assert.rejects(client.refresh(), /unavailable/)
  assert.deepEqual(seen, Array(2).fill("https://catalog.invalid/zone/models"))
  assert.equal(calls.length, 2)
  client.close()
  assert.throws(() => client.pending(), /unavailable/)
})

test("an abort listener starting another refresh cannot resurrect an older request", async () => {
  let newest
  let invoked = false
  const { client, calls } = fixture({ authorize(_, signal) {
    if (invoked) return true
    invoked = true
    signal.addEventListener("abort", () => { newest = client.refresh() }, { once: true })
    return new Promise(() => {})
  } })
  const first = client.refresh()
  const next = client.refresh()
  await Promise.all([assert.rejects(first, /unavailable/), assert.rejects(next, /unavailable/)])
  assert.deepEqual((await newest).tiers, ["one"])
  assert.equal(calls.length, 1)
})

test("cancellation while credentials are pending never dispatches", async () => {
  const ready = Promise.withResolvers()
  const { client, calls } = fixture({ headers() {
    ready.resolve()
    return new Promise(() => {})
  } })
  const request = client.refresh()
  await ready.promise
  client.close()
  await assert.rejects(request, /unavailable/)
  assert.equal(calls.length, 0)
})

test("errors never echo the URL, authorization or credential data", async () => {
  const unavailable = { name: "Error", message: "Copilot catalog unavailable" }
  for (const baseURL of ["private", "https://private@a.example", "https://a.example/?private", "file:///private"]) {
    assert.throws(() => fixture({ baseURL }), unavailable)
  }
  const fail = () => { throw new Error("private") }
  for (const hook of ["current", "authorize", "headers"]) {
    const { client, calls } = fixture({ [hook]: fail })
    await assert.rejects(client.refresh(), unavailable)
    assert.equal(calls.length, 0)
  }
})
