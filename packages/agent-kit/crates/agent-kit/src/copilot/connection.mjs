// Local and attached Copilot SDK sessions. The host supplies a configured
// client and chooses runtime, account, session options and all callbacks.
import { isDeepStrictEqual } from "node:util"

const owners = new WeakMap()

// One projection per native session. The caller binds the parent context
// on delivery, including during replay. Keep text in the caller's journal.
export function childRuns({ maxEvents }) {
  valid(Number.isSafeInteger(maxEvents) && maxEvents > 0)
  const seen = new Set()
  const children = new Map()
  const key = value => {
    valid(id(value).length <= 512)
    return value
  }
  function start(event, parent, child) {
    const run = key(parent?.run)
    const lane = key(parent?.lane)
    const node = key(parent?.node)
    const startedAt = event.occurredAt ?? event.timestamp
    if (startedAt !== undefined) key(startedAt)
    return { child, run, lane, node, startedAt, status: "running" }
  }
  function finish(state, status) {
    state.owner = { ...state.owner, status }
    return { ...state.owner, kind: "status" }
  }
  // A resumed child may send its last reply without another
  // subagent.completed. Parent assistant.idle can still have live jobs.
  function idle(event) {
    const eventId = key(event.id)
    if (seen.has(eventId) || event.data.mode === "autopilot") return []
    valid(seen.size < maxEvents)
    seen.add(eventId)
    const updates = []
    for (const state of children.values()) {
      if (state.owner.status !== "running") continue
      if (event.data.aborted) updates.push(finish(state, "cancelled"))
      else if (state.answered) updates.push(finish(state, "completed"))
    }
    return updates
  }
  return function project(event, parent) {
    const type = event.type
    if (!event.agentId && type === "session.idle") return idle(event)
    if (!event.agentId || !["subagent.started", "subagent.completed", "subagent.failed",
      "user.message", "assistant.message", "assistant.message_delta"].includes(type)) return []
    const child = key(event.agentId)
    const eventId = key(event.id)
    if (seen.has(eventId)) return []
    valid(seen.size < maxEvents)
    const data = event.data
    const state = children.get(child)
    const starting = type === "subagent.started"
    const prompt = type === "user.message"
    const terminal = type === "subagent.completed" || type === "subagent.failed"
    if (!state && !starting && !prompt) return []
    const call = data.toolCallId == null ? undefined : key(data.toolCallId)
    if (terminal && call && state.call && call !== state.call) return []
    const message = prompt ? data.messageId : data.originatingMessageId
    if (message != null) key(message)
    if (!prompt && !starting && message && state.message && message !== state.message) return []
    const updates = []
    let active = state
    if (starting || prompt) {
      // Opening a parent turn alone does not move its busy children.
      // A delivered assignment binds the new owner before the prompt.
      const move = !state || state.owner.status !== "running"
        || (starting && call !== state.call)
        || (prompt && state.prompted && parent && state.owner.run !== parent.run)
      if (move) {
        const owner = start(event, parent, child)
        active = { owner, call, prompted: false }
        updates.push({ ...owner, kind: "status" })
      }
      if (prompt) {
        active.message = message
        active.prompted = true
        active.answered = false
      }
    } else if (terminal) {
      if (state.owner.status !== "running") return []
      const status = type === "subagent.failed" ? "failed" : data.cancelled ? "cancelled" : "completed"
      updates.push(finish(active, status))
    } else if (type === "assistant.message") {
      active.answered = Boolean(data.content?.trim()) && !data.toolRequests?.length
    }
    if (!starting && !terminal) {
      updates.push({ ...active.owner, kind: prompt ? "prompt" : "reply", event })
    }
    children.set(child, active)
    seen.add(eventId)
    return updates
  }
}

function valid(value) {
  if (!value) throw new Error("Invalid or stale Copilot operation")
}
function id(value) {
  valid(typeof value === "string" && value.trim() && !/[\x00-\x1f]/.test(value))
  return value
}
async function attempt(name, action) {
  try {
    return await action()
  } catch {
    throw new Error("Copilot " + name + " failed")
  }
}

function unique(items, key) {
  valid(Array.isArray(items))
  const all = new Map()
  for (const item of items) {
    const name = id(item[key])
    valid(!all.has(name))
    all.set(name, item)
  }
  return all
}

