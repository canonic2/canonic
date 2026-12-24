// Application-owned, one-shot execution of an unattended Code Mode program.
// The host binds the interpreter, current tool inventory and isolated services.
const denied = new Set([
  "automation.create", "automation.update", "automation.pause",
  "automation.resume", "automation.delete", "opencode.session.move",
])
const text = value => typeof value === "string" && value.trim().length > 0
const ceiling = 32 * 1024

class Failure extends Error {
  constructor(reason) {
    super("Automation " + reason)
    this.reason = reason
  }
}
function requireValue(ok, reason) {
  if (!ok) throw new Failure(reason)
}

function examine({ CodeMode, prepare, Result }, code) {
  requireValue(text(code), "source")
  const program = prepare(code)
  requireValue(program.ok, "source")
  const scan = CodeMode.scanProgram(program.script.ast, ["Bun", "fetch"], ["slice"])
  requireValue(Result.isSuccess(scan), "source")
  const { tools, globals, modules } = scan.success
  requireValue(!tools.some(path => denied.has(path)), "forbidden")
  const uses = []
  for (const [global, references] of globals) {
    for (const entry of references) {
      uses.push({ global, member: entry.member, results: Array.from(entry.resultMembers) })
    }
  }
  return { program, manifest: { code, tools, uses, modules: Array.from(modules) } }
}

// Discovery has no side effects. Review these exact capabilities and bind
// approval to the source, agent, owner and inventory generation at creation.
export function inspect(options, code) {
  try { return examine(options, code).manifest }
  catch (error) { throw error instanceof Failure ? error : new Failure("source") }
}

// Re-scan the original source at dispatch. Resolve one tool per path with
// its actual permission action. No tool, extension or model is implicit.
export async function execute(options, invocation, parent) {
  const control = new AbortController()
  try {
    const { CodeMode, run, current, authorize, resolve, scope, revision,
      extensions = [], hooks } = options
    const limits = { ...options.limits }
    const selected = [...extensions]
    const { code, operation, timeout } = invocation
    const bindings = structuredClone(invocation.bindings)
    requireValue(text(operation) && text(scope) && text(revision) && text(bindings.sessionID), "input")
    requireValue(Number.isSafeInteger(limits.timeoutMs) && limits.timeoutMs > 0 &&
      Number.isSafeInteger(limits.maxToolCalls) && limits.maxToolCalls >= 0, "limits")
    const until = AbortSignal.timeout(limits.timeoutMs)
    const signal = AbortSignal.any([control.signal, until, ...(parent ? [parent] : [])])
    function live() {
      requireValue(!signal.aborted, "stopped")
      requireValue(current() === true, "revoked")
    }
    live()
    const { manifest, program } = examine(options, code)
    const items = []
    const actions = new Set(["execute"])
    for (const path of manifest.tools) {
      const item = await resolve(path, signal)
      live()
      requireValue(item?.tool && text(item.action), "unavailable")
      items.push([path, item.tool])
      actions.add(item.action)
    }
    const review = { ...manifest, operation, scope, revision, timeout, bindings,
      actions: [...actions], extensions: selected.map(ext => ext.name), limits }
    const accepted = await authorize(structuredClone(review), signal)
    live()
    requireValue(accepted === true, "declined")
    const runtime = CodeMode.make({ tools: Object.fromEntries(items), extensions: selected, hooks,
      limits: { ...limits, maxOutputBytes: Math.min(limits.maxOutputBytes ?? ceiling, ceiling) } })
    if (program.inputs) bindings.inputs = program.inputs
    const effect = runtime.execute(program.script, bindings, { extensions: selected, runId: operation })
    const result = await run(effect, { signal })
    live()
    requireValue(result.ok === true && !result.truncated, "result")
    return { value: result.value ?? null, logs: result.logs ?? [] }
  } catch (error) {
    throw error instanceof Failure ? error : new Failure("execution")
  } finally {
    control.abort()
  }
}
