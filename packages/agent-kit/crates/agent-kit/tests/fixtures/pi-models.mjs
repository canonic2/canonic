// A private Pi RPC peer. A model change also resets the thinking level.
import assert from "node:assert/strict";
import { createInterface } from "node:readline";

assert.deepEqual(process.argv.slice(2), ["--mode", "rpc"]);
const models = ["first", "second"].map((provider) => ({
  provider, id: "acme", name: "Acme", api: "example",
  input: ["text"], reasoning: true, contextWindow: 32768, maxTokens: 4096,
}));
let model = models[0];
let thinkingLevel = "low";
let inspected = false;
const seen = new Set();
for await (const line of createInterface({ input: process.stdin })) {
  const { type, id, ...fields } = JSON.parse(line);
  assert.equal(typeof id, "string");
  assert(!seen.has(id));
  seen.add(id);
  let data;
  switch (type) {
    case "get_state":
      data = {
        model, thinkingLevel, sessionId: "acme", pendingMessageCount: 0,
        isStreaming: false, isCompacting: false,
      };
      break;
    case "get_available_models":
      data = { models };
      break;
    case "get_entries":
      if (inspected) {
        assert.deepEqual(fields, { since: "tail" });
        data = { entries: [], leafId: "tail" };
      } else {
        assert.deepEqual(fields, {});
        const entry = (id, parentId, role) => ({
          type: "message", id, parentId, message: { role, content: id },
        });
        data = {
          entries: [
            entry("start", null, "user"),
            entry("active", "start", "assistant"),
            entry("tail", "start", "assistant"),
          ],
          leafId: "active",
        };
        inspected = true;
      }
      break;
    case "get_available_thinking_levels":
      data = { levels: ["off", model === models[0] ? "low" : "high"] };
      break;
    case "set_model":
      assert.deepEqual(fields, { provider: "second", modelId: "acme" });
      model = models[1];
      thinkingLevel = "off";
      data = model;
      break;
    case "set_thinking_level":
      assert.equal(model, models[1]);
      assert.deepEqual(fields, { level: "high" });
      thinkingLevel = fields.level;
      break;
    default:
      assert.fail("unexpected Pi command");
  }
  console.log(JSON.stringify({ type: "response", id, command: type, success: true, data }));
}
