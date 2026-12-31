// The parent sends only events already approved for this plugin. Each
// consumer owns its own queue, filters and cancellation boundary.
export function events(capacity) {
  const listeners = new Set()
  let closed = false

  function subscribe({ signal, types } = {}) {
    if (closed || !Number.isSafeInteger(capacity) || capacity < 1) throw Error()
    if (types !== undefined && (!Array.isArray(types) || types.some(t => typeof t !== "string"))) throw Error()
    const filter = types && new Set(types)
    const queue = []
    let waiting
    function end() {
      listeners.delete(listener)
      signal?.removeEventListener("abort", end)
      queue.length = 0
      waiting?.({ done: true })
      waiting = undefined
    }
    const listener = {
      end,
      accepts: key => !filter || filter.has(key),
      full: () => !waiting && queue.length >= capacity,
      send(value) {
        const message = { value: structuredClone(value), done: false }
        if (waiting) waiting(message)
        else queue.push(message)
        waiting = undefined
      }
    }
    if (!signal?.aborted) {
      signal?.addEventListener("abort", end, { once: true })
      listeners.add(listener)
    }
    return {
      [Symbol.asyncIterator]() { return this },
      async next() {
        if (!listeners.has(listener)) return { done: true }
        if (waiting) throw Error()
        if (queue.length) return queue.shift()
        return new Promise(resolve => { waiting = resolve })
      },
      async return() { end(); return { done: true } }
    }
  }

  return {
    subscribe,
    async send(event, commit) {
      if (closed || !capacity || !event?.type || typeof event.type !== "string" || event.type === "server.connected") throw Error()
      const selected = [...listeners].filter(listener => listener.accepts(event.type))
      if (selected.some(listener => listener.full())) return { full: true }
      commit?.()
      for (const listener of selected) listener.send(event)
      await new Promise(resolve => setImmediate(resolve))
      return { delivered: selected.length }
    },
    close() {
      closed = true
      for (const listener of listeners) listener.end()
    }
  }
}
