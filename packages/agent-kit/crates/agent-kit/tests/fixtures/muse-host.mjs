// Synthetic MSP child. No network, provider executable, user state or credentials.
import { createInterface } from "node:readline"
import { writeFileSync } from "node:fs"
import { join } from "node:path"

const behavior = process.argv[2]
const mark = name => writeFileSync(join(process.cwd(), name), "observed")
const send = frame => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...frame }) + "\n")
if (process.env.META_API_KEY || process.env.MUSE_NO_AUTO_UPDATE !== "1") process.exit(2)
const lines = createInterface({ input: process.stdin })
let initialized = false
for await (const line of lines) {
  const { method, id, params } = JSON.parse(line)
  if (method === "initialize") {
    if (behavior === "exit") {
      process.stderr.write("private fixture diagnostic\n")
      process.exit(7)
    }
    if (behavior === "silent") continue
    const grantedCapabilities = params.capabilities.requestedCapabilities
    send({ id, result: { grantedCapabilities, schema: {
      version: behavior === "schema" ? 2 : 1, fingerprint: "sha256:" + "a".repeat(64)
    } } })
  } else if (method === "initialized") {
    initialized = true
  } else if (!initialized) {
    process.exit(3)
  } else if (method === "session/start" || method === "session/resume") {
    if (params.config && params.config.mcpServers?.acme?.mode !== "optional") process.exit(4)
    if (params.permissionProfile !== ":ask-me") process.exit(5)
    const sessionId = behavior === "wrong" ? "foreign" : params.sessionId
    const history = behavior === "gap" ? { noneReason: "projectionUnavailable" } : {}
    send({ id, result: { session: { sessionId, approvalMode: { mode: params.approvalMode } }, history } })
  } else if (method === "session/setApprovalMode") {
    mark("mode")
    send({ id, result: { commandId: params.commandId, status: "accepted",
      effectiveMode: { mode: behavior === "mismatch" ? "allowAll" : params.mode } } })
  } else process.exit(6)
}
mark("closed")
