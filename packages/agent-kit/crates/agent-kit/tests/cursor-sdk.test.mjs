// Run against host-selected SDK modules in a private temporary store.
// No model, sign-in, agent executor or provider connection is used.
import assert from "node:assert/strict"
import { test as run } from "node:test"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { isAbsolute, join } from "node:path"
import { pathToFileURL } from "node:url"
import { randomUUID } from "node:crypto"
import { history, open as connect } from "../../agent-kit-plugins/src/cursor/sdk.mjs"

const entry = process.env.AGENT_KIT_CURSOR_MODULES
const test = entry ? run : run.skip
if (entry) assert.ok(isAbsolute(entry))
const load = file => entry && import(pathToFileURL(join(entry, file)).href)
const sqlite = await load("sqlite.js")
const sdk = await load("index.js")
const exclusive = (_, write) => write()

async function fixture(t) {
  const stateRoot = await mkdtemp(join(tmpdir(), "cursor-store-"))
  const cwd = join(stateRoot, "work")
  const agentId = randomUUID()
  const scope = { cwd, agentId, pageSize: 1 }
  let store
  t.after(async () => {
    await store?.dispose()
    await rm(stateRoot, { recursive: true, force: true })
  })
  async function open() {
    await store?.dispose()
    store = await sqlite.SqliteLocalAgentStore.open({ stateRoot, workspaceRef: cwd })
    const platform = await sdk.createAgentPlatform({
      stateRoot, localStore: store, workspaceRef: cwd, scopedWorkspaceRef: cwd
    })
    return { store, platform }
  }
  const { platform } = await open()
  const createdAt = Date.now()
  const times = { createdAt, updatedAt: createdAt }
  await store.agents.create({ agent: { agentId, cwd, status: "idle", ...times } })
  // Two valid protobuf states. The second has an unknown field which
  // must survive the round trip without interpreting model output.
  async function save(bytes) {
    const ref = await platform.checkpointStore.saveCheckpoint(agentId, {
      toBinary: () => Uint8Array.from(bytes)
    })
    return { schemaVersion: 1, rootBlobId: ref.blobId }
  }
  const a = await save([])
  const b = await save([0xf8, 0x7f, 1])
  async function record(turnNumber, start, latest, status = "finished") {
    return store.runs.create({ run: {
      agentId, turnNumber, runId: randomUUID(), status, ...times,
      startCheckpointRef: start, latestCheckpointRef: latest
    } })
  }
  const first = await record(1, null, a)
  const second = await record(2, a, b, "cancelled")
  const third = await record(3, b, b, "cancelled")
  return { store, open, scope, a, b, first, second, third, record }
}

test("a stopped request needs its own checkpoint and events page by SDK offset", async t => {
  const { store, open, scope, first, second, third } = await fixture(t)
  for (const runId of [first.runId, second.runId, first.runId]) {
    await store.runEvents.append({ runId, eventType: "delta", payload: { runId } })
  }
  const view = await history((await open()).store, scope)
  assert.equal(view.runs.length, 3)
  assert.deepEqual(view.evidence(first.runId), { checkpointed: true, atHead: false })
  assert.deepEqual(view.evidence(second.runId), { checkpointed: true, atHead: true })
  assert.deepEqual(view.evidence(third.runId), { checkpointed: false, atHead: true })
  const page = await view.events(first.runId)
  assert.equal(page.items.length, 1)
  const next = await view.events(first.runId, page.items[0].offset)
  assert.equal(next.items.length, 1)
  assert.ok(next.items[0].seq > page.items[0].seq)
  assert.equal(next.items[0].payload.runId, first.runId)
  assert.throws(() => view.events(randomUUID()), /Invalid/)
})

test("rewind moves the SDK head across reopen and keeps later native evidence", async t => {
  const { store, open, scope, a, b, first, second } = await fixture(t)
  const view = await history(store, scope)
  const before = await view.checkpoint(second.runId, "start")
  assert.equal(before.length, 0)
  view.runs[1].startCheckpointRef = null
  view.agent.latestCheckpoint = null
  await assert.rejects(view.rewindBefore(first.runId, exclusive), /Invalid/)
  const moved = await view.rewindBefore(second.runId, (key, commit) => {
    assert.deepEqual(key, { agentId: scope.agentId, cwd: scope.cwd })
    return commit()
  })
  assert.deepEqual(moved, { previous: b.rootBlobId, current: a.rootBlobId })
  await assert.rejects(view.rewindBefore(second.runId, exclusive), /Invalid/)
  const reopened = await open()
  const state = await reopened.platform.checkpointStore.loadLatest(scope.agentId)
  assert.deepEqual([...state.toBinary()], [...before])
  const current = await history(reopened.store, scope)
  assert.equal(current.evidence(first.runId).atHead, true)
  assert.equal(current.evidence(second.runId).atHead, false)
  assert.deepEqual([...await current.checkpoint(second.runId, "latest")], [0xf8, 0x7f, 1])
})

