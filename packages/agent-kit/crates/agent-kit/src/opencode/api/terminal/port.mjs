// One already-authorized terminal. For persistent PTYs supply the codec
// from @opencode/client/solid. Keep the newly opened socket private.
// This port never asks for control, opens a replacement or forwards input
// on its own. The host owns authentication, listener and socket deadlines.
function dimensions({ cols, rows }) {
  if (![cols, rows].every(n => Number.isInteger(n) && n > 0 && n <= 65535)) {
    throw new RangeError("Invalid terminal size")
  }
  return Object.freeze({ cols, rows })
}

function listen(socket, current, message, release) {
  const controller = new AbortController()
  const { signal } = controller
  function close() {
    if (signal.aborted) return
    socket.removeEventListener("message", message)
    socket.removeEventListener("close", close)
    socket.removeEventListener("error", close)
    release()
    controller.abort()
    if (socket.readyState <= 1) socket.close()
  }

  function live() {
    if (!signal.aborted && socket.readyState === 1 && current() === true) return true
    close()
    return false
  }

  socket.binaryType = "arraybuffer"
  socket.addEventListener("close", close)
  socket.addEventListener("error", close)
  socket.addEventListener("message", message)
  return { signal, live, close }
}

function offset(n) {
  if (!Number.isSafeInteger(n) || n < 0) throw new RangeError("Invalid terminal position")
  return n
}

// The Solid decoder projects a subset of the native socket envelope.
// The server supplies additional ownership and replay fields on the wire.
function replayWindow({ requestedOffset, availableOffset, endOffset, truncated }, cursor) {
  const start = Math.max(offset(requestedOffset), offset(availableOffset))
  if (start > offset(endOffset) || truncated !== (requestedOffset < availableOffset) ||
      (cursor !== undefined && requestedOffset !== cursor)) throw new Error()
  return Object.freeze({ requestedOffset, availableOffset, endOffset, truncated })
}

export function bind({ socket, codec, attachmentID, role, current, receive, limit, expected }) {
  const { decodePersistentPtyMessage, persistentPtyFrame } = codec
  if (typeof attachmentID !== "string" || !attachmentID.trim() ||
      !["observer", "controller"].includes(role) ||
      !Number.isSafeInteger(limit) || limit < 1 ||
      ![0, 1].includes(socket?.readyState) ||
      [current, receive, decodePersistentPtyMessage, persistentPtyFrame].some(fn => typeof fn !== "function")) {
    throw new TypeError("Invalid terminal binding")
  }
  let attached = false
  let replayed = false
  let control = false
  let framed = false
  let writing = false
  let revision = 0
  let generation, range, position
  const { ptyID, sessionID, cursor } = expected ?? {}
  if (expected !== undefined) {
    if (![ptyID, sessionID].every(v => typeof v === "string" && v.trim())) throw new TypeError("Invalid terminal identity")
    offset(cursor)
  }

  const { signal, live, close } = listen(socket, current, message, () => { control = false })

  function controlMessage(text) {
    if (text.length > limit || new TextEncoder().encode(text).byteLength > limit) throw new Error()
    const raw = JSON.parse(text)
    if (raw.type === "keepalive") return { type: "keepalive" }
    const decoded = decodePersistentPtyMessage(text)
    if (decoded._tag !== "Some") throw new Error()
    const event = { ...decoded.value }
    const first = event.type === "attached"
    if (raw.type !== event.type || (first ? attached : !attached)) throw new Error()
    if (["attached", "resized", "controller_changed"].includes(event.type)) {
      if (raw.generation !== undefined || generation !== undefined || expected !== undefined) {
        const next = offset(raw.generation)
        if (generation !== undefined && next < generation) throw new Error()
        event.generation = generation = next
      }
    }
    switch (event.type) {
      case "attached":
        dimensions(event.info.size)
        if (raw.attachmentID !== undefined && raw.attachmentID !== attachmentID) throw new Error()
        if (expected !== undefined && (raw.attachmentID !== attachmentID || raw.info.id !== ptyID ||
            raw.info.sessionID !== sessionID || !raw.replay)) throw new Error()
        if (raw.replay !== undefined) {
          range = replayWindow(raw.replay, cursor)
          event.replay = range
          position = Math.max(range.requestedOffset, range.availableOffset)
        }
        attached = true
        control = role === "controller" && event.role === role
        framed = event.inputProtocol === 1
        break
      case "controller_changed":
        control = role === "controller" && event.attachmentID === attachmentID
        break
      case "replay_complete":
        if (replayed) throw new Error()
        if (range) {
          if (position !== range.endOffset || raw.endOffset !== position) throw new Error()
          event.endOffset = position
        }
        replayed = true
        break
      case "resized":
        dimensions(event)
        break
      case "exited":
        if (range && (!replayed || offset(raw.finalOffset) !== position)) throw new Error()
        if (range) event.finalOffset = position
        close()
        break
    }
    return event
  }

  function message({ data }) {
    try {
      if (!live()) return
      if (typeof data === "string") {
        revision++
        receive(controlMessage(data))
      } else {
        if (!attached || !(data instanceof ArrayBuffer) || data.byteLength > limit) throw new Error()
        const output = { type: "output", bytes: new Uint8Array(data), replay: !replayed }
        if (range) {
          position = offset(position + data.byteLength)
          if (!replayed && position > range.endOffset) throw new Error()
          output.cursor = position
        }
        receive(output)
      }
    } catch {
      close()
    }
  }

  // Keep each write synchronous so reviewed data cannot be queued across
  // an ownership change. Resize alone uses a frame without a payload.
  function send(size, data, approve) {
    if (typeof approve !== "function" || writing || !control || !replayed || !framed || signal.aborted) return false
    if (data !== undefined && (!(data instanceof Uint8Array) || data.byteLength > limit)) return false
    writing = true
    try {
      const version = revision
      if (!live()) return false
      const grid = dimensions(size)
      const bytes = data === undefined ? undefined : new Uint8Array(data)
      const frame = persistentPtyFrame(grid, bytes)
      if (frame.byteLength > limit || !Number.isSafeInteger(socket.bufferedAmount) ||
          socket.bufferedAmount > limit - frame.byteLength) return false
      if (approve({ attachmentID, size: grid, data: bytes?.slice() }) !== true ||
          !live() || version !== revision || !control) return false
      socket.send(frame)
      return true
    } catch {
      close()
      return false
    } finally {
      writing = false
    }
  }

  return Object.freeze({ signal, send, close })
}

