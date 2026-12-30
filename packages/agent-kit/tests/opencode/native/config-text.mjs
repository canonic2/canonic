// Compare command arguments and configuration parsing with the installed core.
import assert from "node:assert/strict"
import { resolve } from "node:path"
import { Effect } from "effect"
import { Command } from "@opencode/core/command"
import { ConfigMarkdown } from "@opencode/core/config/markdown"
import { ConfigVariable } from "@opencode/core/config/variable"
import { FSUtil } from "@opencode/util/fs-util"

let phase = "text-args"
try {
  const input = JSON.parse(await Bun.stdin.text())
  for (const [text, words] of input.args) {
    assert.deepEqual(Command.parseArguments(text), words)
  }
  phase = "text-markdown"
  for (const [text, fields, body] of input.markdown) {
    const parsed = ConfigMarkdown.parse(text)
    assert.deepEqual(parsed.data, fields)
    assert.equal(parsed.content, body)
  }
  phase = "text-config"
  const files = new Set()
  const requested = []
  const settings = await Effect.runPromise(ConfigVariable.substitute({
    type: "path", path: resolve("settings.json"), text: JSON.stringify(input.source),
    env: input.env, references: files,
  }).pipe(Effect.provideService(FSUtil.Service, {
    readFileString: path => Effect.sync(() => {
      requested.push(path)
      return input.file
    }),
  })))
  assert.deepEqual(JSON.parse(settings), input.expected)
  assert.deepEqual([...files], [resolve("project/instructions.md")])
  assert.deepEqual(requested, [...files])
} catch {
  console.log(phase)
  process.exit(1)
}
console.log("complete")