// Later SDK events may invalidate a reviewed set of checkpoints. A
// preview is single-use even if the underlying write fails or times out.
function recovery(client, session, read, write, revision) {
  function fork({ toEventId, name } = {}) {
    return write("fork", async () => {
      const result = await client.rpc.sessions.fork({
        sessionId: session.sessionId,
        ...(toEventId === undefined ? {} : { toEventId: id(toEventId) }),
        ...(name === undefined ? {} : { name: id(name) })
      })
      valid(id(result.sessionId) !== session.sessionId)
      return result
    })
  }
  function review(eventId, mode) {
    return read("preview", async () => {
      id(eventId)
      valid(mode === "conversation" || mode === "conversation-and-files")
      const history = session.rpc.history
      const start = revision()
      async function inspect() {
        const catalog = await history.listRewindPoints()
        const point = unique(catalog.points, "eventId").get(eventId)
        valid(point && !catalog.unavailableReason)
        if (mode === "conversation") return { catalog, point }
        valid(catalog.fileChangeTrackingEnabled === true && point.canRestoreFiles === true)
        const files = await history.previewRewind({ eventId })
        valid(files.available === true && Array.isArray(files.files) && files.fileCount === files.files.length)
        return { catalog, point, files }
      }
      const before = structuredClone(await inspect())
      valid(start === revision())
      let used = false
      function commit() {
        if (used) throw new Error("Spent Copilot review")
        used = true
        return write("rewind", async () => {
          valid(start === revision() && isDeepStrictEqual(before, await inspect()) && start === revision())
          // A failed truncation can leave restored files in place. Preserve
          // the native outcome and every skipped path for reconciliation.
          const result = await history.rewind({ eventId, mode })
          id(result.outcome)
          return result
        })
      }
      return { mode, ...structuredClone(before), commit }
    })
  }
  return { fork, review }
}

function tasks(session, read, write) {
  const rpc = session.rpc.tasks
  return () => read("tasks", async () => {
    const snapshot = structuredClone((await rpc.list()).tasks)
    const entries = unique(snapshot, "id")
    const spent = new Set()
    return {
      tasks: structuredClone(snapshot),
      cancel(taskId) {
        return write("cancel task", async () => {
          const before = entries.get(id(taskId))
          valid(before && !spent.has(taskId) && ["running", "idle"].includes(before.status))
          spent.add(taskId)
          const current = unique((await rpc.list()).tasks, "id").get(taskId)
          valid(isDeepStrictEqual(before, current))
          const result = await rpc.cancel({ id: taskId })
          valid(typeof result.cancelled === "boolean")
          return result
        })
      }
    }
  })
}

// Some prompts predate attachment. Reconstruct them on demand from the
// runtime, keeping policy decisions and human waiting outside any RPC.
function pendingRequests(session, state, read) {
  const { permissions, ui } = session.rpc
  const routes = {
    permission: [async () => (await permissions.pendingRequests()).items,
      "result", permissions.handlePendingPermissionRequest],
    user_input: [async () => (await ui.snapshot()).pendingUserInputRequests,
      "response", ui.handlePendingUserInput],
    exit_plan_mode: [async () => (await ui.snapshot()).pendingExitPlanModeRequests,
      "response", ui.handlePendingExitPlanMode],
    elicitation: [async () => (await ui.snapshot()).pendingElicitationRequests,
      "result", ui.handlePendingElicitation]
  }

  return (kind, limits) => read("pending requests", async () => {
    valid(typeof kind === "string" && Object.hasOwn(routes, kind))
    const { maxRequests, maxBytes } = limits
    valid(Number.isSafeInteger(maxRequests) && maxRequests > 0)
    valid(Number.isSafeInteger(maxBytes) && maxBytes > 0)
    const [list, field, respond] = routes[kind]
    async function current() {
      const items = await list()
      valid(Array.isArray(items) && items.length <= maxRequests)
      valid(Buffer.byteLength(JSON.stringify(items)) <= maxBytes)
      const all = unique(items, "requestId")
      for (const item of items) valid(item.request && typeof item.request === "object")
      return all
    }

    const before = state.requests.get(kind)
    const withdrawals = state.withdrawals
    const items = await current()
    valid(!state.closed && state.withdrawals === withdrawals && before === state.requests.get(kind))
    const next = new Map()
    for (const [requestId, item] of items) {
      const previous = before?.get(requestId)
      const same = isDeepStrictEqual(previous?.item, item)
      next.set(requestId, same ? previous : { item, spent: false })
    }
    state.requests.set(kind, next)
    return Array.from(next, ([requestId, entry]) => {
      const owns = () => state.requests.get(kind)?.get(requestId) === entry
      function reply(answer, decisionContext) {
        return read("answer", async () => {
          valid(owns() && !entry.spent && answer && typeof answer === "object")
          const params = structuredClone({
            requestId, [field]: answer,
            ...(decisionContext === undefined ? {} : { decisionContext })
          })
          entry.spent = true
          const latest = (await current()).get(requestId)
          valid(owns() && isDeepStrictEqual(entry.item, latest))
          state.revision++
          const outcome = await respond(params)
          valid(typeof outcome.success === "boolean")
          return outcome
        })
      }
      return { ...structuredClone(entry.item), spent: entry.spent, reply }
    })
  })
}

