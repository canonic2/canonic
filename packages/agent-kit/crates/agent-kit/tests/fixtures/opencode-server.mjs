import assert from "node:assert/strict"
import { readFileSync, writeFileSync, unlinkSync } from "node:fs"
import { createServer } from "node:http"
import { randomUUID } from "node:crypto"

assert.deepEqual(process.argv.slice(2), ["serve", "--hostname", "127.0.0.1", "--port", "0"])
const credential = "Basic " + Buffer.from("opencode:" + process.env.OPENCODE_PASSWORD).toString("base64")
let issued, paired
const listener = createServer(async (request, response) => {
  const reply = (value, status = 200) => {
    response.writeHead(status, { "Content-Type": "application/json" })
    response.end(JSON.stringify(value))
  }
  if (request.method === "GET" && issued && request.url === "/auth/connect/" + issued) {
    assert.equal(request.headers.accept, "application/json")
    assert.ok(!request.headers.authorization && !request.headers.cookie)
    issued = undefined
    const token = randomUUID()
    paired = "Basic " + Buffer.from("opencode:" + token).toString("base64")
    return reply({ token })
  }
  const owner = request.headers.authorization === credential
  if (!owner && !(paired && request.headers.authorization === paired && request.url === "/api/info")) {
    return reply({}, 401)
  }
  if (request.method === "POST" && request.url === "/api/pair") {
    issued = randomUUID()
    return reply({ code: issued, expires_in: 300 })
  }
  if (request.url === "/api/info") {
    reply({ pid: process.pid, version: "fixture" })
    return
  }
  if (request.method === "POST" && request.url === "/api/session") {
    let body = ""
    request.setEncoding("utf8")
    for await (const chunk of request) body += chunk
    const session = { id: "ses_one", location: JSON.parse(body).location, projectID: "project" }
    writeFileSync("ses_one", JSON.stringify(session))
    reply({ data: session })
    return
  }
  assert.match(request.url, /^\/api\/session\/ses_(one|two)(\/(fork|agent))?$/)
  const id = request.url.split("/")[3]
  const record = JSON.parse(readFileSync(id, "utf8"))
  if (request.method === "DELETE") {
    unlinkSync(id)
    response.writeHead(204)
    response.end()
    return
  }
  if (request.url.endsWith("/agent")) {
    let body = ""
    for await (const chunk of request) body += chunk
    assert.deepEqual(JSON.parse(body), { agent: "plan" })
    writeFileSync(id, JSON.stringify({ ...record, agent: "plan" }))
    response.writeHead(204)
    response.end()
    return
  }
  if (request.url.endsWith("/fork")) {
    if (!record.agent) {
      reply({ _tag: "InvalidRequestError", kind: "empty_session", message: "empty" }, 400)
      return
    }
    const boundary = { type: "through", messageID: "msg_selection" }
    const fork = { ...record, id: "ses_two", fork: { sessionID: id, boundary } }
    writeFileSync(fork.id, JSON.stringify(fork))
    reply({ data: fork })
    return
  }
  reply({ data: record })
})
listener.listen(0, "127.0.0.1", () => {
  process.stderr.write("server listening on http://127.0.0.1:" + listener.address().port + "\n")
})
