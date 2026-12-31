// A compatible transport for a caller-established binary WebSocket.
// The application first obtains a single-use upgrade through Browser.
export function binarySocket(socket) {
  if (socket?.readyState !== 1 || typeof socket.addEventListener !== "function" ||
      typeof socket.removeEventListener !== "function" || typeof socket.send !== "function" ||
      typeof socket.close !== "function") throw new TypeError("Expected a live browser socket")
  socket.binaryType = "arraybuffer"
  function listen(type, handler) {
    socket.addEventListener(type, handler)
    return () => socket.removeEventListener(type, handler)
  }
  return {
    get readyState() { return socket.readyState },
    get bufferedAmount() { return socket.bufferedAmount },
    send(bytes, written) {
      if (socket.readyState !== 1) throw new Error("Closed browser socket")
      socket.send(bytes)
      // WebSocket.send enqueues the message. The native frame writer
      // consults bufferedAmount independently before each data frame.
      if (written) queueMicrotask(() => written())
    },
    close: (code, reason) => socket.close(code, reason),
    terminate: () => typeof socket.terminate === "function" ? socket.terminate() : socket.close(),
    onMessage: fn => listen("message", event => {
      if (event.data instanceof ArrayBuffer) fn(new Uint8Array(event.data))
      else if (event.data instanceof Uint8Array || typeof event.data === "string") fn(event.data)
      else socket.close(4000, "Invalid browser payload")
    }),
    onError: fn => listen("error", () => fn(new Error("Browser socket failed"))),
    onClose: fn => listen("close", event => fn(event.code, event.reason))
  }
}

async function reviewed(approve, target, signal) {
  // Closing the attachment also settles callers whose reviewer is
  // waiting on a UI that no longer exists.
  const stop = Promise.withResolvers()
  const cancel = () => stop.resolve(false)
  signal.addEventListener("abort", cancel, { once: true })
  try {
    return await Promise.race([stop.promise, approve(target, signal)])
  } catch {
    return false
  } finally {
    signal.removeEventListener("abort", cancel)
  }
}

// Provide StreamMux from @opencode/plugin-browser/experimental/stream.
// The host reviews every destination and supplies heartbeat and buffer
// limits. No DNS, socket acquisition or write replay is implicit here.
export function browserStreams({ StreamMux }, socket, approve, options) {
  if (typeof approve !== "function" || socket?.readyState !== 1) {
    throw new TypeError("Expected a browser transport and target reviewer")
  }
  const lifetime = new AbortController()
  const mux = StreamMux.createClientMux(socket, options)
  const end = () => lifetime.abort()
  mux.closed.then(end, end)
  return {
    closed: mux.closed,
    activeStreams: mux.activeStreams,
    bufferedBytes: mux.bufferedBytes,
    ping: mux.ping,
    close() {
      end()
      mux.close()
    },
    async open({ host, port }, signal) {
      if (typeof host !== "string" || host.length < 1 || host.length > 253 ||
          /[^a-zA-Z0-9._:%-]/.test(host) ||
          !Number.isInteger(port) || port < 1 || port > 65535) {
        throw new TypeError("Invalid browser destination")
      }
      const target = Object.freeze({ host, port })
      const active = signal ? AbortSignal.any([lifetime.signal, signal]) : lifetime.signal
      active.throwIfAborted()
      const allowed = await reviewed(approve, target, active)
      active.throwIfAborted()
      if (allowed !== true || mux.isClosed()) throw new Error("Browser destination unavailable")
      return mux.openStream(target, active)
    }
  }
}
