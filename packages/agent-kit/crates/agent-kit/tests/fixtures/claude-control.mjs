// Offline Claude Code control peer. There is no user message path.
import assert from "node:assert/strict"
import { createInterface } from "node:readline"
import { appendFileSync } from "node:fs"

const mode = process.argv[2]
assert.ok(process.argv.slice(3).includes("--no-session-persistence"))
const models = ["default", "one", "denied", "two"].map(value => ({
  value, displayName: value, description: "",
}))
let active
for await (const line of createInterface({ input: process.stdin })) {
  const { type, request, request_id } = JSON.parse(line)
  assert.equal(type, "control_request")
  appendFileSync("calls", request.subtype + (request.model ? " " + request.model : "") + "\n")
  const response = { subtype: "success", request_id }
  switch (request.subtype) {
    case "initialize":
      console.log(JSON.stringify({ type: "system", subtype: "init" }))
      response.response = {
        account: { tokenSource: "oauth" },
        models,
        claude_code_version: mode === "old" ? "2.1.248" : "2.1.257",
      }
      if (mode === "mismatch") response.request_id = "foreign"
      break
    case "set_model":
      active = request.model
      if (active === "denied") Object.assign(response, { subtype: "error", error: "excluded" })
      break
    case "apply_flag_settings":
      assert.deepEqual(request.settings, { effortLevel: active === "one" ? "high" : null })
      break
    case "get_context_usage":
      assert.equal(request.detail, "summary")
      if (mode === "interrupt" && active === "two") process.exit(0)
      response.response = { rawMaxTokens: active === "one" ? 200000 : 1000000 }
      break
    default:
      throw new Error("unexpected request")
  }
  console.log(JSON.stringify({ type: "control_response", response }))
}
