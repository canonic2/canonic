// Use native SDK error classes and the published prompt schema. All
// provider bodies and server paths in this comparison are synthetic.
import assert from "node:assert/strict"
import { Effect, Schema } from "effect"
import { driver } from "./node_modules/@opencode/ai/dist/protocols/open-responses-continuation.js"
import { AIError } from "@opencode/ai/effect"
import { PromptInput } from "@opencode/schema/prompt-input"
import { legacyNames, toSessionError } from "@opencode/core/session/to-session-error"

const { cases, command, channel } = JSON.parse(await Bun.stdin.text())
const decode = Schema.decodeUnknownSync(AIError)
for (const { reason, trace, wire } of cases) {
  const error = decode({ _tag: "AI.Error", reason })
  assert.deepEqual(legacyNames(error.reason), trace)
  const result = toSessionError(error)
  // Wording is host policy. Compare the normalized type and response fields.
  assert.deepEqual({ ...result, message: "" }, wire)
}
const { name, ...input } = command
assert.equal(name, "review")
const decoded = Schema.decodeUnknownSync(PromptInput.Prompt)(input)
assert.deepEqual(decoded, input)
assert.deepEqual(decoded.files.map(file => file.mention.start), [3, 6])
assert(decoded.files.every(file => file.uri === "file:///demo/a%20%231.txt"))
const source = request => driver({
  id: "openai-responses", name: "Responses", request,
  base: () => Effect.succeed({ type: "completed" }),
})
const first = source(channel.initial)
const initial = await Effect.runPromise(first.create(undefined))
const completion = await Effect.runPromise(first.observe(initial, JSON.stringify(channel.event)))
const follow = await Effect.runPromise(source(channel.next).create(completion.checkpoint))
assert.equal(follow.mode, "incremental")
assert.deepEqual(JSON.parse(follow.message), channel.wire)
console.log("complete")
