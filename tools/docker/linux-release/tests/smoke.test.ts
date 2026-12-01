import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { after, describe, test } from "node:test";
import { mcpInitialize, receive, withServer } from "../smoke.ts";

const project = mkdtempSync(join(tmpdir(), "acme-smoke-"));
after(() => rmSync(project, { recursive: true, force: true }));

/** A Node fixture server running `source`. */
const server = (source: string): string[] => [process.execPath, "-e", source];

const REPLY = JSON.stringify({ jsonrpc: "2.0", id: 1, result: { serverInfo: { name: "acme" } } });
const alive = (pid: number): boolean => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

describe("MCP initialize", () => {
  test("accepts a server that names itself", async () => {
    const source = `process.stdin.once("data", () => console.log(${JSON.stringify(REPLY)})); setInterval(() => {}, 1000);`;
    assert.equal(await mcpInitialize(server(source), project), true);
  });

  test("reports a server that closes its input and exits", async () => {
    await assert.rejects(
      mcpInitialize(server("process.stdin.destroy(); setTimeout(() => {}, 100);"), project),
      /Executable exited before its startup reply/,
    );
  });

  test("refuses output that is not JSON", async () => {
    await assert.rejects(mcpInitialize(server('console.log("acme ready"); setInterval(() => {}, 1000);'), project), SyntaxError);
  });
});

test("a server that ignores SIGTERM is killed and reaped", async () => {
  const source = `process.on("SIGTERM", () => {}); console.log(${JSON.stringify(REPLY)}); setInterval(() => {}, 1000);`;
  let pid = 0;
  await withServer(server(source), project, async (child) => {
    pid = child.pid ?? 0;
    await receive(child.stdout, (message) => message.id === 1);
  });
  assert.ok(pid > 0);
  assert.equal(alive(pid), false);
});

describe("reply limits", () => {
  const lines = (count: number, size: number): string[] =>
    Array.from({ length: count }, () => `${JSON.stringify({ note: "x".repeat(size) })}\n`);
  const reply = `${REPLY}\n`;

  test("count only the unfinished line by default", async () => {
    const stream = Readable.from([...lines(12, 100_000), reply].map((line) => Buffer.from(line)));
    assert.deepEqual((await receive(stream, (message) => message.id === 1)).id, 1);
  });

  test("count all output before the reply when cumulative", async () => {
    const stream = Readable.from([...lines(12, 100_000), reply].map((line) => Buffer.from(line)));
    await assert.rejects(receive(stream, (message) => message.id === 1, { cumulative: true }), /exceeded its time or output limit/);
  });

  test("refuse an unfinished line over 1 MiB", async () => {
    const stream = Readable.from([Buffer.alloc(1024 * 1024 + 1, 0x61)]);
    await assert.rejects(receive(stream, () => true), /exceeded its time or output limit/);
  });
});
