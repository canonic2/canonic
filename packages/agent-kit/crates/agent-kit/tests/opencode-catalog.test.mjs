import assert from "node:assert/strict"
import test from "node:test"
import { open } from "../../agent-kit-opencode/src/opencode/sdk/catalog.mjs"

function options() {
  return {
    scope: "catalog", revision: "v1", current: () => true, maxBytes: 1024,
    run: effect => effect(),
    ModelsDev: {
      decodeSnapshotForCompile: text => () => JSON.parse(text),
      view: (snapshots, speeds) => snapshots.map(({ models, fast, info }) =>
        ({ info, models: speeds ? fast : models })),
    },
  }
}

const data = {
  snapshots: [{
    info: { id: "example" }, models: [{ id: "one", cost: [] }],
    fast: [{ id: "two", experimental: { speed: { faster: true } } }],
  }],
  dateCosts: [{
    providerID: "example", modelID: "two", cases: [
      { date: { gte: "2026-01-01", lt: "2026-02-01" }, cost: [{ input: 1 }], promotion: { factor: 0.5 } },
      { cost: [{ input: 2 }] },
    ],
  }],
}
const success = { status: 200, text: JSON.stringify(data), etag: '"v1"' }
const refresh = { now: 1, interval: 20, request: () => success }
const day = "2026-01-01"

test("dated speeds and promotions are isolated views of one approved revision", async () => {
  const catalog = await open(options())
  assert.equal(await catalog.refresh(refresh), "refreshed")
  const preview = catalog.view(day, { speeds: true, promotions: true })[0].models[0]
  assert.equal(preview.experimental.promotion.factor, 0.5)
  assert.equal(preview.cost[0].input, 1)
  preview.cost[0].input = 100
  assert.equal(catalog.view(day, { speeds: true })[0].models[0].cost[0].input, 1)
  const after = catalog.view("2026-02-01", { speeds: true })[0].models[0]
  assert.equal(after.cost[0].input, 2)
  assert.deepEqual(after.experimental, { speed: { faster: true } })
  assert.equal(catalog.view(day)[0].models[0].id, "one")
  assert.throws(() => catalog.view("2026-02-29"), { reason: "date" })
  const checkpoint = catalog.checkpoint()
  catalog.close()
  assert.throws(() => catalog.view(day), { reason: "closed" })
  const reopened = await open({ ...options(), checkpoint })
  assert.equal(reopened.view(day)[0].models[0].id, "one")
  for (const changed of [{ scope: "other" }, { revision: "v2" }]) {
    await assert.rejects(open({ ...options(), checkpoint, ...changed }), { reason: "checkpoint" })
  }
})

test("conditional refresh preserves data on failure and retries after expiry", async () => {
  const catalog = await open(options())
  const request = ({ etag }) => {
    assert.equal(etag, success.etag)
    return { status: 304 }
  }
  await assert.rejects(catalog.refresh({ ...refresh, request: () => ({ status: 304 }) }), { reason: "response" })
  await catalog.refresh(refresh)
  assert.equal(await catalog.refresh({ ...refresh, now: 20, request: assert.fail }), "fresh")
  assert.equal(await catalog.refresh({ ...refresh, now: 21, request }), "unchanged")
  const checkpoint = catalog.checkpoint()
  assert.equal(checkpoint.updated, 21)
  for (const [reason, reply] of [
    ["size", { ...success, text: "é".repeat(600) }],
    ["empty", { ...success, text: '{"snapshots":[],"dateCosts":[]}' }],
    ["response", { ...success, etag: "one\r\ntwo" }],
    ["decode", { ...success, text: "private source" }],
    ["transport", null],
  ]) {
    await assert.rejects(catalog.refresh({ ...refresh, now: 41, request() {
      if (!reply) throw new Error("private transport")
      return reply
    } }), error => error.reason === reason && !String(error).includes("private"))
    assert.deepEqual(catalog.checkpoint(), checkpoint)
  }
  let seen
  assert.equal(await catalog.refresh({ ...refresh, now: 41, force: true, request({ etag }) {
    seen = { etag }
    return success
  } }), "refreshed")
  assert.deepEqual(seen, { etag: undefined })
})

test("superseded or cancelled work cannot overwrite private data", async () => {
  let current = true
  const catalog = await open({ ...options(), current: () => current })
  await catalog.refresh(refresh)
  const controller = new AbortController()
  const deferred = Promise.withResolvers()
  const update = { ...refresh, force: true, request: () => deferred.promise, signal: controller.signal }
  const pending = catalog.refresh(update)
  await assert.rejects(catalog.refresh(update), { reason: "busy" })
  controller.abort()
  deferred.resolve(success)
  await assert.rejects(pending, { reason: "cancelled" })
  assert.equal(catalog.checkpoint().updated, 1)
  await assert.rejects(catalog.refresh({ ...refresh, now: 21, request() {
    current = false
    return success
  } }), { reason: "closed" })
  current = true
  assert.throws(() => catalog.checkpoint(), { reason: "closed" })
})
