// Synthetic vendor replies for the SDK's native decoders. No sockets.
import { createRequire } from "node:module"
import { readFileSync } from "node:fs"
import { join } from "node:path"

function bedrock(root) {
  const require = createRequire(join(root, "fixture.cjs"))
  const { EventStreamCodec } = require("@smithy/eventstream-codec")
  const { toUtf8, fromUtf8 } = require("@smithy/util-utf8")
  const codec = new EventStreamCodec(toUtf8, fromUtf8)
  const record = (type, data) => codec.encode({
    headers: {
      ":message-type": { type: "string", value: "event" },
      ":event-type": { type: "string", value: type },
      ":content-type": { type: "string", value: "application/json" },
    },
    body: fromUtf8(JSON.stringify(data)),
  })
  const payload = Buffer.concat([
    record("messageStart", { role: "assistant" }),
    record("contentBlockDelta", { contentBlockIndex: 0, delta: { text: "AB" } }),
    record("contentBlockStop", { contentBlockIndex: 0 }),
    record("messageStop", { stopReason: "end_turn" }),
    record("metadata", { usage: { inputTokens: 3, outputTokens: 1, totalTokens: 4 } }),
  ])
  return new Response(new ReadableStream({
    start(controller) {
      controller.enqueue(payload.subarray(0, 9))
      controller.enqueue(payload.subarray(9))
      controller.close()
    },
  }), { headers: { "content-type": "application/vnd.amazon.eventstream" } })
}

const fixtures = JSON.parse(readFileSync(new URL("../fixtures/opencode-provider-events.json", import.meta.url), "utf8"))

export function reply(api, root, events) {
  if (api === "converse") return bedrock(root)
  const records = fixtures[api]
  if (!Array.isArray(records)) throw Error("Unknown language protocol")
  return events(...records)
}
