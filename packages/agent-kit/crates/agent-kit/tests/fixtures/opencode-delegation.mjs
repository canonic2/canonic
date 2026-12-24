// The embedded host supplies the only model endpoint. Scripts, tool
// names and arguments are fixed. Nothing from a model becomes source.
import { existsSync, writeFileSync } from "node:fs"

let launched = 0

function answer(delta, finish) {
  const chunk = (delta, finish_reason) => "data: " + JSON.stringify({
    id: "delegation", model: "sample", choices: [{ index: 0, delta, finish_reason }]
  }) + "\n\n"
  return new Response(chunk({ role: "assistant", ...delta }, null) + chunk({}, finish) + "data: [DONE]\n\n",
    { headers: { "content-type": "text/event-stream" } })
}

function invoke(id, name, task) {
  return answer({ tool_calls: [{
    index: 0, id, type: "function",
    function: { name, arguments: JSON.stringify(task) }
  }] }, "tool_calls")
}

const delegate = (id, task) => invoke(id, "subagent", task)

function worker(messages, content, tools) {
  const has = name => tools?.some(tool => tool.function.name === name)
  const done = content => answer({ content }, "stop")
  if (content.includes("worker-root-fixture")) {
    const result = messages.find(message => message.role === "tool")
    if (result) {
      const reply = JSON.stringify(result.content)
      return done(/\[\s*17\s*,\s*23\s*\]/.test(reply.replaceAll("\\n", "")) ? "worker-returned" : "wrong-result")
    }
    if (!has("execute") || has("structured_output")) return done("missing-execute")
    if (content.includes("worker-root-fixture-reuse")) {
      return invoke("run", "execute", {
        code: `
          const worker = await agent.start({agent:"general"})
          try {
            if (await worker.ask("remember-case") !== "first-returned") throw new Error("first")
            if ((await worker.jobs()).length !== 0) throw new Error("jobs")
            await worker.stop()
            const shape = await worker.ask("shape-case", {schema: {type:"array",items:{type:"integer"}}})
            const once = await llm("separate-case", {system:"stateless-system"})
            if (once !== "independent") throw new Error("model")
            return shape
          } finally {
            await worker.close()
            await worker.close()
          }
        `
      })
    }
    return invoke("run", "execute", {
      code: 'return await agent("shape-case", { agent: "general", schema: { type: "array", items: { type: "integer" } } })'
    })
  }
  if (content.includes("remember-case")) {
    if (!content.includes("shape-case")) return done(has("structured_output") ? "unexpected-output" : "first-returned")
    if (!messages.some(m => m.role === "assistant" && JSON.stringify(m).includes("first-returned"))) return done("lost-history")
  }
  if (!has("structured_output") || messages.some(m => m.role === "tool")) return done("missing-output")
  return invoke("complete", "structured_output", { value: [17, 23] })
}

// The only blocked request belongs to the leaf. A fresh process sees
// the marker created by the Rust host after dropping the original job.
function nested(messages, content) {
  const done = text => answer({ content: text }, "stop")
  if (content.includes("nested-leaf")) {
    if (existsSync(new URL("./restart", import.meta.url))) return done("leaf-finished")
    writeFileSync(new URL("./waiting", import.meta.url), "")
    return new Promise(() => {})
  }
  const dispatched = messages.some(m => m.role === "tool")
  if (content.includes("nested-middle")) {
    if (JSON.stringify(messages).includes("leaf-finished")) return done("second-report")
    if (dispatched) return done("first-report")
    return delegate("inner", { agent: "explore", description: "Check nested sample", prompt: "nested-leaf" })
  }
  if (dispatched) return done("parent-finished")
  return delegate("outer", { agent: "general", description: "Check outer sample", prompt: "nested-middle" })
}

