// Pass a trusted @muse-code/sdk namespace and a host-owned transport.
// Events and the SDK connection are private to the caller.
const fail = () => { throw new Error("Invalid or stale Muse operation") }
const id = value => typeof value === "string" && value.trim() && !/[\0-\x1f]/.test(value) ? value : fail()
const key = (session, approval) => JSON.stringify([id(session), id(approval)])

function inspect(params) {
  const { approvalId, currentRequirementId: requirement, availableChoices } = params
  if (requirement?.approvalId !== approvalId || !Number.isSafeInteger(requirement.sourceIndex) ||
      requirement.sourceIndex < 0 || !Array.isArray(availableChoices) || !availableChoices.length) fail()
  const choices = new Map()
  for (const choice of availableChoices) {
    const choiceId = id(choice.choiceId)
    if (choices.has(choiceId)) fail()
    choices.set(choiceId, {
      scope: id(choice.scope), decision: id(choice.decision), feedback: choice.acceptsFeedback === true
    })
  }
  return { requirement: structuredClone(requirement), choices }
}

// Replacing or withdrawing a proposal spends its old ticket, even if
// the provider later offers the same choice IDs.
function track(connection, events, limit) {
  const pending = new Map()
  let retired = false
  let ready = false
  const clear = sessionId => {
    for (const [name, current] of pending) {
      if (current.session === sessionId) pending.delete(name)
    }
  }
  const retire = () => {
    retired = true
    pending.clear()
  }
  connection.closed.then(retire, retire)
  connection.onProtocolError(error => {
    retire()
    events.protocolError?.(error)
  })
  if (events.serverRequest) connection.onServerRequest(request => {
    if (!ready || retired) fail()
    return events.serverRequest(request)
  })
  connection.onNotification(frame => {
    if (!ready || retired) {
      retire()
      return
    }
    const { method, params } = frame
    let proposal
    if (method === "session/closed") clear(params?.sessionId)
    if (["approval/requested", "approval/updated", "approval/resolved"].includes(method)) {
      try {
        const name = key(params.sessionId, params.approvalId)
        const old = pending.get(name)
        pending.delete(name)
        if (method !== "approval/resolved" && !retired) {
          if (pending.size >= limit || (method === "approval/updated" && !old)) fail()
          const snapshot = structuredClone(method === "approval/updated"
            ? { ...old.snapshot, ...params } : params)
          const { choices, requirement } = inspect(snapshot)
          const ticket = Object.freeze({ session: snapshot.sessionId, approval: snapshot.approvalId })
          pending.set(name, { ticket, snapshot, choices, requirement, session: ticket.session })
          proposal = { ticket, request: structuredClone(snapshot) }
        }
      } catch {
        // A malformed event cannot leave a previous decision live.
        pending.clear()
        events.invalidApproval?.()
      }
    }
    events.notification?.(frame, proposal)
  })

  function command(method, params, commandId) {
    if (retired || !params || typeof params !== "object" || Array.isArray(params) || Object.hasOwn(params, "commandId")) fail()
    // A host may supply a persisted id for explicit reconciliation.
    const handle = commandId === undefined ? connection.mintCommandId() : id(commandId)
    return { commandId: handle,
      reply: connection.command(id(method), structuredClone(params), { commandId: handle, maxAttempts: 1 })
        .catch(error => {
          events.commandError?.(handle, error)
          throw new Error("Muse command failed")
        }) }
  }

  function decide(ticket, choice, commandId) {
    const name = key(ticket.session, ticket.approval)
    const current = pending.get(name)
    if (!current || current.ticket !== ticket) fail()
    const entry = current.choices.get(choice.choiceId)
    if (!entry || entry.decision !== choice.decision || entry.scope !== choice.scope) fail()
    const params = {
      sessionId: ticket.session, approvalId: ticket.approval,
      requirementId: current.requirement, choiceId: choice.choiceId
    }
    if (choice.feedback !== undefined) {
      if (!entry.feedback || typeof choice.feedback !== "string") fail()
      params.feedback = choice.feedback
    }
    pending.delete(name)
    return command("approval/decide", params, commandId)
  }

  function activate() {
    if (retired) fail()
    ready = true
  }
  return { retire, activate, command, decide, forget: clear }
}

// No spawn, profile selection, workspace trust, retries or provider
// instructions are implied. The host owns the transport's shutdown.
export async function connect(sdk, transport, initialization, options = {}) {
  const limit = options.pendingLimit ?? 128
  if (!Number.isSafeInteger(limit) || limit < 0) fail()
  const connection = new sdk.Connection(transport, options.connection)
  const { retire, activate, ...controls } = track(connection, options.events ?? {}, limit)
  const close = () => {
    retire()
    return connection.close()
  }
  try {
    const info = await connection.request("initialize", initialization)
    const fingerprint = id(info.schema?.fingerprint)
    if (!Array.isArray(info.grantedCapabilities) ||
        (options.fingerprint !== undefined && fingerprint !== options.fingerprint)) fail()
    if (options.review && await options.review(structuredClone(info)) !== true) fail()
    activate()
    connection.notify("initialized")
    await connection.flush()
    return { connection, info, ...controls, close }
  } catch (error) {
    await close().catch(() => {})
    options.events?.startupError?.(error)
    throw new Error("Muse initialization failed")
  }
}

