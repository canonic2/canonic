import assert from "node:assert/strict"
import { randomUUID } from "node:crypto"
import { once } from "node:events"
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises"
import { createServer } from "node:http"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { Service } from "@opencode/client/service"

test("the published service client accepts the same private record and probes the selected local peer", { timeout: 15000 }, async t => {
  const root = await mkdtemp(join(tmpdir(), "service-record-"))
  t.after(() => rm(root, { recursive: true, force: true }))
  const file = join(root, "registration.json")
  const record = JSON.parse(await readFile(new URL("./registration.json", import.meta.url), "utf8"))
  record.pid = process.pid
  record.password = randomUUID()
  const auth = "Basic " + Buffer.from("opencode:" + record.password).toString("base64")
  const requests = []
  const peer = createServer((request, response) => {
    const valid = request.headers.authorization === auth
    requests.push([request.method, request.url, valid])
    if (!valid || request.method !== "GET" || request.url !== "/api/info") {
      response.writeHead(403).end()
      return
    }
    response.writeHead(200, { "content-type": "application/json" })
    response.end(JSON.stringify({
      version: record.version, pid: record.pid, urls: [record.url], paths: { tmp: root }
    }))
  })
  t.after(() => { peer.close(); peer.closeAllConnections() })
  peer.listen(0, "127.0.0.1")
  await once(peer, "listening")
  record.url = "http://127.0.0.1:" + peer.address().port
  await writeFile(file, JSON.stringify(record), { mode: 0o600, flag: "wx" })
  const endpoint = await Service.discover({ file, version: record.version })
  assert.deepEqual(requests, [["GET", "/api/info", true]])
  assert.ok(endpoint?.url === record.url)
  assert.ok(Service.headers(endpoint)?.authorization === auth)
  assert.equal(await Service.discover({ file, version: "other" }), undefined)
})