export default async function fetch(input, init) {
  const request = new Request(input, init)
  const denied = () => new Response(null, { status: 400 })
  if (request.url !== "https://model.invalid/v1/chat/completions" || request.method !== "POST" ||
      request.headers.get("authorization") !== "Bearer offline") return denied()
  const { messages, model, tools, stream } = await request.json()
  if (!["sample", "review"].includes(model)) return denied()
  const content = JSON.stringify(messages.filter(m => m.role === "user").map(m => m.content))
  if (model === "sample" && content.includes("separate-case")) {
    if (tools?.length || messages.length !== 2 || messages[0].role !== "system" ||
        !JSON.stringify(messages[0].content).includes("stateless-system") ||
        messages[1].role !== "user" || /worker-root-fixture|remember-case|shape-case/.test(content)) return denied()
    const message = { role: "assistant", content: "independent" }
    if (stream) return answer(message, "stop")
    return Response.json({ id: "single", model, object: "chat.completion", created: 1,
      choices: [{ index: 0, message, finish_reason: "stop" }],
      usage: { prompt_tokens: 3, completion_tokens: 1, total_tokens: 4 } })
  }
  if (!stream) return denied()
  if (model === "sample" && content.includes("watch-event-fixture")) {
    if (content.includes("External MCP event")) return answer({ content: "event handled" }, "stop")
    if (messages.some(message => message.role === "tool")) return answer({ content: "watch handled" }, "stop")
    return invoke("watch", "execute", {
      code: 'return await tools.automation.create({name:"Watch",trigger:{type:"event",server:"fixture",event:"updated",args:{key:"docs"}},action:{type:"prompt",prompt:"review changes"}})'
    })
  }
  if (model === "sample" && content.includes("search-window-fixture")) {
    if (messages.some(message => message.role === "tool")) return answer({ content: "search complete" }, "stop")
    return invoke("lookup", "execute", {
      code: [
        'const hits = await tools.opencode.session.search({sessionID,query:"orchard ever*",sort:"recent",since:"2000-01-01"})',
        'if (!hits.items.length) return hits.partial ? "partial" : "empty"',
        'const hit = hits.items[0].matches[0]',
        'const page = await tools.opencode.session.read({sessionID,messageID:hit.messageID,limit:1})',
        'return [hit.messageID,hit.type,hit.time,hit.snippet,page.messages[0].text]'
      ].join("\n")
    })
  }
  if (model === "sample" && content.includes("side-parent-case")) {
    const side = tools?.some(tool => tool.function.name === "handoff")
    if (!side) return answer({ content: "main answer" }, "stop")
    if (!content.includes("side-first-case")) return denied()
    if (content.includes("side-follow-case") && !messages.some(m => m.role === "tool")) {
      return invoke("relay", "handoff", { message: "reviewed side suggestion" })
    }
    return answer({ content: "side answer" }, "stop")
  }
  if (model === "sample" && content.includes("program-input-fixture")) {
    if (messages.some(message => message.role === "tool")) return answer({ content: "program done" }, "stop")
    return invoke("script", "execute", {
      code: [
        "// @input: sample <<'END'", "literal ${1+1}", "END",
        'console.log("probe-log")',
        'const response = await fetch("opencode:///api/agent")',
        'const roles = await response.json()',
        'const input = file("lazy-input.txt")',
        'const selection = input.slice(1, -1).slice(-3)',
        'const output = file("lazy-output.txt")',
        'await input.write("0123456")',
        'const written = await output.write(selection)',
        'const added = await output.append(output)',
        'const saved = await output.text()',
        'await output.delete()',
        'await input.delete()',
        'const missing = !(await output.exists())',
        'return [sessionID,inputs.sample,response.status,roles.data.some(role => role.id === "plan"),written,added,saved,missing]'
      ].join("\n")
    })
  }
  if (model === "sample" && /worker-root-fixture|shape-case|remember-case/.test(content)) return worker(messages, content, tools)
  if (/nested-(parent|middle|leaf)/.test(content)) return nested(messages, content)
  if (!content.includes("delegate-case-one")) {
    if (model === "review" && content.includes("child-case-two")) return answer({ content: "result-bravo" }, "stop")
    if (model === "sample" && content.includes("child-case-one")) return answer({ content: "result-alpha" }, "stop")
    return denied()
  }
  const follow = content.match(/delegate-case-two (ses[a-zA-Z0-9_-]+)/)
  const round = follow ? 2 : 1
  if (round <= launched) return answer({ content: "accepted" }, "stop")
  const tool = tools?.find(t => t.function.name === "subagent")
  if (!tool || !tool.function.parameters.properties.sessionID) return denied()
  const task = { agent: "general", description: "Check selected sample", prompt: follow ? "child-case-two" : "child-case-one" }
  if (follow) {
    task.sessionID = follow[1]
    task.agent = "explore"
    task.model = "offline/review"
  }
  launched = round
  return delegate("delegate_" + round, task)
}