// Optional, explicit presets. The host selects all workspace grants and
// supplies any instance override separately from the inherited environment.
export function environment(inherited, overrides = {}) {
  const filtered = Object.create(null)
  for (const key of Object.keys(inherited)) {
    if (key.toUpperCase() !== "META_API_KEY") filtered[key] = inherited[key]
  }
  return { ...filtered, MUSE_NO_AUTO_UPDATE: "1", ...overrides }
}

export function preset(mode, { trust = false, logging = false } = {}) {
  const args = ["serve"]
  if (mode === "readOnly") {
    args.push("--disable-write", "--disable-shell")
    if (!logging) args.push("--no-session-log")
    return { args, requestedCapabilities: [] }
  }
  if (trust !== true) fail()
  args.push("--trust-workspace")
  let permissionProfile
  switch (mode) {
    case "supervised": permissionProfile = ":ask-me"; break
    case "auto": permissionProfile = ":auto-review"; break
    case "full":
      permissionProfile = ":unrestricted"
      args.push("--disable-sandbox")
      break
    default: fail()
  }
  const approvalMode = mode === "full" ? "allowAll" : "promptUnmatched"
  return { args, requestedCapabilities: ["sessionMcp"], permissionProfile, approvalMode }
}

// The SDK owns its process group and acknowledges initialize itself.
// Refuse early traffic instead of handing it to an unreviewed consumer.
export async function spawn(sdk, launch, initialization, options = {}) {
  const { timeoutMs, signal, events = {}, pendingLimit = 128 } = options
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 2147483647 ||
      !Number.isSafeInteger(pendingLimit) || pendingLimit < 0 ||
      !launch?.env || !Array.isArray(launch.args) || signal?.aborted) fail()
  const { isAbsolute } = await import("node:path")
  if (!isAbsolute(id(launch.command)) || !isAbsolute(id(launch.cwd)) || signal?.aborted) fail()

  let child, timer, closing, controls
  const close = () => {
    controls?.retire()
    return closing ??= child.close().catch(() => { throw new Error("Muse shutdown failed") })
  }
  let stop
  const interrupted = new Promise((_, reject) => { stop = () => reject(new Error("Muse startup interrupted")) })
  try {
    child = sdk.spawnMspConnection(launch)
    child.onNotification(stop)
    child.onProtocolError(stop)
    timer = setTimeout(stop, timeoutMs)
    signal?.addEventListener("abort", stop, { once: true })
    if (signal?.aborted) fail()
    const ended = child.exited.then(stop, stop)
    const ready = await Promise.race([child.initialize(initialization), interrupted])
    const info = ready.initializeResult
    if (info?.schema?.version !== 1 || !Array.isArray(info.grantedCapabilities) ||
        (options.fingerprint !== undefined && info.schema.fingerprint !== options.fingerprint)) fail()
    if (options.review && await Promise.race([
      options.review(structuredClone(info)), interrupted
    ]) !== true) fail()
    if (signal?.aborted) fail()
    controls = track(ready.connection, events, pendingLimit)
    controls.activate()
    void ended.then(controls.retire)
    const { command, decide, forget } = controls
    return { connection: ready.connection, info, command, decide, forget, close, exited: child.exited }
  } catch (error) {
    if (child) await close()
    events.startupError?.(error)
    throw new Error("Muse initialization failed")
  } finally {
    clearTimeout(timer)
    signal?.removeEventListener("abort", stop)
  }
}

// Open exactly the authorized session. Never turn a failed resume into a
// fresh session or retry an uncertain command. Keep IDs for reconciliation.
export function session(host, operation, params, { mode, commandId, modeCommandId } = {}) {
  if (operation !== "start" && operation !== "resume") fail()
  const sessionId = id(params.sessionId)
  if (params.config?.mcpServers && !host.info.grantedCapabilities.includes("sessionMcp")) fail()
  if (mode !== undefined && !["allowAll", "promptUnmatched", "onRequest", "denyUnmatched"].includes(mode)) fail()
  if (operation === "resume" && Object.hasOwn(params, "approvalMode")) fail()
  if (operation === "start" && mode !== undefined && Object.hasOwn(params, "approvalMode")) fail()
  const update = operation === "resume" && mode !== undefined
  const modeId = update ? id(modeCommandId ?? host.connection.mintCommandId()) : undefined
  const first = id(commandId ?? host.connection.mintCommandId())
  if (first === modeId) fail()
  const initial = operation === "start" && mode !== undefined ? { ...params, approvalMode: mode } : params
  const opening = host.command("session/" + operation, initial, first)
  const reply = opening.reply.then(async result => {
    if (result?.session?.sessionId !== sessionId || result.history?.noneReason === "projectionUnavailable") fail()
    if (!update) return { result }
    const receipt = await host.command("session/setApprovalMode", { sessionId, mode }, modeId).reply
    if (receipt?.status !== "accepted" || receipt.commandId !== modeId || receipt.effectiveMode?.mode !== mode) fail()
    return { result, receipt }
  })
  return { commandId: first, modeCommandId: modeId, reply }
}
