// Use the same trusted LocalAgentStore passed as local.store at create and
// resume. SDK-managed default stores may have a separate checkpoint head.
import { createHash } from "node:crypto"
import { isDeepStrictEqual } from "node:util"

function requireState(condition) {
  if (!condition) throw new Error("Invalid or stale Cursor history")
}

function id(value) {
  requireState(typeof value === "string" && value.trim() && !/[\0-\x1f]/.test(value))
  return value
}

function root(ref) {
  if (ref == null) return null
  requireState(ref.schemaVersion === 1 && /^[0-9a-f]{64}$/.test(id(ref.rootBlobId)))
  return ref.rootBlobId
}

async function read(store, { agentId, cwd, pageSize, maxRuns }) {
  const agent = await store.agents.get({ agentId })
  requireState(agent?.agentId === agentId && agent.cwd === cwd)
  const runs = new Map()
  const seen = new Set()
  let cursor
  do {
    const page = await store.runs.list({ filter: { agentIds: [agentId], cursor, limit: pageSize } })
    requireState(page.items.length <= pageSize && runs.size + page.items.length <= maxRuns)
    for (const run of page.items) {
      requireState(run.agentId === agentId && !runs.has(id(run.runId)) &&
        Number.isSafeInteger(run.turnNumber) && run.turnNumber >= 0)
      runs.set(run.runId, run)
    }
    cursor = page.nextCursor
    if (cursor !== undefined) {
      requireState(page.items.length && !seen.has(id(cursor)))
      seen.add(cursor)
    }
  } while (cursor !== undefined)
  requireState(isDeepStrictEqual(agent, await store.agents.get({ agentId })))
  return structuredClone({ agent, runs })
}

async function checkpoint(store, agentId, ref) {
  const blobId = root(ref)
  requireState(blobId !== null)
  const bytes = await store.checkpoints.get({ agentId, blobId })
  requireState(bytes instanceof Uint8Array && createHash("sha256").update(bytes).digest("hex") === blobId)
  return Uint8Array.from(bytes)
}

// Event offsets are opaque. The SDK indexes events by run ID alone.
async function events(store, { agentId, cwd, pageSize }, runId, afterOffset) {
  if (afterOffset != null) id(afterOffset)
  const current = await store.agents.get({ agentId })
  requireState(current?.agentId === agentId && current.cwd === cwd)
  const matches = await store.runs.list({ filter: { runIds: [runId], limit: 2 } })
  requireState(!matches.nextCursor && matches.items.length === 1 &&
    matches.items[0].agentId === agentId && matches.items[0].runId === runId)
  const page = await store.runEvents.list({ runId, afterOffset, limit: pageSize })
  requireState(page.items.length <= pageSize && page.items.every(item => item.runId === runId))
  if (page.nextOffset != null) requireState(id(page.nextOffset) !== afterOffset)
  return page
}

// SDK errors can contain request data. Keep diagnostic access with the
// host at the store boundary and never retry a failed checkpoint write.
async function guarded(operation, message = "Invalid or stale Cursor history") {
  try {
    return await operation()
  } catch {
    throw new Error(message)
  }
}

export function history(store, options) {
  return guarded(() => inspect(store, options))
}

async function inspect(store, { agentId, cwd, pageSize = 50, maxRuns = 4096 }) {
  const scope = { agentId: id(agentId), cwd: id(cwd), pageSize, maxRuns }
  requireState(Number.isSafeInteger(pageSize) && pageSize > 0 &&
    Number.isSafeInteger(maxRuns) && maxRuns > 0)
  requireState(store.workspaceRef === undefined || store.workspaceRef === cwd)
  const snapshot = await read(store, scope)
  const { agent, runs } = snapshot
  const head = root(agent.latestCheckpoint)
  const lookup = runId => {
    const run = runs.get(id(runId))
    requireState(run)
    return run
  }
  let spent = false

  // SDK metadata may contain key material. Preserve it in the store only.
  const descriptor = structuredClone(agent)
  delete descriptor.sdkMetadata
  return {
    agent: descriptor,
    runs: structuredClone([...runs.values()]),
    evidence(runId) {
      const run = lookup(runId)
      const latest = root(run.latestCheckpointRef)
      return {
        checkpointed: latest !== null && latest !== root(run.startCheckpointRef),
        atHead: latest !== null && latest === head
      }
    },
    events(runId, afterOffset) {
      const run = lookup(runId)
      return guarded(() => events(store, scope, run.runId, afterOffset))
    },
    checkpoint(runId, boundary) {
      requireState(boundary === "start" || boundary === "latest")
      const run = lookup(runId)
      return guarded(() => checkpoint(store, agentId,
        boundary === "start" ? run.startCheckpointRef : run.latestCheckpointRef))
    },
    // Select the first discarded run explicitly. Retain all run records and
    // blobs. The host serializes writers and reopens the agent after success.
    async rewindBefore(runId, withExclusive) {
      const anchor = lookup(runId).startCheckpointRef
      requireState(!spent && head && root(anchor) && agent.status === "idle" &&
        agent.activeRunId == null && typeof withExclusive === "function")
      for (const run of runs.values()) {
        requireState(["finished", "cancelled", "error", "expired"].includes(run.status))
      }
      spent = true
      let entered = false
      return guarded(() => withExclusive({ agentId, cwd }, async () => {
        requireState(!entered)
        entered = true
        await checkpoint(store, agentId, anchor)
        requireState(isDeepStrictEqual(snapshot, await read(store, scope)))
        if (root(anchor) !== head) {
          const updated = await store.agents.update({ agent: {
            ...agent, latestCheckpoint: anchor, updatedAt: Math.max(Date.now(), agent.updatedAt + 1)
          } })
          requireState(updated.agentId === agentId && updated.cwd === cwd &&
            root(updated.latestCheckpoint) === root(anchor))
        }
        return { previous: head, current: root(anchor) }
      }))
    }
  }
}

