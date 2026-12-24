// A trusted application supplies the interpreter, Effect runner, tools,
// storage and policy. Only JSON bindings cross into the cell.
export class Failure extends Error {
  constructor(reason) {
    super("Code Mode " + reason)
    this.reason = reason
  }
}

function check(condition, reason) {
  if (!condition) throw new Failure(reason)
}

const valid = value => typeof value === "string" && value.trim().length > 0
function copy(value) {
  try { return structuredClone(value) }
  catch { throw new Failure("input") }
}
function opaque(error) {
  return error instanceof Failure ? error : new Failure("failed")
}

function gate({ run, scope, revision, current, authorize }, paused, parent) {
  check(valid(scope) && valid(revision) &&
    typeof run === "function" && typeof current === "function" && typeof authorize === "function",
    "configuration")
  const stop = new AbortController()
  const signal = parent === undefined ? stop.signal : AbortSignal.any([stop.signal, parent])
  function live() {
    check(!signal.aborted && !paused(), "closed")
    if (current() !== true) {
      stop.abort()
      throw new Failure("revoked")
    }
  }
  async function admit(action, details) {
    live()
    const allowed = await authorize({ scope, revision, action, ...copy(details) }, signal)
    live()
    check(allowed === true, "declined")
  }
  async function perform(effect) {
    live()
    const value = await run(effect, { signal })
    live()
    return value
  }
  return { stop, signal, live, admit, perform }
}

// Run a single program without retaining cell state. Extensions are
// selected per run from the trusted runtime, never from script bindings.
export async function execute(options, code, bindings, signal) {
  const { runtime, extensions = [] } = options
  check(typeof code === "string", "input")
  check(Array.isArray(extensions) && extensions.every(ext => valid(ext?.name)), "configuration")
  const selected = [...extensions]
  const input = copy(bindings)
  const { stop, admit, perform } = gate(options, () => false, signal)
  try {
    await admit("execute", { code, bindings: input, extensions: selected.map(ext => ext.name) })
    return await perform(runtime.execute(code, input, { extensions: selected }))
  } catch (error) {
    throw opaque(error)
  } finally {
    stop.abort()
  }
}

export async function open(options) {
  const { CodeMode, run, runtime, scope, revision, maxBytes, store, bindings, ticket, claim, extensions } = options
  check(Number.isSafeInteger(maxBytes) && maxBytes > 0, "configuration")
  check(extensions === undefined || Array.isArray(extensions), "configuration")
  const services = extensions === undefined ? { store } : { store, extensions: [...extensions] }
  let session, pending, running, busy, pausing, suspended
  const { stop, signal, live, admit, perform } = gate(options, () => suspended)

  function checkpoint(kind, state) {
    const bytes = CodeMode.toBytes(state)
    check(bytes.byteLength <= maxBytes, "size")
    return { scope, revision, kind, bytes }
  }

  try {
    if (ticket === undefined) {
      const initial = copy(bindings)
      await admit("open", { bindings: initial })
      session = runtime.experimental.session(initial, services)
    } else {
      check(valid(ticket) && bindings === undefined && typeof claim === "function", "configuration")
      await admit("restore", { ticket })
      // The application authenticates and consumes the ticket atomically.
      const saved = await claim({ scope, revision, ticket }, signal)
      live()
      check(saved?.scope === scope && saved.revision === revision &&
        saved.bytes instanceof Uint8Array && saved.bytes.byteLength <= maxBytes, "record")
      const bytes = new Uint8Array(saved.bytes)
      if (saved.kind === "idle") {
        session = await perform(runtime.experimental.restore(bytes, services))
      } else {
        check(saved.kind === "suspended", "record")
        const restored = await perform(runtime.experimental.resume(bytes, services))
        check(restored.programs.length === 1, "record")
        session = restored.session
        pending = restored.programs[0]
      }
    }
  } catch (error) {
    stop.abort()
    throw opaque(error)
  }

  async function exclusive(action, details, work) {
    check(!busy && !pausing, "busy")
    check(!pending || action === "resume", "pending")
    const done = Promise.withResolvers()
    busy = done.promise
    try {
      await admit(action, details)
      live()
      return await work()
    } catch (error) {
      throw opaque(error)
    } finally {
      running = undefined
      busy = undefined
      done.resolve()
    }
  }

  async function execute(program) {
    running = program
    try {
      const result = await perform(program.run())
      if (result.ok !== "suspended") return result
      // Only the original caller receives the continuation.
      suspended = true
      return { ok: "suspended", record: checkpoint("suspended", result.state) }
    } catch (error) {
      // No implicit re-execution after a lost outcome.
      stop.abort()
      throw error
    }
  }

  return Object.freeze({
    async evaluate(code, values, runId) {
      check(typeof code === "string" && (runId === undefined || valid(runId)), "input")
      const input = copy(values)
      return exclusive("evaluate", { code, bindings: input, runId },
        () => execute(session.program(code, input, { runId })))
    },
    async resume() {
      check(pending, "idle")
      return exclusive("resume", { runId: pending.runId }, () => {
        const { program } = pending
        pending = undefined
        return execute(program)
      })
    },
    async suspend() {
      check(running && !pausing, "idle")
      const active = running
      const done = Promise.withResolvers()
      pausing = done.promise
      try {
        await admit("suspend")
        check(running === active, "idle")
        // A refusal (e.g. an ordinary host call in progress) leaves it live.
        await run(session.suspend({ maxBytes }), { signal })
      } catch (error) {
        throw opaque(error)
      } finally {
        pausing = undefined
        done.resolve()
      }
    },
    save() {
      return exclusive("save", {}, async () =>
        checkpoint("idle", await perform(session.save({ maxBytes }))))
    },
    bindings() {
      return exclusive("bindings", {}, () => structuredClone(session.bindings()))
    },
    unload(names) {
      const selected = copy(names)
      return exclusive("unload", { names: selected }, () => perform(session.unload(selected)))
    },
    trim(options) {
      const selected = copy(options)
      return exclusive("trim", { options: selected }, () => perform(session.trim(selected)))
    },
    async close() {
      stop.abort()
      await Promise.all([busy, pausing])
    },
  })
}