// Local PTYs use text, a single binary cursor marker and unframed text
// input. Positions count UTF-16 units. Byte limits apply before rendering.
export function bindLocal({ socket, cursor = 0, current, receive, limit }) {
  if (!Number.isSafeInteger(cursor) || cursor < -1 || !Number.isSafeInteger(limit) || limit < 1 ||
      ![0, 1].includes(socket?.readyState) || typeof current !== "function" || typeof receive !== "function") {
    throw new TypeError("Invalid local terminal binding")
  }
  const encoder = new TextEncoder()
  let history = "", retained = 0, position, writing = false
  const { signal, live, close } = listen(socket, current, message, () => { history = "" })
  function message({ data }) {
    try {
      if (!live()) return
      if (typeof data === "string") {
        if (data.length > limit) return close()
        const bytes = encoder.encode(data).length
        if (bytes > limit) return close()
        if (position === undefined) {
          if (cursor === -1 || bytes > limit - retained) return close()
          history += data
          retained += bytes
          return
        }
        position += data.length
        if (!Number.isSafeInteger(position)) return close()
        receive({ type: "output", text: data, cursor: position })
        return
      }
      if (position !== undefined || !(data instanceof ArrayBuffer) || data.byteLength > limit ||
          new Uint8Array(data)[0] !== 0) return close()
      const text = new TextDecoder("utf-8", { fatal: true }).decode(new Uint8Array(data, 1))
      position = JSON.parse(text).cursor
      if (!Number.isSafeInteger(position) || position < 0) return close()
      const missing = cursor === -1 ? 0 : position - history.length - cursor
      if (missing < 0) return close()
      const replay = { type: "replay", text: history, missing, cursor: position }
      history = ""
      receive(replay)
    } catch {
      close()
    }
  }
  function send(text, approve) {
    if (writing || position === undefined || signal.aborted || typeof approve !== "function" ||
        typeof text !== "string" || !text.length || text.length > limit) return false
    writing = true
    try {
      const bytes = encoder.encode(text)
      if (!live() || bytes.length > limit || new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes) !== text) return false
      const before = position
      if (approve({ text, cursor: before }) !== true || !live() || before !== position ||
          !Number.isSafeInteger(socket.bufferedAmount) || socket.bufferedAmount > limit - bytes.length) return false
      socket.send(text)
      return true
    } catch {
      close()
      return false
    } finally {
      writing = false
    }
  }
  return Object.freeze({ signal, send, close })
}