test("a different workspace, incomplete inventory, stale review or running turn cannot rewind", async t => {
  const { store, scope, b, second, record } = await fixture(t)
  await assert.rejects(history(store, { ...scope, cwd: scope.cwd + "-other" }), /Invalid/)
  await assert.rejects(history(store, { ...scope, maxRuns: 2 }), /Invalid/)
  const view = await history(store, scope)
  await assert.rejects(view.rewindBefore(second.runId, async (_, write) => {
    await record(4, b, b, "running")
    await write()
  }), /Invalid/)
  const active = await history(store, scope)
  await assert.rejects(active.rewindBefore(second.runId, exclusive), /Invalid/)
  assert.equal(active.agent.latestCheckpoint.rootBlobId, b.rootBlobId)
})

test("a missing or substituted anchor leaves the conversation intact", async t => {
  const { store, scope, a, b, second } = await fixture(t)
  const key = { agentId: scope.agentId, blobId: a.rootBlobId }
  const view = await history(store, scope)
  await store.checkpoints.delete({ filter: { agentIds: [key.agentId], blobIds: [key.blobId] } })
  await store.checkpoints.create({ ...key, data: Uint8Array.of(1) })
  await assert.rejects(view.rewindBefore(second.runId, exclusive), /Invalid/)
  await store.checkpoints.delete({ filter: { agentIds: [key.agentId], blobIds: [key.blobId] } })
  const current = await history(store, scope)
  await assert.rejects(current.rewindBefore(second.runId, exclusive), /Invalid/)
  assert.equal((await store.agents.get({ agentId: key.agentId })).latestCheckpoint.rootBlobId, b.rootBlobId)
})

test("the SDK reopens the same local agent after a move and refuses missing or archived sessions", async t => {
  const { store, open, scope: { cwd } } = await fixture(t)
  let requests = 0
  const options = {
    name: "offline",
    apiKey: async () => { requests++; throw new Error("unexpected credential request") },
    local: { cwd, settingSources: [], autoReview: false },
    tools: [], systemPrompt: { append: "local" }
  }
  const selection = { storeCwd: cwd, store, options, mode: "create" }
  await assert.rejects(connect(sdk, { ...selection, options: { ...options, systemPrompt: "  " } }), /open failed/)
  await assert.rejects(connect(sdk, {
    ...selection, options: { ...options, tools: ["unknown-fixture-tool"] }
  }), /open failed/)
  const session = await connect(sdk, selection)
  const { agentId } = session.agent
  try {
    const view = await history(store, { cwd, agentId })
    assert.equal(view.agent.name, "offline")
    assert.equal(Object.hasOwn(view.agent, "sdkMetadata"), false)
    assert.equal(view.runs.length, 1)
    await session.platform.markRunTerminal(agentId, view.runs[0].runId, { status: "CANCELLED" })
  } finally {
    await session.close()
  }
  const reopened = await open()
  const moved = {
    ...selection, agentId, mode: "resume", store: reopened.store,
    options: { ...options, local: { ...options.local, cwd: cwd + "-moved" } }
  }
  const resumed = await connect(sdk, moved)
  try {
    assert.equal(resumed.agent.agentId, agentId)
    assert.equal((await reopened.store.agents.get({ agentId })).cwd, cwd)
  } finally {
    await resumed.close()
  }
  await assert.rejects(connect(sdk, { ...moved, agentId: randomUUID() }), /open failed/)
  await reopened.platform.archiveAgent(agentId)
  await assert.rejects(connect(sdk, moved), /open failed/)
  await reopened.platform.unarchiveAgent(agentId)
  const restored = await connect(sdk, moved)
  await restored.close()
  assert.equal(requests, 0)
})

test("a cancelled run is not resumed from the preceding turn's checkpoint", async t => {
  const { store, scope: { cwd, agentId }, second, third } = await fixture(t)
  const selection = { storeCwd: cwd, store, agentId, options: { local: { cwd } }, mode: "resume" }
  let resumes = 0
  const peer = { createAgentPlatform: () => ({
    resumeAgent: () => ({
      agentId, close() {},
      resumeTurn: () => { resumes++; return { id: "resumed", agentId } }
    })
  }) }
  const session = await connect(peer, selection)
  await assert.rejects(session.start({ kind: "resume", runId: third.runId }), /start failed/)
  await session.close()
  assert.equal(resumes, 0)
  await store.runs.delete({ filter: { agentIds: [agentId], runIds: [third.runId] } })
  const next = await connect(peer, selection)
  assert.equal((await next.start({ kind: "resume", runId: second.runId })).run.id, "resumed")
  assert.equal(resumes, 1)
  await next.close()
})
