// Synthetic provider for ACP, CLI and server processes in a disposable VM. Never relay
// a request, persist a body or print a model input.
import { randomUUID } from "node:crypto"
import { createServer } from "node:http"
import { createInterface } from "node:readline"

const control = createInterface({ input: process.stdin })

const token = randomUUID()
const png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="

function resources(content) {
  return ["example://notes/item", "inline-payload", "local-payload", "editor-payload",
    "[missing](file://", "missing.txt)", "[spec](https://example.invalid/spec)"]
    .every(value => content.includes(value))
}

// Fixed tool requests for private ACP projects. The input only selects
// among these cases. No caller-supplied path, program or payload is used.
function interaction(messages, tools) {
  const steps = ["once", "reject", "always", "saved", "form"]
  const index = messages.findLastIndex(m => m.role === "user" &&
    steps.some(key => JSON.stringify(m.content).includes("acp-review-" + key)))
  if (index === -1) return
  const key = steps.find(key => JSON.stringify(messages[index].content).includes("acp-review-" + key))
  const id = "review_" + key
  const result = messages.slice(index + 1).find(m => m.role === "tool" && m.tool_call_id === id)
  if (result) {
    if (key === "form") {
      const text = JSON.stringify(result.content)
      if (!["custom-first", "blue", "custom-second"].every(word => text.includes(word))) return
    }
    return { content: "review complete" }
  }
  const name = key === "form" ? "question" : "write"
  if (!tools?.some(tool => tool.function?.name === name)) return
  const args = key === "form" ? { questions: [
    { header: "One", question: "Which direction?", options: [
      { label: "north", description: "First" }, { label: "south", description: "Second" }
    ] },
    { header: "Many", question: "Which colors?", multiple: true, options: [
      { label: "blue", description: "First" }, { label: "red", description: "Second" }
    ] }
  ] } : { path: key + ".txt", content: "approved example\n" }
  return { tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: JSON.stringify(args) } }] }
}

// Each fresh context carries one fixed marker. A background report may
// restart the receiving session after its initial answer.
function family(text, messages, tools) {
  const parent = text.includes("acp-tree-root")
  const branch = text.includes("acp-tree-branch")
  if (!parent && !branch) {
    if (text.includes("acp-tree-leaf")) return { content: "leaf reply" }
    return
  }
  const id = parent ? "root_step" : "branch_step"
  if (messages.some(message => message.role === "tool" && message.tool_call_id === id)) {
    return { content: parent ? "root reply" : "branch reply" }
  }
  const name = "subagent"
  if (!tools?.some(tool => tool.function?.name === name)) return
  const args = {
    agent: "general", description: parent ? "Review child example" : "Review nested example",
    prompt: parent ? "acp-tree-branch" : "acp-tree-leaf",
  }
  return { tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: JSON.stringify(args) } }] }
}

// Only the explicitly reviewed local MCP endpoint receives this header.
// A provider credential on this path would be a routing error.
const generations = new Map([["first", randomUUID()], ["second", randomUUID()]])
async function mcp(request, response) {
  const reject = status => response.writeHead(status).end()
  const generation = request.headers["x-example-generation"]
  const session = generations.get(generation)
  if (!session || request.headers.authorization) return reject(403)
  if (request.method === "GET") return reject(405)
  if (request.method === "DELETE") return reject(request.headers["mcp-session-id"] === session ? 204 : 400)
  if (request.method !== "POST") return reject(405)
  const chunks = []
  let size = 0
  for await (const chunk of request) {
    size += chunk.length
    if (size > 65536) return reject(413)
    chunks.push(chunk)
  }
  const { jsonrpc, id, method, params } = JSON.parse(Buffer.concat(chunks).toString())
  if (jsonrpc !== "2.0") return reject(400)
  if (method !== "initialize" && request.headers["mcp-session-id"] !== session) return reject(409)
  if (id == null) return reject(202)
  let result
  if (method === "initialize") {
    result = { protocolVersion: params.protocolVersion, capabilities: { tools: {} },
      serverInfo: { name: "fixture", version: "1.0.0" } }
  } else if (method === "ping") result = {}
  else if (method === "tools/list") {
    result = { tools: [{ name: "lookup", description: "Read the test generation",
      inputSchema: { type: "object", properties: {}, additionalProperties: false } }] }
  } else if (method === "tools/call" && params.name === "lookup") {
    result = { content: [{ type: "text", text: "transport " + generation }] }
  }
  const payload = result ? { result } : { error: { code: -32601, message: "Unknown method" } }
  response.writeHead(200, { "content-type": "application/json", "mcp-session-id": session })
  response.end(JSON.stringify({ jsonrpc, id, ...payload }))
}

