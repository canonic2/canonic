// Exercise the installed provider without loading the optional Claude SDK.
import assert from "node:assert/strict"
import { ToolNames } from "@opencode/core/plugin/provider/claude-agent/tools/names"
import { PendingTools } from "@opencode/core/plugin/provider/claude-agent/tools/pending"
import { ToolResult } from "@opencode/core/plugin/provider/claude-agent/tools/result"
import { ToolHooks } from "@opencode/core/plugin/provider/claude-agent/tools/hooks"
import { ConvertClaudeStream } from "@opencode/core/plugin/provider/claude-agent/language-model/convert-claude-stream"

const plain = value => JSON.parse(JSON.stringify(value))
let stage = "claude-names"
try {
  const { tools, names, frames, expected, batch, prompt, replacement } = JSON.parse(await Bun.stdin.text())
  for (const [name, short] of names) {
    assert.equal(ToolNames.short(name), short)
    assert.equal(ToolNames.original(ToolNames.PREFIX + short, tools), name)
  }
  stage = "claude-stream"
  const turn = ConvertClaudeStream.make(tools)
  assert.deepEqual(plain(frames.map(frame => turn(frame))), expected)
  stage = "claude-replies"
  const actual = ToolResult.collect(prompt, 1)
  assert.deepEqual(plain({ ...actual, results: Object.fromEntries(actual.results) }), batch)
  stage = "claude-hooks"
  const pending = PendingTools.make()
  const hooks = ToolHooks.make(pending)
  const name = ToolNames.PREFIX + names[0][1]
  const id = "b"
  pending.expect(id, name)
  pending.resolve(id, actual.results.get(id))
  await hooks.PreToolUse[0].hooks[0]({ hook_event_name: "PreToolUse", tool_use_id: id, tool_name: name })
  assert.deepEqual(plain(await pending.call(name)), batch.results.b.mcp)
  const after = () => hooks.PostToolUse[0].hooks[0]({ hook_event_name: "PostToolUse", tool_use_id: id })
  assert.deepEqual(plain(await after()), replacement)
  assert.deepEqual(await after(), {})
} catch {
  console.log(stage)
  process.exit(1)
}
console.log("complete")
