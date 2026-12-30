// Only the SDK's own temporary IPv4 listener is opened. Exercise its
// pasted callback entry point. No browser or connection to the listener.
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { Effect } from "effect"
import { FetchHttpClient } from "effect/http"
import { Credential } from "@opencode/core/credential"
import { McpOAuth } from "@opencode/core/mcp/oauth"

const endpoint = "https://docs.invalid/team/mcp"
const protectedUrl = "https://docs.invalid/.well-known/oauth-protected-resource/team/mcp"
const challengeUrl = "https://docs.invalid/metadata"
const issuer = "https://identity.invalid/team"
const metadataUrl = "https://identity.invalid/.well-known/oauth-authorization-server/team"
const configuredUrl = "https://identity.invalid/metadata"

export async function login(scenario, previous) {
  const denied = scenario === "denied"
  const configured = scenario === "static" || denied
  const document = scenario === "document"
  const id = configured ? "configured" : document ? McpOAuth.CLIENT_METADATA_URL : "temporary"
  const oauth = configured ? { client_id: id, scope: "configured" } : {}
  const requested = []
  let params
  const fetch = async (url, init) => {
    const target = String(url)
    requested.push(target)
    switch (target) {
      case endpoint: {
        const probe = JSON.parse(init.body)
        assert.equal(probe.method, "initialize")
        const hint = document ? ', resource_metadata="' + challengeUrl + '"' : ""
        return new Response(null, {
          status: 401, headers: { "WWW-Authenticate": 'Bearer scope="read"' + hint },
        })
      }
      case protectedUrl:
      case challengeUrl:
        return Response.json({ resource: endpoint, authorization_servers: [issuer] })
      case metadataUrl:
      case configuredUrl:
        return Response.json({
          issuer, authorization_endpoint: issuer + "/authorize",
          token_endpoint: issuer + "/token", registration_endpoint: issuer + "/register",
          response_types_supported: ["code"], code_challenge_methods_supported: ["S256"],
          grant_types_supported: ["authorization_code", "refresh_token"],
          authorization_response_iss_parameter_supported: true,
          token_endpoint_auth_methods_supported: ["none"],
          client_id_metadata_document_supported: document,
        })
      case issuer + "/register": {
        const body = JSON.parse(init.body)
        assert.equal(body.token_endpoint_auth_method, "none")
        assert(body.redirect_uris.some(url => new URL(url).hostname === "127.0.0.1"))
        return Response.json({ ...body, client_id: id }, { status: 201 })
      }
      case issuer + "/token": {
        const fields = new URLSearchParams(init.body)
        assert.equal(fields.get("grant_type"), "authorization_code")
        assert.equal(fields.get("client_id"), id)
        assert.equal(fields.get("redirect_uri"), params.get("redirect_uri"))
        assert.equal(fields.get("resource"), endpoint)
        assert.equal(fields.get("code"), "fixture")
        const proof = createHash("sha256").update(fields.get("code_verifier")).digest("base64url")
        assert.equal(proof, params.get("code_challenge"))
        return Response.json({
          access_token: "issued", token_type: "Bearer", refresh_token: "renew", expires_in: 3600,
        })
      }
      default:
        throw new Error("unexpected destination")
    }
  }
  const flow = Effect.gen(function* () {
    const attempt = yield* McpOAuth.authorize({
      integrationID: "docs", name: "docs", methodID: "oauth",
      target: {
        config: { url: endpoint, oauth }, url: new URL(endpoint),
        metadata: configured ? new URL(configuredUrl) : undefined,
      },
    })
    const url = new URL(attempt.url)
    assert.equal(url.origin + url.pathname, issuer + "/authorize")
    params = url.searchParams
    assert.equal(params.get("scope"), configured ? "configured" : "read")
    assert.equal(params.get("code_challenge_method"), "S256")
    assert.equal(params.get("resource"), endpoint)
    assert.equal(params.get("client_id"), id)
    assert(params.get("state"))
    const callback = new URL(params.get("redirect_uri"))
    assert.equal(callback.hostname, "127.0.0.1")
    assert(callback.port)
    callback.searchParams.set("code", "fixture")
    callback.searchParams.set("iss", issuer)
    callback.searchParams.set("state", "another-attempt")
    assert(yield* Effect.isFailure(attempt.submit(callback.href)))
    callback.searchParams.set("state", params.get("state"))
    if (denied) {
      callback.searchParams.delete("code")
      callback.searchParams.set("error", "access_denied")
      callback.searchParams.set("error_description", "")
      yield* Effect.ignore(attempt.submit(callback.href))
      const error = yield* Effect.flip(attempt.callback)
      assert.equal(error.message, "access_denied")
      return
    }
    yield* attempt.submit(callback.href)
    return yield* attempt.callback
  })
  const value = await Effect.runPromise(flow.pipe(
    Effect.scoped, Effect.timeout("5 seconds"),
    Effect.provideService(Credential.Service, {
      list: () => Effect.succeed(previous ? [{ value: previous }] : []),
    }),
    Effect.provideService(FetchHttpClient.Fetch, fetch),
  ))
  if (denied) {
    assert.deepEqual(requested, [endpoint, configuredUrl])
    return
  }
  assert.equal(value.access, "issued")
  assert.equal(value.refresh, "renew")
  assert.equal(value.metadata.issuer, issuer)
  assert.equal(value.metadata.scope, configured ? "configured" : "read")
  assert.deepEqual(requested, [
    endpoint,
    ...(configured ? [configuredUrl] : [document ? challengeUrl : protectedUrl, metadataUrl]),
    ...(scenario === "dynamic" ? [issuer + "/register"] : []),
    issuer + "/token",
  ])
  return value
}
