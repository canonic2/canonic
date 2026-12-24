// One local upgrade, a protocol ping and a normal close. No browser,
// stream or destination is authorized.
import { StreamMux, StreamWire } from "@opencode/plugin-browser/experimental/stream"
import { binarySocket, browserStreams } from "./browser.mjs"

let stage = "input"
try {
  const { origin, path, directory, headers } = JSON.parse(await Bun.stdin.text())
  const url = new URL(origin)
  if (url.origin !== origin || url.protocol !== "http:" || url.hostname !== "127.0.0.1" ||
      !url.port || directory !== process.cwd() || path !== "/api/experimental/browser/tunnel") throw Error()
  url.protocol = "ws:"
  url.pathname = path
  url.searchParams.set("location[directory]", directory)
  if (headers.length !== 4 || !headers.every(([key, value]) =>
      ["session", "connection", "protocol", "ticket"].some(k => key === "x-opencode-browser-" + k) && value)) throw Error()
  stage = "upgrade"
  await new Promise((resolve, reject) => {
    const socket = new WebSocket(url.href, { headers: Object.fromEntries(headers), redirect: "error" })
    const deadline = setTimeout(() => { socket.terminate(); reject(Error()) }, 3500)
    socket.onopen = () => {
      stage = "heartbeat"
      const wire = binarySocket(socket)
      const client = browserStreams({ StreamMux }, wire, () => false, { heartbeatIntervalMs: 0 })
      const unsubscribe = wire.onMessage(bytes => {
        unsubscribe()
        if (StreamWire.decodeFrame(bytes).type !== StreamWire.FrameType.PONG || client.activeStreams()) {
          socket.terminate()
          reject(Error())
          return
        }
        stage = "close"
        socket.close(1000)
      })
      client.ping()
    }
    socket.onclose = event => {
      clearTimeout(deadline)
      if (event.code === 1000 && stage === "close") resolve()
      else reject(Error())
    }
    socket.onerror = () => { clearTimeout(deadline); reject(Error()) }
  })
  console.log("complete")
} catch {
  console.log(stage)
  process.exitCode = 1
}
