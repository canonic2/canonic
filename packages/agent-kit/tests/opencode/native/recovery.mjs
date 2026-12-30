// Exercise published core consumers with a local transport and a
// completed in-memory job. No workspace, process or account is opened.
import assert from "node:assert/strict"
import { Effect } from "effect"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { McpClient } from "@opencode/core/mcp/client"
import { SubagentReport } from "@opencode/core/session/execution/subagent-report"

let stage = "late-input"
const catalogs = ["tools", "prompts", "resources"]
const transport = {
  async start() {},
  async close() { this.onclose?.() },
  async send({ id, method, params }) {
    if (id === undefined) return
    const respond = result => this.onmessage({ jsonrpc: "2.0", id, result })
    if (method === "initialize") {
      return respond({
        protocolVersion: params.protocolVersion, serverInfo: { name: "local", version: "1" },
        capabilities: Object.fromEntries(catalogs.map(key => [key, { listChanged: true }])),
      })
    }
    assert.equal(method, "tools/list")
    for (const name of [...catalogs, "tools"]) {
      this.onmessage({ jsonrpc: "2.0", method: "notifications/" + name + "/list_changed" })
    }
    respond({ tools: [] })
  },
}

const discover = Effect.gen(function* () {
  stage = "late-connect"
  const session = yield* McpClient.connect({
    server: "local", target: { type: "attached", protocol: "legacy", transport }, directory: process.cwd(),
  })
  stage = "late-list"
  yield* session.tools()
  stage = "late-register"
  const counts = new Map()
  for (const [index, register] of [session.onToolsChanged, session.onPromptsChanged, session.onResourcesChanged].entries()) {
    const name = catalogs[index]
    const receive = () => counts.set(name, (counts.get(name) ?? 0) + 1)
    register(receive)
    register(receive)
    assert.equal(counts.get(name), 1)
  }
})

function recover({ child, messages, after, expected }) {
  return Effect.gen(function* () {
    stage = "late-restore"
    const records = []
    const reporter = SubagentReport.make({
      jobs: {
        get: () => Effect.succeed({ status: "running" }),
        unacknowledgedBackground: Effect.succeed([]),
        subagentAfterSeq: () => Effect.succeed(after ?? undefined),
        prepareSubagentReport: () => Effect.succeed({
          mode: "background", startedAt: 1, notificationID: "msg_notice",
          recovery: { kind: "subagent", parentSessionID: child.parentID, childSessionID: child.id },
        }),
        recordSubagentReport: report => Effect.sync(() => { records.push(report) }),
      },
      store: {
        get: id => Effect.succeed(id === child.id ? child : { id: child.parentID }),
        release: () => Effect.void,
        turnFinalAssistantsAfter: ({ sessionID, afterSeq }) => {
          assert.equal(sessionID, child.id)
          assert.equal(afterSeq, after ?? undefined)
          return Effect.succeed(messages.filter(([n, m]) => m.type === "assistant" && (afterSeq === undefined || n > afterSeq)).map(([, m]) => m))
        },
      },
    })
    const result = yield* reporter.prepare(child.id, { type: "succeeded" })
    stage = "late-result"
    yield* result.commit()
    assert.equal(records.length, 1)
    assert.equal(records[0].output, expected)
    assert.equal(records[0].notificationID, "msg_notice")
  })
}

try {
  const { items, jobs } = JSON.parse(await Bun.stdin.text())
  assert.equal(items.length, 3)
  await Effect.runPromise(discover.pipe(Effect.scoped, Effect.timeout("10 seconds")))
  for (const item of items) await Effect.runPromise(recover(item))
  stage = "job-notice"
  for (const { row, message } of jobs) {
    assert.equal(CodeModeJob.noticeID(row.id), message.id)
    assert.deepEqual(CodeModeJob.notice(row).metadata, message.metadata)
  }
  console.log("complete")
} catch {
  console.log(stage)
  process.exitCode = 1
}
