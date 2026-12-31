import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { test } from "node:test"
import { DateTime, Effect, Layer, Stream } from "effect"
import { HttpApiBuilder, HttpApiError } from "effect/http-api"
import { HttpRouter, HttpServer, HttpServerRequest, HttpServerResponse } from "effect/http"
import { OpenCode } from "@opencode/client"
import { ClientApi } from "@opencode/protocol/client"
import { Authorization } from "@opencode/protocol/middleware/authorization"
import { SchemaErrorMiddleware } from "@opencode/protocol/middleware/schema-error"
import { InvalidRequestError, SessionNotFoundError, UnauthorizedError } from "@opencode/protocol/errors"
import { layer, serve } from "../../crates/agent-kit-opencode/src/opencode/sdk/host.mjs"

const origin = "https://example.invalid"
const mount = (method, path, handle) => ({ method, path, handle })
const authorization = { "x-profile": "fixture" }
const api = {
  origin, api: ClientApi, services: HttpServer.layerServices,
  HttpApiBuilder, HttpRouter, HttpServerResponse, Effect, Layer,
  middleware(key) {
    if (key === Authorization) {
      return next => Effect.flatMap(HttpServerRequest.HttpServerRequest, request =>
        request.headers["x-profile"] === "fixture"
          ? next : Effect.fail(new UnauthorizedError({ message: "denied" })))
    }
    if (key === SchemaErrorMiddleware) {
      return next => Effect.catch(next, error => Effect.fail(HttpApiError.HttpApiSchemaError.is(error)
        ? new InvalidRequestError({ message: "invalid input" }) : error))
    }
    // Synthetic sessions and locations only, no filesystem or accounts.
    if (["@opencode/client/LocationMiddleware", "@opencode/client/SessionLocationMiddleware"].includes(key.key)) {
      return next => next
    }
    throw Error("Unknown middleware: " + key.key)
  }
}
function start(t, mounts) {
  const host = serve({ ...api, mounts })
  t.after(host.close)
  return { host, client: OpenCode.make({ baseUrl: origin, fetch: host.fetch, headers: authorization }) }
}
const sessionID = "ses_one"
const location = { directory: "/work" }
const session = {
  id: sessionID, location, projectID: "project", cost: 0,
  time: { created: DateTime.makeUnsafe(1), updated: DateTime.makeUnsafe(2) },
  tokens: { input: 1, output: 2, reasoning: 0, cache: { read: 0, write: 0 } }
}

test("a published client talks to published handlers with application-owned session state", async t => {
  const records = new Map()
  const { host, client } = start(t, [
    mount("POST", "/api/session", ({ payload }) => Effect.sync(() => {
      const info = { ...session, title: payload.title, location: payload.location }
      records.set(sessionID, info)
      return { data: info }
    })),
    mount("GET", "/api/session/{sessionID}", ({ params }) => {
      const info = records.get(params.sessionID)
      return info ? Effect.succeed({ data: info }) : Effect.fail(new SessionNotFoundError({
        sessionID: params.sessionID, message: "missing"
      }))
    }),
    mount("DELETE", "/api/session/{sessionID}", ({ params }) => Effect.sync(() => {
      records.delete(params.sessionID)
    }))
  ])

  const created = await client.session.create({ title: "day one", location })
  assert.equal(created.id, sessionID)
  assert.deepEqual(created.time, { created: 1, updated: 2 })
  assert.deepEqual(created.location, location)
  assert.equal((await client.session.get({ sessionID })).title, "day one")
  const rejected = await host.fetch(origin + "/api/session/ses_one", { method: "DELETE" })
  assert.equal(rejected.status, 401)
  assert.equal((await rejected.json())._tag, "UnauthorizedError")
  assert.ok(records.has(sessionID))

  const invalid = await host.fetch(origin + "/api/session", {
    method: "POST", headers: { ...authorization, "content-type": "application/json" },
    body: JSON.stringify({ title: { private: "no" } })
  })
  assert.equal(invalid.status, 400)
  assert.ok(!(await invalid.text()).includes("private"))
  assert.equal(records.get(sessionID).title, "day one")
  const hidden = await host.fetch(origin + "/api/session/active", { headers: authorization })
  assert.equal(hidden.status, 404)
  assert.equal(await hidden.text(), "")
  await client.session.remove({ sessionID })
  assert.equal(records.size, 0)
  const missing = await host.fetch(origin + "/api/session/" + sessionID, { headers: authorization })
  assert.equal(missing.status, 404)
  assert.equal((await missing.json())._tag, "SessionNotFoundError")
})

