// Isolated stdio MCP fixture for the offline installed-provider check.
// Mark only completed discovery. Never write the peer's request data.
import { writeFileSync } from "node:fs"
import { createInterface } from "node:readline"

let ready = false
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line)
  if (id === undefined) continue
  let result
  if (method === "initialize") {
    result = {
      protocolVersion: params.protocolVersion,
      capabilities: { tools: {} },
      serverInfo: { name: "acme", version: "1" },
    }
    ready = true
  } else if (method === "tools/list" && ready) {
    result = { tools: [] }
    writeFileSync(new URL("./discovered", import.meta.url), "listed", { mode: 0o600 })
  } else if (method === "ping") {
    result = {}
  } else {
    console.log(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32601, message: "Unsupported" } }))
    continue
  }
  console.log(JSON.stringify({ jsonrpc: "2.0", id, result }))
}
