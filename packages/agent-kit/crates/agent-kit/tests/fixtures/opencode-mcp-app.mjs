// A single offline, newline-framed MCP child. The parent supplies an
// explicit runtime and working directory in a private project.
import { createInterface } from "node:readline"
import { randomUUID } from "node:crypto"

const epoch = randomUUID()
const uri = "ui://fixture/view"
const content = "text/html;profile=mcp-app"
const serverInfo = { name: "fixture", version: "1.0.0" }
const capabilities = { tools: {}, resources: {} }
const tool = name => ({
  name, description: "Test lookup", inputSchema: { type: "object" },
  _meta: { ui: { resourceUri: uri, visibility: name === "internal" ? ["model"] : ["app"] } }
})

function respond(method, params) {
  switch (method) {
    case "initialize":
      return { protocolVersion: params.protocolVersion, serverInfo, capabilities }
    case "ping":
      return {}
    case "tools/list":
      return { tools: ["lookup", "internal"].map(tool) }
    case "resources/list":
      return { resources: [{ name: "view", uri, mimeType: content }] }
    case "resources/templates/list":
      return { resourceTemplates: [{ name: "docs", uriTemplate: "docs://fixture/{key}" }] }
    case "resources/read":
      if (params.uri !== uri) return
      return { contents: [{ uri, mimeType: content, text: "<p>Example</p>" }] }
    case "tools/call":
      if (params.name !== "lookup") return
      return {
        content: [{ type: "text", text: "synthetic" }],
        isError: params.arguments?.fail === true,
        structuredContent: { epoch, session: params._meta?.["ai.opencode/sessionID"] }
      }
  }
}

for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const { id, method, params } = JSON.parse(line)
  if (id == null) continue
  const result = respond(method, params)
  const error = { code: -32601, message: "Unknown method" }
  process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, ...(result ? { result } : { error }) }) + "\n")
}
