// Exercise only the synthetic provider. No SDK or model installation required.
import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { once } from "node:events"
import { createInterface } from "node:readline"
import { test } from "node:test"
import { fileURLToPath } from "node:url"

test("the private model checks authority and prompt audiences and can stop mid-response", { timeout: 20000 }, async t => {
  const script = fileURLToPath(new URL("fixtures/opencode-model.mjs", import.meta.url))
  const child = spawn(process.execPath, [script], { env: {}, stdio: ["pipe", "pipe", "ignore"] })
  t.after(() => child.kill())
  const exit = once(child, "exit")
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
  const { token, port } = JSON.parse((await lines.next()).value)
  const url = "http://127.0.0.1:" + port + "/v1/chat/completions"
  const send = (content, auth = token, signal, tools, replies = []) => fetch(url, {
    method: "POST", headers: { authorization: "Bearer " + auth }, signal,
    body: JSON.stringify({
      model: "sample", stream: true,
      tools, messages: [{ role: "system", content: "acp-project-instruction" }, { role: "user", content }, ...replies]
    })
  })
  assert.equal((await send("acp-start", "wrong")).status, 403)
  assert.equal((await send("acp-start")).status, 400)
  assert.equal((await send("acp-start acp-context acp-client-only")).status, 400)
  const normal = await (await send("acp-start acp-context")).text()
  assert.match(normal, /scoped reply/)
  assert.match(normal, /"total_tokens":20/)
  const links = "acp-resources example://notes/item inline-payload local-payload editor-payload " +
    "[missing](file:///missing.txt) [spec](https://example.invalid/spec)"
  for (const item of ["editor-payload", "inline-payload", "local-payload", "missing.txt)", "[spec]"]) {
    assert.equal((await send(links.replace(item, ""))).status, 400)
  }
  assert.match(await (await send(links)).text(), /resources delivered/)
  const image = { type: "image_url", image_url: { url: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=" } }
  const label = { type: "text", text: "acp-linked-picture" }
  assert.equal((await send([label, { type: "text", text: image.image_url.url }])).status, 422)
  assert.equal((await send([label, image, image])).status, 422)
  assert.equal((await send([label, { type: "image_url", image_url: { url: "other" } }])).status, 415)
  assert.match(await (await send([label, image])).text(), /image delivered/)
  const expanded = "command-template   detail\n    second"
  assert.equal((await send("command-template detail")).status, 400)
  assert.equal((await send("shadowed-payload " + expanded)).status, 400)
  assert.match(await (await send(expanded)).text(), /command expanded/)
  assert.equal((await send("acp-verify-history")).status, 422)
  const confirm = prior => send(prior, token, undefined, [], [{ role: "user", content: "acp-verify-history" }])
  assert.equal((await confirm(expanded + " shadowed-payload")).status, 409)
  assert.match(await (await confirm(expanded)).text(), /command confirmed/)
  assert.equal((await send("/example-notes explain")).status, 400)
  assert.match(await (await send("/example-notes explain skill-payload")).text(), /skill attached/)
  assert.match(await (await send("/acp-unknown extra")).text(), /plain prompt/)
  const selection = (model, content, header, body) => fetch(url, {
    method: "POST", headers: { authorization: "Bearer " + token, ...(header && { "x-fixture-effort": header }) },
    body: JSON.stringify({ model, stream: true, fixture_variant: body, messages: [{ role: "user", content }] })
  })
  for (const [model, header, body] of [
    ["sample", "deep", "deep"], ["alternate", undefined, "deep"], ["alternate", "deep", undefined]
  ]) {
    assert.equal((await selection(model, "acp-model-deep", header, body)).status, 422)
  }
  assert.match(await (await selection("alternate", "acp-model-deep", "deep", "deep")).text(), /variant selected/)
  assert.equal((await selection("sample", "acp-model-reset", "deep", "deep")).status, 400)
  assert.match(await (await send("acp-model-reset")).text(), /default restored/)
  const summarize = "## Objective\n## Decisions"
  assert.equal((await send(summarize)).status, 422)
  assert.match(await (await send("acp-compact-start", token, undefined, [], [
    { role: "user", content: summarize }
  ])).text(), /Preserve the scoped note/)
  assert.equal((await send("acp-compact-resume")).status, 422)
  assert.match(await (await send("Preserve the scoped note.", token, undefined, [], [
    { role: "user", content: "acp-compact-resume" }
  ])).text(), /note restored/)
  const review = (label, name, results) => send("acp-review-" + label, token, undefined,
    [{ type: "function", function: { name } }], results)
  assert.equal((await review("once", "question")).status, 400)
  for (const [label, tool] of [["once", "write"], ["form", "question"]]) {
    const stream = await (await review(label, tool)).text()
    const frame = JSON.parse(stream.split("\n")[0].slice(6))
    const [call] = frame.choices[0].delta.tool_calls
    assert.equal(call.id, "review_" + label)
    assert.equal(call.function.name, tool)
    const args = JSON.parse(call.function.arguments)
    if (tool === "write") assert.equal(args.path, "once.txt")
    else assert.equal(args.questions[1].multiple, true)
    assert.match(stream, /"finish_reason":"tool_calls"/)
  }
  const answer = content => review("form", "question", [{ role: "tool", tool_call_id: "review_form", content }])
  assert.equal((await answer("north blue")).status, 400)
  assert.match(await (await answer("custom-first blue custom-second")).text(), /review complete/)
  const endpoint = new URL("/mcp", url)
  const rpc = (method, generation, session, extra = {}) => fetch(endpoint, {
    method: "POST",
    headers: { "x-example-generation": generation, ...(session && { "mcp-session-id": session }), ...extra },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params: { protocolVersion: "2025-06-18", name: "lookup" } }),
  })
  assert.equal((await rpc("initialize", "unknown")).status, 403)
  assert.equal((await rpc("initialize", "first", null, { authorization: "Bearer fixture" })).status, 403)
  const init = await rpc("initialize", "first")
  const session = init.headers.get("mcp-session-id")
  assert.ok(session)
  assert.equal((await init.json()).result.protocolVersion, "2025-06-18")
  assert.equal((await rpc("tools/list", "second", session)).status, 409)
  const tools = (await (await rpc("tools/list", "first", session)).json()).result.tools
  assert.equal(tools[0].name, "lookup")
  const value = (await (await rpc("tools/call", "first", session)).json()).result.content[0].text
  assert.equal(value, "transport first")
  const offered = [{ type: "function", function: { name: "remote_lookup" } }]
  const ask = await send("acp-http-first", token, undefined, offered)
  const tool = JSON.parse((await ask.text()).split("\n")[0].slice(6)).choices[0].delta.tool_calls[0]
  const result = await send("acp-http-first", token, undefined, offered, [{ role: "tool", tool_call_id: tool.id, content: value }])
  assert.match(await result.text(), /verified first/)
  assert.equal((await send("acp-tree-root")).status, 422)
  const spawnTool = [{ function: { name: "subagent" } }]
  for (const [role, expected] of [["root", "branch"], ["branch", "leaf"]]) {
    const marker = "acp-tree-" + role
    const res = await send(marker, token, undefined, spawnTool)
    const call = JSON.parse((await res.text()).split("\n")[0].slice(6)).choices[0].delta.tool_calls[0]
    assert.equal(JSON.parse(call.function.arguments).prompt, "acp-tree-" + expected)
    const result = await send(marker, token, undefined, spawnTool, [
      { role: "tool", tool_call_id: call.id, content: "running" },
    ])
    assert.ok((await result.text()).includes(role + " reply"))
  }
  assert.match(await (await send("acp-tree-leaf")).text(), /leaf reply/)
  const abort = new AbortController()
  const active = await send("acp-pause", token, abort.signal)
  const stream = active.body.getReader()
  const decoder = new TextDecoder()
  let event = ""
  while (!event.includes("\n\n")) {
    const chunk = await stream.read()
    assert.equal(chunk.done, false)
    event += decoder.decode(chunk.value, { stream: true })
  }
  assert.match(event, /waiting/)
  abort.abort()
  await assert.rejects(stream.read(), { name: "AbortError" })
  const next = await (await send("acp-finish")).text()
  assert.match(next, /resumed reply/)
  const held = await send("acp-hold")
  child.stdin.write("release\n")
  assert.deepEqual(JSON.parse((await lines.next()).value), { released: true })
  assert.match(await held.text(), /holding/)
  const steer = content => send("acp-hold", token, undefined, [], [{role:"user", content}])
  assert.equal((await steer("acp-redirect")).status, 422)
  assert.match(await (await steer("acp-redirect reviewed-detail")).text(), /redirected/)
  assert.match(next, /data: \[DONE\]/)
  child.stdin.end()
  assert.deepEqual(await exit, [0, null])
})