const server = createServer(async (request, response) => {
  const reject = status => response.writeHead(status).end()
  if (request.url === "/mcp") return mcp(request, response).catch(() => reject(400))
  const primary = request.headers.authorization === "Bearer " + token
  const alternate = request.headers.authorization === "Bearer " + token + "-next"
  if (request.method !== "POST" || request.url !== "/v1/chat/completions" ||
      !(primary || alternate)) return reject(403)
  try {
    const chunks = []
    let size = 0
    for await (const chunk of request) {
      size += chunk.length
      if (size > 1_048_576) return reject(413)
      chunks.push(chunk)
    }
    const { model, stream, messages, tools, fixture_variant } = JSON.parse(Buffer.concat(chunks).toString())
    if (!stream || !Array.isArray(messages)) return reject(400)
    const text = JSON.stringify(messages)
    if (text.includes("acp-client-only")) return reject(400)
    const content = messages.findLast(message => message.role === "user")?.content ?? ""
    const last = JSON.stringify(content)
    let answer
    let review
    const effort = request.headers["x-fixture-effort"]
    if (last.includes("acp-model-deep")) {
      if (!primary || model !== "alternate" || effort !== "deep" || fixture_variant !== "deep") return reject(422)
      answer = "variant selected"
    }
    else if (model !== "sample" || effort !== undefined || fixture_variant !== undefined) return reject(400)
    else if (last.includes("acp-model-reset") && primary) answer = "default restored"
    else if (primary && last.includes("acp-compact-resume")) {
      if (!text.includes("Preserve the scoped note.")) return reject(422)
      answer = "note restored"
    }
    else if (primary && last.includes("## Objective") && last.includes("## Decisions")) {
      if (!text.includes("acp-compact-start")) return reject(422)
      answer = "## Objective\nPreserve the scoped note."
    }
    else if (primary && last.includes("acp-compact-start")) answer = "note accepted"
    else if (primary && text.includes("check-note-template command-argument")) {
      if (!text.includes("server-only-note-data") || !text.includes("inline-note-data")) return reject(422)
      answer = "command inputs confirmed"
    }
    else if (last.includes("account-check")) answer = alternate ? "alternate selected" : "primary selected"
    else if (!primary) return reject(403)
    else if (text.includes("server-watch-fixture")) {
      if (text.includes("External MCP event")) answer = "event handled"
      else if (messages.some(message => message.role === "tool")) answer = "watch handled"
      else {
        if (!tools?.some(tool => tool.function?.name === "execute")) return reject(422)
        const code = 'return await tools.automation.create({name:"Watch",trigger:{type:"event",server:"fixture",event:"updated",args:{key:"docs"}},action:{type:"prompt",prompt:"review changes"}})'
        review = { tool_calls: [{ index: 0, id: "watch", type: "function",
          function: { name: "execute", arguments: JSON.stringify({ code }) } }] }
      }
    }
    else if (text.includes("acp-tree-")) {
      review = family(text, messages, tools)
      if (!review) return reject(422)
    }
    else if (last.includes("acp-mcp-observe")) {
      const names = new Set(tools?.map(tool => tool.function?.name))
      if (!names.has("write") || names.has("execute")) return reject(422)
      const shared = names.has("shared_internal")
      const unique = names.has("unique_internal")
      answer = names.has("remote_lookup") ? "remote"
        : shared && unique ? "both" : shared ? "shared" : unique ? "unique" : "neither"
    }
    else if (last.includes("acp-http-")) {
      const generation = [...generations.keys()].find(value => last.includes("acp-http-" + value))
      const name = "remote_lookup"
      if (!generation || !tools?.some(tool => tool.function?.name === name)) return reject(422)
      const id = "http_" + generation
      const result = messages.find(message => message.role === "tool" && message.tool_call_id === id)
      if (result) {
        if (!JSON.stringify(result.content).includes("transport " + generation)) return reject(422)
        answer = "verified " + generation
      } else {
        review = { tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: "{}" } }] }
      }
    }
    else if (text.includes("acp-review-")) {
      review = interaction(messages, tools)
      if (!review) return reject(400)
    }
    else if (last.includes("acp-resources") && resources(last)) answer = "resources delivered"
    else if (/acp-(inline|file|linked|blob|inferred)-picture/.test(text)) {
      const pictures = messages.filter(m => m.role === "user" && Array.isArray(m.content))
        .flatMap(m => m.content).filter(part => part.type === "image_url")
      if (pictures.length !== 1) return reject(422)
      if (pictures[0].image_url?.url !== png) return reject(415)
      answer = "image delivered"
    }
    else if (last.includes("acp-verify-history")) {
      if (!messages.slice(0, -1).some(m => JSON.stringify(m.content).includes("command-template   detail\\n    second"))) return reject(422)
      if (text.includes("shadowed-payload")) return reject(409)
      answer = "command confirmed"
    }
    else if (text.includes("command-template   detail\\n    second") && !text.includes("shadowed-payload")) answer = "command expanded"
    else if (text.includes("explain") && text.includes("skill-payload")) answer = "skill attached"
    else if (last.includes("/acp-unknown extra")) answer = "plain prompt"
    else if (last.includes("cli-followup") && text.includes("--cli-fixture") &&
        text.includes("first answer")) answer = "continued answer"
    else if (last.includes("--cli-fixture")) answer = "first answer"
    else if (last.includes("acp-redirect")) {
      if (!text.includes("acp-hold") || !last.includes("reviewed-detail")) return reject(422)
      answer = "redirected"
    }
    else if (last.includes("acp-hold")) answer = "holding"
    else if (last.includes("acp-finish")) answer = "resumed reply"
    else if (last.includes("acp-pause")) answer = "waiting"
    else if (text.includes("acp-start") && text.includes("acp-context") &&
             text.includes("acp-project-instruction")) answer = "scoped reply"
    else return reject(400)
    response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" })
    const send = (delta, finish_reason, usage) => {
      const frame = { id: "fixture", model, choices: [{ index: 0, delta, finish_reason }], usage }
      response.write("data: " + JSON.stringify(frame) + "\n\n")
    }
    send({ role: "assistant", ...(review ?? { content: answer }) }, null)
    if (review?.tool_calls) {
      send({}, "tool_calls", { prompt_tokens: 12, completion_tokens: 2, total_tokens: 14 })
      return response.end("data: [DONE]\n\n")
    }
    if (answer === "holding") {
      // The host releases this response only after the ACP receipt.
      const line = await new Promise(resolve => control.once("line", resolve))
      if (line !== "release") return response.destroy()
      process.stdout.write(JSON.stringify({ released: true }) + "\n")
      if (response.destroyed) return
    }
    if (answer === "waiting") {
      // The ACP client cancels on the first assistant update.
      const timer = setTimeout(() => response.destroy(), 30000)
      timer.unref()
      response.on("close", () => clearTimeout(timer))
      return
    }
    send({}, "stop", { prompt_tokens: 17, completion_tokens: 3, total_tokens: 20 })
    response.end("data: [DONE]\n\n")
  } catch {
    if (response.headersSent) response.destroy()
    else reject(400)
  }
})
server.listen(0, "127.0.0.1", () => {
  process.stdout.write(JSON.stringify({ port: server.address().port, token }) + "\n")
})
process.stdin.resume()
process.stdin.on("end", () => {
  server.close()
  server.closeAllConnections()
})