test("the host passes stream frames through the native event group", { timeout: 8000 }, async t => {
  const hello = { type: "server.connected", id: "evt_first", data: { stream: "sub" } }
  const note = { type: "rpc.notes.edited", id: "evt_note", created: 3, location, data: { title: "memo" } }
  const { client } = start(t, [
    mount("GET", "/api/event", () => Effect.succeed(Stream.make(hello, note)))
  ])
  const seen = []
  const stop = new AbortController()
  try {
    for await (const event of client.event.subscribe({ signal: stop.signal })) {
      seen.push(event)
      if (seen.length === 2) break
    }
    assert.deepEqual(seen, [hello, note])
  } finally { stop.abort() }
})

test("unknown mounts, missing policies and cross-origin requests fail before delivery", async t => {
  let invoked = 0
  const info = mount("GET", "/api/info", () => Effect.sync(() => {
    invoked++
    return { version: "fixture", pid: 4, paths: { tmp: "/tmp" }, urls: [] }
  }))
  assert.throws(() => layer({ ...api, mounts: [info], middleware: undefined }), /Missing/)
  assert.throws(() => layer({ ...api, mounts: [info, info] }), /Duplicate/)
  assert.throws(() => layer({ ...api, mounts: [{ ...info, method: "DELETE" }] }), /Unknown/)
  assert.throws(() => serve({ ...api, mounts: [info], origin: origin + "/unexpected" }), /origin/)
  const { host, client } = start(t, [info])
  await assert.rejects(host.fetch("https://other.invalid/api/info", { headers: authorization }), /unavailable/)
  assert.equal(invoked, 0)
  assert.equal((await client.server.info()).pid, 4)
  await host.close()
  await assert.rejects(host.fetch(origin + "/api/info", { headers: authorization }), /unavailable/)
  assert.equal(invoked, 1)
})

test("closing the host interrupts an in-flight handler and never repeats delivery", { timeout: 8000 }, async t => {
  const started = Promise.withResolvers()
  const stopped = Promise.withResolvers()
  let count = 0
  const { host } = start(t, [mount("GET", "/api/info", () => Effect.gen(function* () {
    yield* Effect.addFinalizer(() => Effect.sync(stopped.resolve))
    count++
    started.resolve()
    return yield* Effect.never
  }))])
  const pending = assert.rejects(host.fetch(origin + "/api/info", { headers: authorization }), /unavailable/)
  await started.promise
  await Promise.all([host.close(), stopped.promise, pending])
  assert.equal(count, 1)
})

function example([, method, template, params, payload, query]) {
  const path = template.replace(/\{(\w+)\}/g, (_, key) => encodeURIComponent(params[key]))
    .replace(/\/\*$/, () => "/" + params.path.split("/").map(encodeURIComponent).join("/"))
  const target = new URL(path, origin)
  for (const [key, value] of Object.entries(query ?? {})) target.searchParams.set(key, value)
  const headers = { ...authorization }
  let body
  if (payload === "binary") {
    body = Uint8Array.of(0, 255, 1)
    headers["content-type"] = "application/octet-stream"
  } else if (payload != null) {
    body = JSON.stringify(payload)
    headers["content-type"] = "application/json"
  }
  return new Request(target, { method, headers, body })
}

test("every recorded operation reaches its own handler and returns its declared refusal", async t => {
  const operations = JSON.parse(readFileSync(new URL("operations.json", import.meta.url), "utf8"))
  const received = []
  const mounts = operations.map(([name, method, path]) => mount(method, path, () => {
    received.push(name)
    return Effect.fail(new UnauthorizedError({ message: "fixture" }))
  }))
  const { host } = start(t, mounts)
  const failures = []
  for (const row of operations) {
    const response = await host.fetch(example(row))
    const result = await response.text()
    const called = received.splice(0)
    if (response.status !== 401 || called.length !== 1 || called[0] !== row[0] ||
        JSON.parse(result)._tag !== "UnauthorizedError") {
      failures.push({ name: row[0], called, status: response.status })
    }
  }
  assert.equal(operations.length, 216)
  assert.deepEqual(failures, [])
})
