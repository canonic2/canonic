// A disposable local PTY on a single authenticated loopback server.
// The shell reads two fixed lines as data and never evaluates input.
import { bindLocal } from "./port.mjs"

let stage = "input"
function check(ok) {
  if (!ok) throw Error()
}

async function until(ready) {
  const deadline = performance.now() + 5000
  do {
    if (await ready()) return
    await Bun.sleep(20)
  } while (performance.now() < deadline)
  throw Error()
}

async function exercise() {
  const { origin, directory, authorization } = JSON.parse(await Bun.stdin.text())
  const base = new URL(origin)
  check(base.hostname === "127.0.0.1" && base.protocol === "http:" && base.port && base.origin === origin)
  check(directory === process.cwd())
  function url(path) {
    const endpoint = new URL("/api/pty" + path, base)
    endpoint.searchParams.set("location[directory]", directory)
    return endpoint
  }
  async function request(path, method = "GET", body) {
    const headers = { authorization }
    if (path.endsWith("/connect-token")) headers["x-opencode-ticket"] = "1"
    if (body !== undefined) headers["content-type"] = "application/json"
    const response = await fetch(url(path), {
      method, headers, redirect: "error", signal: AbortSignal.timeout(4000), body: JSON.stringify(body)
    })
    check(response.ok)
    if (response.status === 204) return
    const reply = await response.json()
    check(reply.location.directory === directory)
    return reply.data
  }

  stage = "create"
  const command = [
    "printf 'start-🌒\\n'",
    "read -r first",
    "/bin/stty size",
    "printf 'observed-%s\\n' \"$first\"",
    "read -r second",
    "exit 7"
  ].join("\n")
  const pty = await request("", "POST", {
    command: "/bin/sh", args: ["-c", command], cwd: directory, env: {}, title: "private"
  })
  check(typeof pty.id === "string" && /^pty[a-zA-Z0-9_-]+$/.test(pty.id))
  const key = "/" + pty.id
  const ports = []
  async function attach(cursor) {
    const token = await request(key + "/connect-token", "POST")
    check(token.ticket && token.expires_in > 0)
    const address = url(key + "/connect")
    address.protocol = "ws:"
    address.searchParams.set("ticket", token.ticket)
    address.searchParams.set("cursor", String(cursor))
    const state = { text: "", replay: undefined, cursor }
    const port = bindLocal({
      socket: new WebSocket(address.href), limit: 131072, cursor,
      current: () => true,
      receive(event) {
        if (event.type === "replay") state.replay = event
        state.text += event.text
        state.cursor = event.cursor
      }
    })
    ports.push(port)
    await until(() => state.replay !== undefined)
    check(state.replay.missing === 0)
    return { port, state }
  }
  try {
    stage = "attach"
    const first = await attach(0)
    await until(() => first.state.text.includes("start-🌒"))
    check(first.state.cursor === first.state.text.length)
    stage = "resize"
    const updated = await request(key, "PUT", { size: { cols: 93, rows: 35 }, title: "resized" })
    check(updated.title === "resized")
    const cursor = first.state.cursor
    stage = "write"
    check(!first.port.send("denied\r", () => false))
    check(first.port.send("alpha\r", ({ text }) => text === "alpha\r"))
    await until(() => first.state.text.includes("observed-alpha"))
    check(first.state.text.includes("35 93"))
    first.port.close()
    stage = "replay"
    const again = await attach(cursor)
    check(again.state.replay.text.includes("observed-alpha") && !again.state.replay.text.includes("start-"))
    check(again.state.cursor === cursor + again.state.text.length)
    again.port.close()
    const tail = await attach(-1)
    check(tail.state.replay.text === "" && tail.state.cursor === again.state.cursor)
    stage = "exit"
    check(tail.port.send("bye\r", ({ text }) => text === "bye\r"))
    await until(() => tail.port.signal.aborted)
    await until(async () => {
      const info = await request(key)
      return info.status === "exited" && info.exitCode === 7
    })
  } finally {
    for (const port of ports) port.close()
    await request(key, "DELETE")
  }
  stage = "cleanup"
  check((await request("")).length === 0)
}

try {
  await exercise()
  console.log("complete")
} catch {
  console.log(stage)
  process.exitCode = 1
}
