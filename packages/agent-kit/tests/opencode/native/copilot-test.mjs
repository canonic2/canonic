// Unmodified installed model discovery. No process credentials or sockets.
import assert from "node:assert/strict"
import { CopilotModels } from "@opencode/core/github-copilot/models"
import { Effect } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { copilot } from "./copilot.mjs"

const baseURL = "https://models.invalid/tenant"
let stage = "catalog-pending"
const rows = [
  {
    id: "gpt-6.1", name: "Primary", version: "2026-01-01", model_picker_enabled: true,
    supported_endpoints: ["/responses"], auto: true,
    capabilities: { family: "sample", supports: { tool_calls: true, reasoning_effort: ["high"] },
      limits: { max_prompt_tokens: 20000, max_output_tokens: 2000, max_context_window_tokens: 24000 } },
  },
  {
    id: "alternate", name: "Secondary", version: "2026-01-01", model_picker_enabled: true,
    supported_endpoints: ["/chat/completions"], billing: { auto_discount: 0 },
    capabilities: { family: "sample", supports: { tool_calls: false, reasoning_effort: ["disabled"] },
      limits: { max_prompt_tokens: 8000, max_output_tokens: 3000 } },
  },
  {
    id: "picture", name: "Picture", version: "2026-01-01", model_picker_enabled: true,
    supported_endpoints: ["/v1/images/generations", "/v1/images/edits"],
    capabilities: { family: "sample", type: "image", supports: {} },
  },
]
const credentials = []
const requests = []
let missing = false
let admitted = true
const http = HttpClient.make((request, url) => Effect.sync(() => {
  assert.equal(request.method, "GET")
  assert.equal(request.headers["x-fixture"], "approved")
  requests.push(url.href)
  const response = url.href === baseURL + "/models"
    ? Response.json({ data: [...rows, {}, { ...rows[0], id: "disabled", policy: { state: "disabled" } }] })
    : missing ? new Response(null, { status: 404 })
    : Response.json({ auto: { tiers: [
      { id: "balanced", type: "auto", status: { enabled: true } },
      { id: "unavailable", type: "auto", status: { enabled: false } },
    ] } })
  return HttpClientResponse.fromWeb(request, response)
}))
const options = {
  CopilotModels, Effect, http, baseURL,
  current: () => admitted,
  authorize: ({ url }) => [baseURL + "/models", baseURL + "/meta"].includes(url),
  headers({ url }) { credentials.push(url); return { "x-fixture": "approved" } },
}
const client = copilot(options)
try {
  assert.equal(client.pending().id, "auto")
  assert.equal(requests.length, 0)
  stage = "catalog-models"
  const first = await client.refresh()
  assert.deepEqual([...first.models.keys()], ["gpt-6.1", "alternate", "picture"])
  assert.deepEqual(first.tiers, ["balanced"])
  assert.deepEqual(first.auto.variants.map(v => v.id), ["balanced"])
  assert.equal(first.auto.limit.input, 8000)
  assert.equal(first.auto.limit.output, 2000)
  assert.deepEqual(first.models.get("picture").capabilities.input, ["text", "image"])
  assert.equal(first.models.get("alternate").variants[0].id, "persistent")

  stage = "catalog-variants"
  const previous = { ...first.models.get("gpt-6.1"), variants: [{ id: "persistent" }] }
  missing = true
  const next = await client.refresh({ existing: [previous] })
  assert.deepEqual(next.models.get(previous.id).variants.map(v => v.id), ["high", "persistent"])
  assert.deepEqual(next.tiers, CopilotModels.standardTiers)
  assert.deepEqual(credentials, requests)
  assert.equal(requests.length, 4)

  stage = "catalog-revoked"
  const denied = copilot({ ...options, authorize: () => false })
  await assert.rejects(denied.refresh(), /unavailable/)
  denied.close()
  const stale = copilot({ ...options, headers() {
    admitted = false
    return { "x-fixture": "stale" }
  } })
  await assert.rejects(stale.refresh(), /unavailable/)
  stale.close()
  assert.equal(requests.length, 4)
  assert.equal(credentials.length, 4)
  console.log("complete")
} catch {
  console.log(stage)
  process.exitCode = 1
} finally {
  client.close()
}
