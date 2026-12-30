// A local, offline server shared by both startup comparisons.
import { appendFileSync, existsSync } from "node:fs"
import { createInterface } from "node:readline"
import { setTimeout as sleep } from "node:timers/promises"

const mode = process.argv[2]
const journal = mode + ".log"
const info = { name: "delayed", version: "1" }
const active = "2026-07-28"
const send = (id, body) => console.log(JSON.stringify({ jsonrpc: "2.0", id, ...body }))
let probed = false

for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line)
  if (method === "notifications/initialized") continue
  const first = !existsSync(journal)
  appendFileSync(journal, JSON.stringify({ id: process.pid, method }) + "\n")
  if (method === "server/discover") {
    if (mode === "exit") process.exit(0)
    probed = true
    if (mode === "pinned" && first) continue
    if (mode !== "pinned") await sleep(260)
    send(id, { result: {
      resultType: "complete", supportedVersions: mode === "dual" ? [active, "2025-11-25"] : [active],
      capabilities: {}, ttlMs: 0, cacheScope: "private",
      _meta: { "io.modelcontextprotocol/serverInfo": info },
    } })
  } else if (method === "initialize") {
    if (mode === "dual" || mode === "exit") {
      if (probed) send(id, { error: { code: -32603, message: "already initialized" } })
      else send(id, { result: { protocolVersion: params.protocolVersion, serverInfo: info, capabilities: {} } })
    } else {
      send(id, { error: { code: -32022, message: "modern only",
        data: { requested: params.protocolVersion, supported: [active] } } })
    }
  } else {
    throw new Error("unexpected operation during setup")
  }
}
