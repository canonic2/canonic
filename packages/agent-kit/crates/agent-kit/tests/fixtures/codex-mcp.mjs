import { createInterface } from "node:readline"

// One read-only registration. No filesystem, network or external accounts.
const uri = "acme://guide"
const capabilities = { tools: {}, resources: {} }
const serverInfo = { name: "acme", version: "1.0.0" }
const metadata = { "io.modelcontextprotocol/serverInfo": serverInfo }
let modern = false
for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const { id, method, params } = JSON.parse(line)
  if (id === undefined) continue
  const send = body => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, ...body }) + "\n")
  const reply = result => send({
    result: modern ? { resultType: "complete", _meta: metadata, ...result } : result
  })
  switch (method) {
    case "initialize":
      modern = false
      reply({ protocolVersion: params.protocolVersion, capabilities, serverInfo })
      break
    case "server/discover":
      modern = true
      reply({ supportedVersions: ["2026-07-28"], capabilities, ttlMs: 0, cacheScope: "private" })
      break
    case "ping":
      reply({})
      break
    case "tools/list":
      reply({ tools: [{ name: "echo", description: "Echo a label", inputSchema: {
        type: "object", properties: { label: { type: "string" } }, required: ["label"]
      } }] })
      break
    case "resources/list":
      reply({ resources: [{ name: "Guide", uri }] })
      break
    case "resources/templates/list":
      reply({ resourceTemplates: [] })
      break
    case "resources/read":
      reply({ contents: params.uri === uri ? [{ uri, text: "Acme guide" }] : [] })
      break
    case "tools/call":
      if (params.name !== "echo") throw new Error("Unexpected tool")
      reply({ content: [{ type: "text", text: params.arguments.label }] })
      break
    default:
      send({ error: { code: -32601, message: "Unknown method" } })
  }
}
