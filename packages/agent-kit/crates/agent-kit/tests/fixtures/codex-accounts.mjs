import assert from "node:assert/strict";
import { createInterface } from "node:readline";

const send = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
const listing = process.argv[2] === "--models";
const workspace = process.argv[2] === "--workspace";
const mcp = process.argv[2] === "--mcp";
const threads = process.argv[2] === "--threads";
const unanswered = process.argv[2] === "--unanswered";
let forked = false;
let page = 0;
const expected = [
  "initialize",
  "initialized",
  "account/read",
  ...(unanswered
    ? ["thread/start"]
    : threads
    ? ["thread/fork", "thread/unarchive", "thread/fork", "thread/read", "thread/turns/list",
       "thread/turns/list", "thread/revert", "thread/list", "thread/archive"]
    : mcp
    ? ["mcpServerStatus/list", "mcpServerStatus/list", "mcpServer/oauth/login", "mcpServerStatus/list"]
    : workspace
    ? ["plugin/installed", "skills/list"]
    : listing
    ? ["model/list", "model/list"]
    : ["account/login/start", "account/login/cancel", "account/read"]),
];
assert.equal(process.env.CODEX_HOME, process.cwd());
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  assert.equal(method, expected.shift());
  if (method === "initialized") {
    assert.equal(id, undefined);
    continue;
  }
  assert.equal(typeof id, "string");
  switch (method) {
    case "initialize":
      assert.deepEqual(params, { clientInfo: { name: "acme", version: "1" } });
      send({ id, result: { userAgent: "fixture" } });
      break;
    case "account/read":
      assert.deepEqual(params, { refreshToken: false });
      send({ id, result: { account: null, requiresOpenaiAuth: true } });
      break;
    case "thread/start":
      assert.deepEqual(params, { ephemeral: true });
      send({ method: "fixture/received", params: {} });
      break;
    case "thread/fork":
      assert.deepEqual(params, { threadId: "source", model: "chosen", excludeTurns: true });
      if (!forked) {
        send({ id, error: { code: -32600, message: "session source is archived" } });
        forked = true;
      } else {
        send({ id, result: { thread: { id: "child", forkedFromId: "source" } } });
      }
      break;
    case "thread/unarchive":
      assert.deepEqual(params, { threadId: "source" });
      send({ method: "thread/unarchived", params });
      send({ id, result: { thread: { id: "source" } } });
      break;
    case "thread/read":
      assert.deepEqual(params, { threadId: "child", includeTurns: false });
      send({ id, result: { thread: {
        id: "child", historyMode: "paginated", status: { type: "idle" },
      } } });
      break;
    case "thread/turns/list": {
      const first = page++ === 0;
      assert.deepEqual(params, { threadId: "child", limit: first ? 2 : 1, sortDirection: "desc",
        itemsView: "summary", ...(first ? {} : { cursor: "opaque/next" }) });
      send({ id, result: { data: [{ id: first ? "T3" : "T2", status: "completed" }],
        itemsRevision: "frozen", nextCursor: first ? "opaque/next" : "earlier" } });
      break;
    }
    case "thread/revert":
      assert.deepEqual(params, { threadId: "child", beforeTurnId: "T2" });
      send({ id, result: { thread: { id: "child", turns: [] }, turnsBackwardsCursor: "T1" } });
      break;
    case "thread/list":
      assert.deepEqual(params, { archived: true, includedThreadIds: ["child"],
        modelProviders: [], limit: 1, useStateDbOnly: true });
      send({ id, result: { data: [{ id: "different" }], nextCursor: null } });
      break;
    case "thread/archive":
      assert.deepEqual(params, { threadId: "child" });
      send({ id, result: {} });
      break;
    case "mcpServerStatus/list": {
      const first = expected.length === 3;
      assert.deepEqual(params, {
        threadId: "thread", serverName: "calendar", environmentId: "dev", detail: "toolsAndAuthOnly",
        ...(expected.length === 2 ? { cursor: "page/2" } : {}),
      });
      const runtimeStatus = expected.length === 0 ? "connected" : "authenticationRequired";
      send({ id, result: {
        data: first ? [] : [{ name: "calendar", environmentId: "dev", runtimeStatus }],
        nextCursor: first ? "page/2" : null,
      } });
      break;
    }
    case "mcpServer/oauth/login": {
      assert.deepEqual(params, { name: "calendar", threadId: "thread", environmentId: "dev" });
      send({ id, result: { authorizationUrl: "https://example.com/sign-in", loginId: "current" } });
      for (const loginId of ["foreign", "current"]) {
        send({ method: "mcpServer/oauthLogin/completed", params: {
          name: "calendar", threadId: "thread", loginId, success: loginId === "current",
        } });
      }
      break;
    }
    case "plugin/installed": {
      assert.deepEqual(params, {});
      const plugin = { source: { type: "remote" }, installed: true, enabled: true };
      send({ id, result: { marketplaces: [{ plugins: [plugin] }] } });
      send({ method: "fixture/loading", params: {} });
      send({ method: "skills/changed", params: {} });
      break;
    }
    case "skills/list": {
      const cwd = process.cwd();
      assert.deepEqual(params, { cwds: [cwd], forceReload: true });
      const skill = { name: "review", path: "plugin", enabled: true };
      send({ id, result: { data: [{ cwd, skills: [skill], errors: [] }] } });
      break;
    }
    case "model/list": {
      const first = expected.length === 1;
      assert.deepEqual(params, {
        modelProvider: "work",
        includeHidden: false,
        limit: 1,
        ...(first ? {} : { cursor: "private/next" }),
      });
      if (first) send({ method: "fixture/update", params: { progress: 1 } });
      const slug = first ? "short" : "long";
      send({
        id,
        result: {
          data: [{ id: slug, model: slug, displayName: slug, isDefault: first }],
          nextCursor: first ? "private/next" : null,
        },
      });
      break;
    }
    case "account/login/start":
      assert.deepEqual(params, { type: "chatgptDeviceCode" });
      send({
        id,
        result: {
          type: params.type,
          loginId: "flow",
          verificationUrl: "https://example.com/login",
          userCode: "ABCD-1234",
        },
      });
      break;
    case "account/login/cancel":
      assert.deepEqual(params, { loginId: "flow" });
      send({ id, result: { status: "canceled" } });
      send({ method: "account/login/completed", params: { loginId: "flow", success: false } });
      break;
  }
}
assert.equal(expected.length, 0);