async function operation(name, action) {
  return guarded(action, "Cursor " + name + " failed")
}

async function dispose(agent) {
  if (agent[Symbol.asyncDispose]) await agent[Symbol.asyncDispose]()
  else await agent.close()
}

// Keep the reviewed store when execution moves. The host owns credentials,
// configuration and store lifetime.
export async function open(sdk, { store, storeCwd, mode, agentId, options }) {
  return operation("open", async () => {
    const workspaceRef = id(storeCwd)
    requireState(store?.agents && (store.workspaceRef === undefined || store.workspaceRef === workspaceRef))
    requireState(mode === "create" || mode === "resume")
    requireState(options?.local && id(options.local.cwd) && options.cloud === undefined &&
      options.agentId === undefined && (options.local.store === undefined || options.local.store === store))
    const selection = { ...options, local: { ...options.local, store } }
    if (mode === "resume") {
      const saved = await store.agents.get({ agentId: id(agentId) })
      requireState(saved?.agentId === agentId && saved.cwd === workspaceRef && saved.status !== "archived")
    } else {
      requireState(agentId === undefined && workspaceRef === options.local.cwd)
    }
    const platform = await sdk.createAgentPlatform({
      localStore: store, workspaceRef, scopedWorkspaceRef: workspaceRef
    })
    const agent = mode === "create"
      ? await platform.createAgent(selection)
      : await platform.resumeAgent(agentId, selection)
    try {
      const actual = id(agent.agentId)
      requireState(mode === "create" || actual === agentId)
      const saved = await store.agents.get({ agentId: actual })
      requireState(saved?.agentId === actual && saved.cwd === workspaceRef)
      return session(platform, agent, store, { agentId: actual, cwd: workspaceRef })
    } catch (error) {
      await dispose(agent)
      throw error
    }
  })
}

async function resume(agent, store, scope, request, available) {
  const { runId, options } = request
  requireState(agent.resumeTurn && options?.mode === undefined)
  const view = await history(store, { ...scope, maxRuns: request.maxRuns })
  const evidence = view.evidence(runId)
  const latest = view.runs.find(run => run.runId === runId)
  requireState(evidence.atHead && evidence.checkpointed && view.agent.activeRunId == null &&
    (latest.status === "cancelled" || latest.status === "error") &&
    view.runs.every(run => run === latest || run.turnNumber < latest.turnNumber))
  await view.checkpoint(runId, "latest")
  requireState(available())
  return agent.resumeTurn(options)
}

function session(platform, agent, store, scope) {
  let active
  let closing
  let uncertain = false
  function close() {
    closing ??= operation("close", () => dispose(agent))
    return closing
  }
  async function start(request) {
    if (closing || active || uncertain) throw new Error("Cursor session unavailable")
    const claim = {}
    active = claim
    try {
      const run = await operation("start", () => {
        switch (request.kind) {
          case "send": return agent.send(request.message, request.options)
          case "summarize": return agent.summarize()
          case "resume": return resume(agent, store, scope, request, () => !closing)
          default: throw new Error("Unknown Cursor operation")
        }
      })
      requireState(run.agentId === scope.agentId && id(run.id))
      if (closing) {
        await operation("cancel", () => run.cancel())
        throw new Error("Cursor session closed")
      }
      return turn(run, () => !closing && active === claim, () => {
        if (active === claim) active = undefined
      })
    } catch (error) {
      // Failure after dispatch can leave native work. Reconcile before
      // opening another session. Never submit the same request again here.
      uncertain = true
      throw error
    }
  }
  return { agent, platform, start, close }
}

function turn(run, current, release) {
  let completion
  let cancellation
  let streaming = false
  function wait() {
    completion ??= operation("wait", async () => {
      const result = await run.wait()
      requireState(result.id === run.id && ["finished", "cancelled", "error"].includes(result.status))
      release()
      return result
    })
    return completion
  }
  async function* stream() {
    requireState(!streaming && current())
    streaming = true
    try {
      yield* run.stream()
    } catch {
      throw new Error("Cursor stream failed")
    }
  }
  function cancel() {
    if (!current()) throw new Error("Cursor run no longer active")
    cancellation ??= operation("cancel", () => run.cancel())
    return cancellation
  }
  function steer(text) {
    return operation("steer", async () => {
      requireState(current() && !cancellation && typeof text === "string" && text.trim())
      if (!run.steer) return { outcome: "unsupported" }
      const reply = await run.steer(text)
      if (reply === "complete_delivered") return { outcome: "delivered" }
      if (reply === "revert_to_followup") return { outcome: "declined" }
      requireState(reply?.outcome === "queued")
      if (reply.run !== undefined) {
        requireState(reply.run.agentId === run.agentId && id(reply.run.id) !== run.id)
      }
      return reply
    })
  }
  return { run, wait, stream, cancel, steer }
}