function withdraw(state, event) {
  if (event && event.type !== "session.shutdown") {
    if (!event.type?.endsWith(".completed")) return
    const kind = event.type.slice(0, -".completed".length)
    if (!["permission", "user_input", "exit_plan_mode", "elicitation"].includes(kind)) return
    state.requests.get(kind)?.delete(event.data?.requestId)
  } else {
    state.requests.clear()
  }
  state.withdrawals++
}

function controls(client, session, state, release) {
  let closing
  let mutating = false
  const read = (name, fn) => attempt(name, async () => {
    valid(!state.closed)
    const value = await fn()
    valid(!state.closed)
    return value
  })
  const write = (name, fn) => attempt(name, async () => {
    valid(!mutating && !state.closed)
    mutating = true
    try {
      return await fn()
    } finally {
      state.revision++
      mutating = false
    }
  })
  const revision = () => {
    valid(!state.closed)
    return state.revision
  }
  function send(message) {
    return write("send", async () => id(await session.send(message)))
  }
  function interrupt() {
    withdraw(state)
    state.revision++
    return read("interrupt", () => session.abort())
  }
  function close() {
    if (closing) return closing
    valid(!mutating)
    state.closed = true
    withdraw(state)
    closing = attempt("detach", async () => {
      await session.disconnect()
      release()
    }).catch(error => {
      closing = undefined
      throw error
    })
    return closing
  }
  return {
    session, send, interrupt, close, tasks: tasks(session, read, write),
    pending: pendingRequests(session, state, read),
    ...recovery(client, session, read, write, revision),
    compact: options => write("compact", () => session.rpc.history.compact(options))
  }
}

// One live owner per client and session ID. Config is passed through,
// including SDK callbacks, tool definitions, instructions and model policy.
export function open(client, { mode, sessionId, options = {} }) {
  return attempt("open", async () => {
    valid(mode === "create" || mode === "resume")
    valid(!Object.hasOwn(options, "sessionId"))
    if (mode === "resume" || sessionId !== undefined) id(sessionId)
    const live = owners.get(client) ?? new Set()
    owners.set(client, live)
    let key = sessionId
    if (key !== undefined) {
      valid(!live.has(key))
      live.add(key)
    }
    const release = () => live.delete(key)
    const state = { closed: false, revision: 0, requests: new Map(), withdrawals: 0 }
    const onEvent = options.events?.onEvent
    const config = { ...options, events: { ...options.events, onEvent(event) {
      if (state.closed) return
      state.revision++
      withdraw(state, event)
      onEvent?.(event)
    } } }
    try {
      const session = mode === "resume"
        ? await client.resumeSession(key, config)
        : await client.createSession(key === undefined ? config : { ...config, sessionId: key })
      const actual = id(session.sessionId)
      if (key === undefined) {
        valid(!live.has(actual))
        key = actual
        live.add(key)
      }
      valid(key === actual)
      return controls(client, session, state, release)
    } catch (error) {
      state.closed = true
      release()
      throw error
    }
  })
}
