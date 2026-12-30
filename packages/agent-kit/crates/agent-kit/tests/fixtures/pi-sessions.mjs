// Private Pi session fixture with an extension that cancels a new session.
import assert from "node:assert/strict";
import { createInterface } from "node:readline";

assert.deepEqual(process.argv.slice(2), ["--mode", "rpc"]);
let sessionId = "original";
let reviewed = false;
for await (const line of createInterface({ input: process.stdin })) {
  const { type, id, ...fields } = JSON.parse(line);
  let data;
  switch (type) {
    case "get_state":
      data = { sessionId, isStreaming: false, isCompacting: false, pendingMessageCount: 0 };
      break;
    case "get_entries":
      assert.deepEqual(fields, { since: "answer" });
      assert.equal(sessionId, "original");
      reviewed = true;
      data = { entries: [], leafId: "answer" };
      break;
    case "clone":
      assert(reviewed);
      assert.deepEqual(fields, {});
      reviewed = false;
      sessionId = "copy";
      data = { cancelled: false };
      break;
    case "new_session":
      assert.equal(sessionId, "copy");
      data = { cancelled: true };
      break;
    default:
      assert.fail("unexpected command");
  }
  console.log(JSON.stringify({ type: "response", command: type, success: true, id, data }));
}
