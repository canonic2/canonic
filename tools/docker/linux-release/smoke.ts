// Packaged startup checks: run each product's extracted executables from an
// empty project and require their version, MCP or HTTP startup replies.
import { spawn, spawnSync } from "node:child_process";
import type { ChildProcess, ChildProcessByStdio } from "node:child_process";
import { once } from "node:events";
import { chmodSync, mkdirSync, readdirSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import type { Readable, Writable } from "node:stream";
import type { Architecture } from "./elf.ts";

export type Product = "hub" | "testrun" | "workbench" | "shield";
export const PRODUCTS: Product[] = ["hub", "testrun", "workbench", "shield"];

const REPLY_TIMEOUT_MS = 20_000;
const MAX_REPLY_BYTES = 1024 * 1024;
const STOP_GRACE_MS = 3_000;

interface RunOptions {
  cwd?: string;
  timeoutMs?: number;
  capture?: boolean;
}

/** Runs a command to completion and returns its standard output; standard error passes through. */
export function run(command: string[], { cwd, timeoutMs, capture = false }: RunOptions = {}): string {
  const result = spawnSync(command[0], command.slice(1), {
    cwd,
    timeout: timeoutMs,
    killSignal: "SIGKILL",
    stdio: ["ignore", capture ? "pipe" : "ignore", "inherit"],
    env: { ...process.env, LC_ALL: "C" },
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  const shown = JSON.stringify(command);
  if (result.error) throw new Error(`Command ${shown} failed: ${result.error.message}`, { cause: result.error });
  if (result.status !== 0) {
    const ending = result.signal ? `died with ${result.signal}` : `returned non-zero exit status ${result.status}`;
    throw new Error(`Command ${shown} ${ending}`);
  }
  return capture ? result.stdout.trim() : "";
}

type Message = Record<string, unknown>;

const isMessage = (value: unknown): value is Message =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/**
 * The first JSON line on `stream` that `match` accepts, within the reply time
 * and size limits. The size limit applies to the unfinished line, or with
 * `cumulative` (Shield's check) to all output before the reply.
 */
export function receive(
  stream: Readable,
  match: (message: Message) => boolean,
  { cumulative = false } = {},
): Promise<Message> {
  return new Promise((resolve, reject) => {
    let buffer = Buffer.alloc(0);
    let total = 0;
    const finish = (error: Error | null, message?: Message): void => {
      clearTimeout(timer);
      stream.off("data", onData).off("end", onEnd).off("error", finish);
      stream.resume();
      if (error) reject(error);
      else resolve(message as Message);
    };
    const onData = (chunk: Buffer): void => {
      total += chunk.length;
      buffer = Buffer.concat([buffer, chunk]);
      for (let index = buffer.indexOf(10); index >= 0; index = buffer.indexOf(10)) {
        const line = buffer.subarray(0, index).toString("utf8");
        buffer = buffer.subarray(index + 1);
        let message: unknown;
        try {
          message = JSON.parse(line);
        } catch (error) {
          finish(error as Error);
          return;
        }
        if (isMessage(message) && match(message)) {
          finish(null, message);
          return;
        }
      }
      if ((cumulative ? total : buffer.length) > MAX_REPLY_BYTES) finish(new Error("Startup reply exceeded its time or output limit"));
    };
    const onEnd = (): void => finish(new Error("Executable exited before its startup reply"));
    const timer = setTimeout(() => finish(new Error("Startup reply exceeded its time or output limit")), REPLY_TIMEOUT_MS);
    stream.on("data", onData).on("end", onEnd).on("error", finish);
  });
}

type Server = ChildProcessByStdio<Writable, Readable, null>;

const running = (child: ChildProcess): boolean => child.exitCode === null && child.signalCode === null;

/** Whether `child` exits within `timeoutMs`, or whenever it exits without one. */
const exited = (child: ChildProcess, timeoutMs?: number): Promise<boolean> =>
  new Promise((resolve) => {
    if (!running(child)) {
      resolve(true);
      return;
    }
    const timer = timeoutMs === undefined ? undefined : setTimeout(() => resolve(false), timeoutMs);
    child.once("exit", () => {
      clearTimeout(timer);
      resolve(true);
    });
  });

/**
 * Signals a process group that may already have exited: ESRCH when it is
 * gone, EPERM on macOS when only its unreaped leader remains.
 */
function signalGroup(pid: number, signal: NodeJS.Signals): void {
  try {
    process.kill(-pid, signal);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code !== "ESRCH" && code !== "EPERM") throw error;
  }
}

/**
 * Starts `command` in its own process group, passes it to `use`, then stops
 * the group: SIGTERM, and SIGKILL after a grace period. A server that closes
 * its input early is reported by `receive` when its output ends.
 */
export async function withServer<T>(
  command: string[],
  cwd: string,
  use: (child: Server) => Promise<T>,
): Promise<T> {
  const child = spawn(command[0], command.slice(1), { cwd, stdio: ["pipe", "pipe", "inherit"], detached: true });
  child.stdin.on("error", () => {});
  try {
    await once(child, "spawn");
    return await use(child);
  } finally {
    if (child.pid !== undefined && running(child)) {
      signalGroup(child.pid, "SIGTERM");
      if (!(await exited(child, STOP_GRACE_MS))) {
        signalGroup(child.pid, "SIGKILL");
        await exited(child);
      }
    }
    child.stdin.destroy();
    child.stdout.destroy();
  }
}

/** The JSON-RPC request the MCP startup checks send. */
export const INITIALIZE_REQUEST = {
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "release-smoke", version: "1" },
  },
};

