// Replay one listing in the installed discovery and projection code.
// No network or credential lookup is involved.
import { Effect } from "effect"
import { HttpClientResponse } from "effect/http"
import { applyDiscoveredModels, fetchModels, listURL } from "@opencode/core/plugin/provider/discovery"

export async function compare({ data, known }) {
  const client = {
    execute: request => Effect.succeed(HttpClientResponse.fromWeb(request, Response.json({ data }))),
  }
  const source = { format: "litellm" }
  const baseURL = new URL("https://example.com/proxy/v1")
  const url = listURL(source, baseURL)
  const app = { name: "fixture", version: "1", channel: "test" }
  const entries = await Effect.runPromise(fetchModels(client, { source, baseURL, url }, {}, app))
  const provider = { id: "test", package: "@opencode/ai/providers/openai-compatible" }
  const records = new Map([
    [provider.id, { provider, models: new Map() }],
    [known.providerID, { models: new Map([[known.id, known]]) }],
  ])
  const editor = {
    get: id => records.get(id),
    models: { update(id, key, apply) {
      const value = { providerID: id, id: key, type: "chat", limit: {}, cost: [], variants: [] }
      apply(value)
      records.get(id).models.set(key, value)
    } },
  }
  applyDiscoveredModels(editor, provider.id, entries, { configured: new Set(), package: provider.package })
  return { url, models: [...records.get(provider.id).models.values()] }
}
