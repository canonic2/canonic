// Use a fresh native service owned by this test. The child command
// reads literal input. No shell fragment comes from the socket.
import * as codec from "@opencode/client/solid"
import { bind } from "./port.mjs"

let stage = "input"
function check(value) {
  if (!value) throw Error()
}
async function until(ready, timeout = 4000) {
  const deadline = performance.now() + timeout
  do {
    if (await ready()) return
    await Bun.sleep(30)
  } while (performance.now() < deadline)
  throw Error()
}

async function exercise() {
  const { origin, directory, sessionID, authorization } = JSON.parse(await Bun.stdin.text())
  const base = new URL(origin)
  check(base.hostname === "127.0.0.1" && base.protocol === "http:" && base.port && base.origin === origin)
  check(directory === process.cwd() && /^ses[a-zA-Z0-9_-]+$/.test(sessionID))
  const terminal = "/session/" + sessionID + "/terminal"
  async function request(path, method = "GET", body) {
    const url = new URL("/api/experimental" + path, base)
    const headers = { authorization }
    if (path.endsWith("/connect-token")) headers["x-opencode-ticket"] = "1"
    if (body !== undefined) headers["content-type"] = "application/json"
    const response = await fetch(url, {
      method, headers, body: JSON.stringify(body), signal: AbortSignal.timeout(6000), redirect: "error"
    })
    check(response.ok)
    if (response.status !== 204) return (await response.json()).data
  }

  const initial = { cols: 80, rows: 24 }
  const size = { cols: 99, rows: 28 }
  const ports = []
  try {
    stage = "create"
    const info = await request(terminal, "POST", {
      title: "private", command: "/bin/sh", cwd: directory, env: {}, size: initial,
      args: ["-c", "echo ready\nread -r first\nprintf 'echo-%s\\n' \"$first\"\nread -r second\nexit 7"]
    })
    const ptyID = info.id
    check(info.sessionID === sessionID && typeof ptyID === "string" && /^pty[a-zA-Z0-9_-]+$/.test(ptyID))
    const key = "/persistent-pty/" + ptyID
    async function attach(attachmentID, role, cursor, takeover = false) {
      const api = { experimental: { persistentPty: {
        connectToken(input) {
          check(input.ptyID === ptyID && input["x-opencode-ticket"] === "1")
          return request(key + "/connect-token", "POST")
        }
      } } }
      const client = codec.createPersistentPtyClient(api, {
        url: origin,
        openSocket(address) {
          check(address.host === base.host && address.protocol === "ws:" && address.searchParams.has("ticket"))
          address.searchParams.set("role", role)
          return new WebSocket(address.href)
        }
      })
      const socket = await client.connect({ ptyID, cursor, attachmentID, takeover })
      const state = { text: "", cursor }
      const port = bind({
        codec, socket, attachmentID, role, limit: 2 * 1024 * 1024,
        expected: { cursor, ptyID, sessionID }, current: () => true,
        receive(event) {
          if (event.type === "output") {
            state.text += new TextDecoder().decode(event.bytes)
            state.cursor = event.cursor
          } else {
            state[event.type] = event
          }
        }
      })
      ports.push(port)
      await until(() => state.replay_complete)
      check(state.attached.role === role && !state.attached.replay.truncated)
      return { state, port }
    }

    stage = "attach"
    const one = await attach("first", "controller", 0)
    await until(() => one.state.text.includes("ready"))
    const seen = one.state.cursor
    const observer = await attach("reader", "observer", 0)
    check(!observer.port.send(size, undefined, () => true))
    stage = "resize"
    check(one.port.send(size, undefined, () => true))
    await until(() => one.state.resized?.cols === size.cols)
    check(one.state.resized.rows === size.rows && one.state.resized.checkpoint)
    stage = "write"
    const line = new TextEncoder().encode("first\r")
    check(one.port.send(size, line, () => true))
    await until(() => observer.state.text.includes("echo-first"))
    stage = "takeover"
    const two = await attach("second", "controller", seen, true)
    await until(() => one.state.controller_changed?.attachmentID === "second")
    check(!one.port.send(size, line, () => true))
    check(two.state.text.includes("echo-first") && !two.state.text.includes("ready"))
    const current = await request(terminal + "/read")
    check(current.ptyID === ptyID && current.screen.text.includes("echo-first"))
    stage = "checkpoint"
    const snapshot = await request(key + "/snapshot")
    check(snapshot.text.includes("echo-first") && snapshot.checkpoint && snapshot.info.size.cols === size.cols)
    for (const port of ports) port.close()
    stage = "replay"
    const last = await attach("reopen", "controller", 0, true)
    check(last.state.text.includes("echo-first"))
    stage = "keepalive"
    await until(() => last.state.keepalive, 27000)
    stage = "exit"
    check(last.port.send(size, new TextEncoder().encode("bye\r"), () => true))
    await until(() => last.state.exited)
    check(last.state.exited.exitCode === 7 && last.state.exited.finalOffset === last.state.cursor)
    check(last.port.signal.aborted)
    stage = "cleanup"
    await until(async () => (await request(terminal)).length === 0)
  } finally {
    for (const port of ports) port.close()
    await request("/persistent-pty/shutdown", "POST")
  }
}
try {
  await exercise()
  console.log("complete")
} catch {
  console.log(stage)
  process.exitCode = 1
}
