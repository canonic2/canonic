// Run only on the private CI loopback server. Keep all URLs, headers,
// tool replies and error objects inside the child.
import { connectClientMcp } from "@opencode/client/mcp"
import { attachWithTicket } from "./client.mjs"

let stage = "input"
function check(value) {
  if (!value) throw Error()
}

async function exercise() {
  const { origin, directory, sessionID, authorization } = JSON.parse(await Bun.stdin.text())
  const base = new URL(origin)
  check(base.protocol === "http:" && base.hostname === "127.0.0.1" && base.port && base.origin === origin)
  check(directory === process.cwd())
  const name = "fixture"
  const endpoint = new URL("/api/experimental/mcp/fixture/app/call", base)
  endpoint.searchParams.set("location[directory]", directory)
  const call = value => fetch(endpoint, {
    method: "POST", headers: { authorization, "content-type": "application/json" },
    body: JSON.stringify({ sessionID, name: "lookup", arguments: { value } }),
    redirect: "error", signal: AbortSignal.timeout(3000)
  })
  async function issue({ url, method, headers }) {
    check(new URL(url).origin === origin)
    const reply = await fetch(url, {
      method, headers: { ...headers, authorization }, redirect: "error",
      signal: AbortSignal.timeout(5000)
    })
    check(reply.ok)
    return reply.json()
  }
  async function waitFor(status) {
    const deadline = performance.now() + 6000
    while (performance.now() < deadline) {
      const response = await call("approved")
      const result = await response.json()
      if (response.status === status) return result
      check(response.status === (status === 200 ? 403 : 200))
      await Bun.sleep(50)
    }
    throw Error()
  }

  for (const epoch of ["first", "second"]) {
    stage = "issuance"
    let opens = 0
    const effects = []
    const client = await attachWithTicket({
      connectClientMcp, url: origin, directory, name, capacity: 1, current: () => true,
      open(url) {
        check(++opens === 1 && url.searchParams.has("ticket"))
        return new WebSocket(url.href)
      },
      review: call => call.sessionID === sessionID && call.directory === directory &&
        call.tool === "lookup" && call.server === name && call.arguments.value === "approved",
      tools: [{
        name: "lookup", description: "Check a value",
        inputSchema: { properties: { value: { type: "string" } }, required: ["value"] },
        handler({ value }) {
          effects.push(value)
          return { content: [{ type: "text", text: epoch }] }
        }
      }]
    }, issue)
    try {
      stage = "discovery"
      const result = await waitFor(200)
      stage = "tool"
      check(result.location.directory === directory && result.data.content[0].text === epoch)
      check(!result.data.isError && opens === 1 && !client.signal.aborted)
      stage = "refusal"
      const denied = await call("rejected")
      check(denied.ok && (await denied.json()).data.isError && effects.length === 1)
    } finally {
      await client.close()
    }
    stage = "disconnect"
    await waitFor(403)
    check(effects.length === 1 && client.signal.aborted)
  }
}

try {
  await exercise()
  console.log("complete")
} catch {
  console.log(stage)
  process.exitCode = 1
}