/** Whether an MCP reply initialized a named server. */
export function initialized(reply: Message): boolean {
  const result = reply.result;
  const info = isMessage(result) ? result.serverInfo : undefined;
  const name = isMessage(info) ? info.name : undefined;
  return reply.id === 1 && typeof name === "string" && name !== "";
}

/** Whether the server started by `command` answers MCP initialize with a named server. */
export async function mcpInitialize(command: string[], project: string, { cumulative = false } = {}): Promise<boolean> {
  return withServer(command, project, async (child) => {
    const reply = receive(child.stdout, (message) => message.id === 1, { cumulative });
    child.stdin.write(`${JSON.stringify(INITIALIZE_REQUEST)}\n`);
    return initialized(await reply);
  });
}

/** The one packaged executable at `<top folder>/<relative>` below `root`. */
function packaged(root: string, relative: string, product: Product): string {
  const paths = readdirSync(root)
    .map((entry) => join(root, entry, relative))
    .filter((path) => statSync(path, { throwIfNoEntry: false })?.isFile());
  if (paths.length !== 1) throw new Error(`Expected one packaged ${product} executable`);
  return paths[0];
}

async function workbench(target: Architecture, root: string, project: string): Promise<string[]> {
  const extension = join(root, "extension");
  const binary = join(extension, "server/bin", `linux-${target}`, "workbench");
  const node = join(root, "unpacked-node/node");
  chmodSync(binary, 0o755);
  run([binary, "--version"], { timeoutMs: 15_000 });
  run([node, "--version"], { timeoutMs: 15_000 });
  await withServer([binary, "serve", "--root", project, "--product", extension], project, async (child) => {
    const reply = await receive(child.stdout, (message) => message.type === "listening");
    const port = reply.port;
    if (typeof port !== "number" || !Number.isInteger(port) || port < 1 || port > 65535) {
      throw new Error("Workbench returned an invalid listening port");
    }
    const response = await fetch(`http://127.0.0.1:${port}/_workbench/`, { signal: AbortSignal.timeout(10_000) });
    await response.body?.cancel();
    if (response.status !== 200) throw new Error("Workbench did not serve the test workspace");
  });
  return ["workbench --version", "node --version", "workbench serve and HTTP"];
}

async function hub(root: string, project: string): Promise<string[]> {
  const binary = packaged(root, "hub", "hub");
  run([binary, "--version"], { timeoutMs: 15_000 });
  const report: unknown = JSON.parse(run([binary, "mcp", "serve", "--check"], { cwd: project, timeoutMs: 15_000, capture: true }));
  const server = isMessage(report) ? report.server : undefined;
  const tools = isMessage(report) ? report.tools : undefined;
  if (
    !isMessage(report) ||
    report.ok !== true ||
    !isMessage(server) ||
    server.name !== "hub" ||
    !Array.isArray(tools) ||
    !tools.includes("workspace_list")
  ) {
    throw new Error("Hub did not report its MCP catalog");
  }
  return ["hub --version", "hub MCP catalog"];
}

async function testrun(root: string, project: string): Promise<string[]> {
  const binary = packaged(root, "bin/testrun", "testrun");
  run([binary, "--version"], { timeoutMs: 15_000 });
  if (!(await mcpInitialize([binary, "mcp", "serve"], project))) {
    throw new Error("testrun did not initialize its MCP server");
  }
  return ["testrun --version", "testrun MCP initialize"];
}

async function shield(root: string, project: string): Promise<string[]> {
  const binary = packaged(root, "shield", "shield");
  run([binary, "--version"], { cwd: project, timeoutMs: 15_000 });
  if (!(await mcpInitialize([binary, "mcp", "serve", "--skills-only"], project, { cumulative: true }))) {
    throw new Error("shield did not initialize its MCP server");
  }
  return ["shield --version", "shield skills-only MCP initialize"];
}

/** Runs `product`'s startup checks on the package extracted at `root` and returns their names. */
export async function smoke(product: Product, target: Architecture, root: string): Promise<string[]> {
  const project = join(dirname(root), "empty-project");
  mkdirSync(project);
  switch (product) {
    case "workbench":
      return workbench(target, root, project);
    case "hub":
      return hub(root, project);
    case "testrun":
      return testrun(root, project);
    case "shield":
      return shield(root, project);
  }
}
