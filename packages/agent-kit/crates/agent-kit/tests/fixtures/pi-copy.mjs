// Private process for the independent session test. No account or model.
import assert from "node:assert/strict";
import { appendFileSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";

const args = process.argv.slice(2);
const kind = process.env.SCENARIO;
const directory = args[args.indexOf("--session-dir") + 1];
const source = args[args.indexOf("--fork") + 1];
assert.deepEqual(args, [
  "--offline",
  ...(kind === "configured" ? [] : ["--no-extensions", "--no-tools"]),
  "--session-dir", directory, "--fork", source, "--mode", "rpc",
]);
const lines = readFileSync(source, "utf8").trim().split("\n").map(row => JSON.parse(row));
assert.equal(lines[0].id, "original");
const log = join(directory, "requests");
function persist(id, parentSession, entries) {
  const file = join(kind === "outside" ? process.cwd() : directory, id + ".jsonl");
  const header = {
    type: "session",
    id: kind === "bad-id" ? "other" : id,
    cwd: kind === "bad-cwd" ? "/" : process.cwd(),
    parentSession: kind === "bad-parent" ? file : parentSession,
  };
  if (kind === "link") symlinkSync(source, file);
  else writeFileSync(file, [header, ...entries].map(row => JSON.stringify(row) + "\n").join(""), { flag: "wx" });
  return { sessionId: id, sessionFile: file };
}

let target = persist("snapshot", source, lines.slice(1));
if (kind === "same") target = { sessionId: "original", sessionFile: source };
if (kind === "mutated") appendFileSync(source, '{"type":"label"}\n');
const write = value => process.stdout.write(JSON.stringify(value) + "\n");
for await (const line of createInterface({ input: process.stdin })) {
  const { type, id, entryId } = JSON.parse(line);
  appendFileSync(log, type + "\n");
  if (kind === "question") {
    write({type:"extension_ui_request", method:"confirm", id:"private", title:"sensitive"});
    continue;
  }
  write({type:"session_start"});
  let data;
  if (type === "get_state") {
    data = { ...target, isStreaming:false, isCompacting:false, pendingMessageCount:0 };
  } else if (type === "get_fork_messages") {
    data = { messages: [{entryId:lines[2].id, text:lines[2].text}] };
  } else if (type === "fork") {
    assert.equal(entryId, lines[2].id);
    if (kind === "lost") process.exit(1);
    const cancelled = kind === "cancel";
    if (!cancelled) target = persist("branch", target.sessionFile, [lines[1]]);
    data = {cancelled, text:lines[2].text};
  } else {
    throw new Error("unexpected operation");
  }
  write({type:"response", command:type, id, success:true, data});
}
