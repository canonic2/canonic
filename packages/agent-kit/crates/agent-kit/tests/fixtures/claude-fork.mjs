// Run only in the fixture's private profile. No query or login.
import assert from "node:assert/strict"
import { pathToFileURL } from "node:url"

const [entry, parent, mode] = process.argv.slice(2)
setTimeout(() => process.exit(124), 30_000).unref()
const { forkSession, getSessionMessages } = await import(pathToFileURL(entry).href)
const saved = await getSessionMessages(parent)
assert.deepEqual(saved.map(row => row.message.content), ["first", "second"])
if (mode === "fork") {
  const { sessionId } = await forkSession(parent, {
    upToMessageId: saved[0].uuid,
    title: "Acme side chat",
  })
  assert.notEqual(sessionId, parent)
  const child = await getSessionMessages(sessionId)
  assert.deepEqual(child.map(row => row.message.content), ["first"])
  process.stdout.write(sessionId)
} else {
  const child = await getSessionMessages(mode)
  assert.deepEqual(child.map(row => row.message.content), ["first"])
  assert.equal(child[0].session_id, mode)
  process.stdout.write(child[0].uuid)
}
