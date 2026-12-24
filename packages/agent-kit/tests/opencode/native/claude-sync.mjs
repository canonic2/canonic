// Compare checkpoint, message grouping and private launch preparation.
// No external session, plugin storage or Claude profile is opened.
import assert from "node:assert/strict"
import { resolve } from "node:path"
import { ClaudeInstructions } from "@opencode/core/plugin/provider/claude-agent/instructions"
import { ClaudeQueryOptions } from "@opencode/core/plugin/provider/claude-agent/claude/query-options"
import { ClaudeSystemPrompt } from "@opencode/core/plugin/provider/claude-agent/language-model/system-prompt"
import { Checkpoints } from "@opencode/core/plugin/provider/claude-agent/sync/checkpoints"
import { Fingerprint } from "@opencode/core/plugin/provider/claude-agent/sync/fingerprint"
import { SyncDecision } from "@opencode/core/plugin/provider/claude-agent/sync/decide"

const plain = value => JSON.parse(JSON.stringify(value))
let stage = "claude-prompt"
try {
  const input = JSON.parse(await Bun.stdin.text())
  assert.equal(ClaudeInstructions.fromSystem(input.system), input.instructions)
  assert.equal(ClaudeSystemPrompt.utility(input.prompt), input.utility)
  stage = "claude-connection"
  assert.deepEqual(ClaudeQueryOptions.connectionEnv(input.provider), input.environment)
  assert.deepEqual(ClaudeQueryOptions.configDirs(["one", "a/../two"]), [resolve("one"), resolve("two")])
  stage = "claude-history"
  for (const { prompt, previous, reply, record, userID, messageID, toolMessages } of input.builds) {
    const history = Checkpoints.build({ prompt, previous, reply, userID, messageID, toolMessages: new Map(toolMessages) })
    assert.deepEqual(plain(history), record.history)
  }
  stage = "claude-resume"
  for (const { prompt, record, decision, boundary, groups } of input.cases) {
    assert.deepEqual(Fingerprint.groups(prompt, record.history), groups)
    assert.deepEqual(SyncDecision.decide(prompt, record), decision)
    assert.deepEqual(SyncDecision.boundary(prompt, record) ?? null, boundary)
  }
} catch {
  console.log(stage)
  process.exit(1)
}
console.log("complete")
