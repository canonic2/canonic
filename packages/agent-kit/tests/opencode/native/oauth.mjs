// This exercise uses no browser or real account store.
// Execute only inside the offline harness with an empty private home.
import assert from "node:assert/strict"
import { Credential } from "@opencode/core/credential"
import { McpOAuth } from "@opencode/core/mcp/oauth"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Deferred, Effect, Exit, Fiber } from "effect"
import { TestClock } from "effect/testing"
import { FetchHttpClient } from "effect/http"
import { login } from "./login.mjs"

const resource = "https://docs.invalid/mcp"
const issuer = "https://issuer.invalid"
const discovery = issuer + "/metadata"
const endpoint = issuer + "/token"

async function fixture(scenario) {
  const row = {
    id: "selected",
    value: {
      type: "oauth", methodID: "oauth", access: "first", refresh: "renew", expires: 0,
      metadata: { issuer, scope: "read", serverUrl: resource },
    },
  }
  const dynamic = ["invalid_client", "unauthorized_client", "invalid_grant"].includes(scenario)
  if (dynamic) row.value.metadata.client = {
    client_id: "dcr", redirect_uris: ["http://127.0.0.1:4444/callback"],
  }
  if (scenario === "early") {
    row.value.expires = Date.now() + 15000
    row.value.metadata.discovery = { authorizationServer: issuer, resource }
  }
  const posts = []
  const read = id => {
    assert.equal(id, row.id)
    return row
  }
  const store = {
    get: id => Effect.sync(() => read(id)),
    refresh: (id, options) => Effect.gen(function* () {
      const current = read(id).value
      if (options.stale(current, Date.now())) row.value = yield* options.refresh(current)
      return row.value
    }),
  }
  const fetch = async (url, init) => {
    if (String(url) === discovery) return Response.json({
      issuer: scenario === "issuer" ? "https://different.invalid" : issuer,
      authorization_endpoint: issuer + "/authorize", token_endpoint: endpoint,
      response_types_supported: ["code"], code_challenge_methods_supported: ["S256"],
      grant_types_supported: ["authorization_code", "refresh_token"],
      token_endpoint_auth_methods_supported: ["none"],
    })
    assert.equal(String(url), endpoint)
    assert.equal(init.method, "POST")
    const fields = new URLSearchParams(init.body)
    posts.push(fields.get("scope"))
    assert.equal(fields.get("grant_type"), "refresh_token")
    assert.equal(fields.get("refresh_token"), "renew")
    assert.equal(fields.get("resource"), resource)
    if (dynamic) {
      assert.equal(fields.get("client_id"), "dcr")
      return Response.json({ error: scenario }, { status: 400 })
    }
    if (scenario !== "scope") return Response.json({ code: "invalid_grant" }, { status: 400 })
    if (posts.length === 1) return Response.json({ error: "invalid_scope" }, { status: 400 })
    return Response.json({
      token_type: "Bearer", access_token: "second", refresh_token: "rotated", expires_in: 3600,
    })
  }
  const connection = await Effect.runPromise(McpOAuth.connectProvider({
    server: "docs", credential: row,
    target: {
      config: { url: resource, oauth: dynamic ? { scope: "read" } : { client_id: "app", scope: "read" } },
      url: new URL(resource), metadata: new URL(discovery),
    },
  }).pipe(Effect.provideService(Credential.Service, store), Effect.provideService(FetchHttpClient.Fetch, fetch)))

  assert.equal(await connection.token(), "first")
  const refused = () => connection.onUnauthorized({ response: new Response(null, { status: 401 }) })
  switch (scenario) {
    case "invalid_client":
    case "unauthorized_client":
    case "invalid_grant":
      await assert.rejects(refused)
      assert.deepEqual(posts, ["read"])
      assert(Credential.isInvalidated(row.value))
      assert.equal(McpOAuth.clientFromCredential(row.value)?.client_id, scenario === "invalid_grant" ? "dcr" : undefined)
      break
    case "scope":
      await refused()
      assert.deepEqual(posts, ["read", null])
      assert.equal(await connection.token(), "second")
      assert.equal(row.value.refresh, "rotated")
      break
    case "refusal":
      await assert.rejects(refused)
      assert.deepEqual(posts, ["read"])
      assert(Credential.isInvalidated(row.value))
      assert.equal(await connection.token(), undefined)
      assert.equal(row.value.refresh, "")
      break
    case "early":
      assert.equal(await connection.token(), "first")
      assert.deepEqual(posts, ["read"])
      assert(!Credential.isInvalidated(row.value))
      break
    case "concurrent":
      row.value = { ...row.value, access: "replacement" }
      await refused()
      assert.equal(await connection.token(), "replacement")
      assert.deepEqual(posts, [])
      break
    case "issuer":
      await assert.rejects(refused)
      assert.deepEqual(posts, [])
      assert(!Credential.isInvalidated(row.value))
      break
  }
}

// Exercise the installed credential service and its private SQLite row.
// Move only the test clock. No token endpoint or account is involved.
async function lateRotation() {
  const operation = Effect.gen(function* () {
    const store = yield* Credential.Service
    const example = counter => ({
      type: "oauth", methodID: "oauth", access: "sample-" + counter,
      refresh: "rotation-" + counter, expires: 1,
    })
    const record = yield* store.create({ integrationID: "fixture", value: example(0) })
    const running = yield* Deferred.make()
    let sent = 0
    const start = () => store.refresh(record.id, {
      stale: row => row.access === "sample-0",
      refresh: () => Effect.gen(function* () {
        sent++
        yield* Deferred.succeed(running, true)
        yield* Effect.sleep("40 seconds")
        return example(sent)
      }),
    })
    const first = yield* start().pipe(Effect.exit, Effect.forkScoped)
    yield* Deferred.await(running)
    yield* TestClock.adjust("31 seconds")
    assert(Exit.isFailure(yield* Fiber.join(first)))
    assert.equal((yield* store.get(record.id)).value.refresh, "rotation-0")
    const later = yield* start().pipe(Effect.forkScoped)
    yield* TestClock.adjust("10 seconds")
    assert.equal((yield* Fiber.join(later)).access, "sample-1")
    assert.equal((yield* store.get(record.id)).value.refresh, "rotation-1")
    assert.equal(sent, 1)
    yield* store.remove(record.id)
  })
  await Effect.runPromise(operation.pipe(
    Effect.scoped, Effect.provide(AppNodeBuilder.build(Credential.node)), Effect.provide(TestClock.layer()),
  ))
}

try {
  await lateRotation()
} catch {
  console.log("late-rotation")
  process.exit(1)
}
for (const scenario of [
  "refusal", "scope", "early", "concurrent", "issuer", "invalid_client", "unauthorized_client", "invalid_grant",
]) {
  try {
    await fixture(scenario)
  } catch {
    console.log(scenario)
    process.exit(1)
  }
}
let registered
for (const scenario of ["denied", "static", "document", "dynamic", "reuse"]) {
  try {
    registered = await login(scenario, scenario === "reuse" ? registered : undefined)
  } catch {
    console.log(scenario)
    process.exit(1)
  }
}
console.log("complete")
