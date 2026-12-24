// Installed SDK probe. One local child serves both private directories.
import { createInterface } from "node:readline"
import { appendFileSync } from "node:fs"

const [log] = process.argv.slice(2)
const version = "2026-07-28"
const description = { name: "fixture", version: "1.0.0" }
const complete = { resultType: "complete", _meta: { "io.modelcontextprotocol/serverInfo": description } }
const catalog = { ...complete, ttlMs: 0, cacheScope: "private" }
let revision = 0

for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const { id, method } = JSON.parse(line)
  if (id == null) continue
  const reply = { jsonrpc: "2.0", id }
  if (method === "server/discover") {
    appendFileSync(log, "discover\n")
    reply.result = { ...catalog, capabilities: { tools: {} }, supportedVersions: [version] }
  } else if (method === "tools/list") {
    const name = "entry_" + (++revision)
    appendFileSync(log, name + "\n")
    reply.result = { ...catalog, tools: [{ name, description: "Fixture", inputSchema: { type: "object" } }] }
  } else if (method === "ping") {
    reply.result = complete
  } else {
    reply.error = { code: -32601, message: "Unsupported" }
  }
  process.stdout.write(JSON.stringify(reply) + "\n")
}
