// Document one local run's task activity. No child controls, persistence,
// generated IDs or dispatch. Every returned payload is private to the host.
function check(ok) {
  if (!ok) throw new Error("Invalid Cursor task update")
}

function key(value) {
  check(typeof value === "string" && value.trim() && !/[\x00-\x1f]/.test(value))
  return value
}

function outcome(call) {
  if (call.result?.status === "error") return "failed"
  if (call.result?.status !== "success") return "unknown"
  const value = call.result.value
  if (call.type === "shell") {
    if (!Number.isInteger(value?.exitCode)) return "unknown"
    if (value.exitCode !== 0 || value.signal) return "failed"
  }
  if (call.type === "task") {
    if (typeof value?.isBackground !== "boolean") return "unknown"
    if (value.isBackground) return "background"
  }
  return "completed"
}

const calls = new Set(["partial-tool-call", "tool-call-started", "tool-call-completed"])

function tool(task, update, out) {
  const toolId = key(update.callId)
  const name = key(update.toolCall.type)
  const previous = task.tools.get(toolId)
  if (previous) {
    check(previous.name === name)
    if (previous.status !== "running") return
  }
  const status = update.type === "tool-call-completed" ? outcome(update.toolCall) : "running"
  task.tools.set(toolId, { name, status })
  out.push({ type: "tool", callId: task.id, toolId, status, tool: update.toolCall })
}

function delta(task, update, out) {
  if (calls.has(update.type)) return tool(task, update, out)
  if (update.type === "text-delta" || update.type === "thinking-delta") {
    check(typeof update.text === "string")
    if (update.type === "text-delta") task.fragments.push(update.text)
  }
  out.push({ type: "delta", callId: task.id, update })
}

// Saved steps use a different envelope. Reconcile by tool ID and by the
// ordered assistant text already seen, leaving raw steps available to the host.
function report(task, result, out) {
  const steps = result.conversationSteps ?? []
  check(Array.isArray(steps))
  const live = task.fragments.join("")
  let offset = 0
  for (const step of steps) {
    const text = step?.assistantMessage?.text
    if (typeof text === "string" && text.length) {
      const seen = live.slice(offset, offset + text.length)
      const consumed = text.startsWith(seen) ? seen.length : 0
      offset += consumed
      if (consumed < text.length) {
        out.push({ type: "saved_text", callId: task.id, text: text.slice(consumed) })
      }
    }
    const saved = step?.toolCall
    if (!saved) continue
    const toolId = key(saved.toolCallId)
    const previous = task.tools.get(toolId)
    if (previous && previous.status !== "running") continue
    const parts = Object.entries(saved).filter(([name]) => name.endsWith("ToolCall"))
    const value = parts.length === 1 ? parts[0][1]?.result : undefined
    if (!value && previous) continue
    let status = "unknown"
    if (value?.error != null) status = "failed"
    else if (value?.success != null) {
      status = parts[0][0] === "shellToolCall"
        ? outcome({ type: "shell", result: { status: "success", value: value.success } })
        : "completed"
    }
    task.tools.set(toolId, { status })
    out.push({ type: "saved_tool", callId: task.id, toolId, status, step })
  }
  if (typeof result.resultSuffix === "string" && result.resultSuffix.trim()) {
    out.push({ type: "suffix", callId: task.id, text: result.resultSuffix })
  }
}

function settle(task, status, out, detail) {
  for (const [toolId, tool] of task.tools) {
    if (tool.status !== "running") continue
    const ended = status === "cancelled" || status === "failed" ? status : "interrupted"
    out.push({ type: "tool", callId: task.id, toolId, status: ended })
  }
  task.tools.clear()
  task.fragments = []
  task.settled = true
  out.push({ type: "task", callId: task.id, status, model: task.model, ...detail })
}

// Use one tracker per send. Budgets include completed tasks and repeated
// partials within this run. A malformed stream cannot be resumed piecemeal.
export function tasks({ maxTasks, maxBytes }) {
  check([maxTasks, maxBytes].every(n => Number.isSafeInteger(n) && n > 0))
  const children = new Map()
  let remaining = maxBytes
  let closed = false
  function apply(update) {
    const nested = update.type === "tool-call-delta"
    if (!nested && !(calls.has(update.type) && update.toolCall?.type === "task")) return []
    const id = key(update.callId)
    const modelCallId = key(update.modelCallId)
    let task = children.get(id)
    if (task) check(task.modelCallId === modelCallId)
    if (task?.settled || (nested && !task)) return []
    remaining -= Buffer.byteLength(JSON.stringify(update))
    check(remaining >= 0)
    const out = []
    if (nested) {
      delta(task, update.taskUpdate, out)
      return out
    }

    if (!task) {
      check(children.size < maxTasks)
      task = { id, modelCallId, tools: new Map(), fragments: [], model: null }
      children.set(id, task)
    }
    const { args, result } = update.toolCall
    if (args.model?.trim()) task.model = args.model.trim()
    if (update.type !== "tool-call-completed") {
      out.push({ type: "task", callId: id, status: "running", model: task.model, args })
      return out
    }
    if (result?.status === "success") report(task, result.value, out)
    settle(task, outcome(update.toolCall), out, { args, result })
    return out
  }
  function observe({ update }) {
    check(!closed)
    try {
      return apply(update)
    } catch {
      closed = true
      children.clear()
      throw new Error("Cursor task stream rejected")
    }
  }
  function finish(status) {
    check(!closed && ["finished", "error", "cancelled"].includes(status))
    closed = true
    const last = status === "finished" ? "idle" : status === "error" ? "failed" : "cancelled"
    const out = []
    for (const task of children.values()) {
      if (!task.settled) settle(task, last, out)
    }
    children.clear()
    return out
  }
  return { observe, finish }
}
