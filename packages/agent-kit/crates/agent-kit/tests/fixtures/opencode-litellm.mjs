// The installed integration, registration and credential store are real.
// This private transport serves only synthetic proxy replies.
import { appendFileSync } from "node:fs"
import { createHash } from "node:crypto"

const root = "https://gateway.invalid/team"
const resource = root + "/v1"
const record = value => appendFileSync(new URL("./gateway.log", import.meta.url), value + "\n")
const deny = () => new Response(null, { status: 403 })
let redirect
const check = valid => {
  if (!valid) {
    record("invalid")
    throw new Error("invalid synthetic gateway request")
  }
}

export default async function fetch(input, init) {
  const request = new Request(input, init)
  const url = new URL(request.url)
  if (url.origin !== "https://gateway.invalid") return deny()
  const auth = request.headers.get("authorization")
  const route = request.method + " " + url.pathname
  switch (route) {
    case "GET /team/.well-known/litellm-cli-auth":
      record("discover")
      return Response.json({
        contract_version: 1, issuer: root, resource,
        code_challenge_methods_supported: ["S256"],
        authorization_endpoint: root + "/authorize",
        token_endpoint: root + "/token", registration_endpoint: root + "/client",
        revocation_endpoint: root + "/revoke",
      })
    case "POST /team/client": {
      const body = await request.json()
      check(body.token_endpoint_auth_method === "none" && body.redirect_uris.length === 1)
      check(body.grant_types.includes("refresh_token") && body.response_types.includes("code"))
      redirect = body.redirect_uris[0]
      check(/^http:\/\/127\.0\.0\.1:\d+\/callback$/.test(redirect))
      record("register")
      return Response.json({ client_id: "synthetic-client" })
    }
    case "POST /team/token": {
      const form = new URLSearchParams(await request.text())
      check(form.get("client_id") === "synthetic-client" && form.get("resource") === resource)
      const first = form.get("grant_type") === "authorization_code"
      if (first) {
        check(form.get("redirect_uri") === redirect)
        // The fixture uses the public challenge as its one-time code.
        const challenge = createHash("sha256").update(form.get("code_verifier")).digest("base64url")
        check(form.get("code") === challenge)
      } else {
        check(form.get("grant_type") === "refresh_token" && form.get("refresh_token") === "initial")
      }
      record(first ? "exchange" : "renew")
      return Response.json({
        access_token: first ? "brief" : "current",
        refresh_token: first ? "initial" : "rotated",
        expires_in: first ? 60 : 3600, user_id: "sample", team_id: "north",
      })
    }
    case "GET /team/team/info":
      check(url.searchParams.get("team_id") === "north" && auth === "Bearer brief")
      record("team")
      return Response.json({ team_info: { team_alias: "Acme" } })
    case "GET /team/v1/model/info":
      if (!auth) return deny()
      check(auth === "Bearer current")
      record("list")
      return Response.json({ data: [{ model_name: "local-route", model_info: {
        mode: "chat", max_input_tokens: 8192, max_output_tokens: 1024,
      }, litellm_params: { model: "sample" } }] })
    case "POST /team/revoke": {
      const form = new URLSearchParams(await request.text())
      check(form.get("token_type_hint") === "refresh_token" && form.get("token") === "rotated")
      check(form.get("client_id") === "synthetic-client")
      record("revoke")
      return new Response(null, { status: 204 })
    }
    default: return deny()
  }
}
