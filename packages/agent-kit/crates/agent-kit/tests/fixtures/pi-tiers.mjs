// Run the packaged extension on the native hook contract without a model.
import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { readFileSync } from "node:fs";

const [flag, extension, ...args] = process.argv.slice(2);
assert.equal(flag, "--extension");
assert.deepEqual(args, ["--mode", "rpc"]);
// Load the generated JavaScript even on Node versions without a .ts loader.
const source = readFileSync(extension).toString("base64");
const install = (await import("data:text/javascript;base64," + source)).default;
let handle;
install({
  on(name, handler) {
    assert.equal(name, "before_provider_request");
    assert.equal(handle, undefined);
    handle = handler;
  },
});

for await (const line of createInterface({ input: process.stdin })) {
  const { model, payload } = JSON.parse(line);
  Object.freeze(payload);
  const replacement = await handle({ type: "before_provider_request", payload }, { model });
  console.log(JSON.stringify(replacement ?? payload));
}
