import assert from "node:assert/strict"
import { test } from "node:test"
import { pathToFileURL } from "node:url"
import { scoped } from "../../agent-kit-opencode/src/opencode/sdk/effect.mjs"
import fetch from "./fixtures/opencode-fetch.mjs"

test("Effect directly encodes session locations and omits the five binary methods", async t => {
  const sdk = await import(pathToFileURL(process.argv[2]).href)
  const options = { baseUrl: "https://example.invalid", headers: {"x-profile":"private"}, fetch }
  const runtime = await scoped({ ...sdk, BinaryClient: undefined }, false, options)
  t.after(() => runtime.close())
  const client = runtime.client
  assert.equal(runtime.binary, undefined)
  assert.equal(client.file.read, undefined)
  assert.equal(client.experimental.file.write, undefined)
  assert.equal(client.experimental.skill?.file, undefined)
  assert.equal(client.experimental.media?.get, undefined)
  assert.equal(client.experimental.artifacts.view, undefined)
  const location = { directory: "/work" }
  const task = client.session.create({ location })
  const info = await runtime.evaluate(task, new AbortController().signal, { "x-turn": "effect-create" })
  assert.equal(info.id, "ses_one")
})

test("the generated Effect client reads a durable event and its barrier", async t => {
  const sdk = await import(pathToFileURL(process.argv[2]).href)
  const options = { baseUrl: "https://example.invalid", headers: { "x-profile": "private" }, fetch }
  const runtime = await scoped(sdk, false, options)
  t.after(() => runtime.close())
  const log = runtime.client.experimental.session.log({ sessionID: "ses_one", after: 1, follow: false })
  const items = await runtime.evaluate(sdk.Stream.runCollect(log), new AbortController().signal)
  assert.deepEqual(Array.from(items, item => item.type), ["session.renamed", "log.synced"])
})

test("the supplied binary companion retrieves private bytes with the same transport", async () => {
  const sdk = await import(pathToFileURL(process.argv[2]).href)
  const client = await sdk.BinaryClient.make({
    baseUrl: "https://example.invalid", headers: {"x-profile":"private"}, fetch
  })
  const result = await client.file.read({ path: "src/main.rs" }, { headers: { "x-turn": "bytes" } })
  assert.deepEqual(result, Uint8Array.of(0, 255, 1))
})
