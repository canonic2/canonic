import assert from "node:assert/strict"
import { test } from "node:test"
import { DatabaseSync } from "node:sqlite"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { checkpoints } from "../../agent-kit-opencode/src/opencode/sdk/checkpoints.mjs"

const setup = {
  namespace: "host", build: "v1", maxBytes: 1024, maxBlobBytes: 8,
  CodeMode: { fromBytes(bytes) { return JSON.parse(new TextDecoder().decode(bytes)) } },
}
function database(t) {
  const dir = mkdtempSync(join(tmpdir(), "cells-"))
  const path = join(dir, "private.db")
  const opened = new Set()
  t.after(() => {
    for (const db of opened) db.close()
    rmSync(dir, { recursive: true })
  })
  return (changes = {}) => {
    const db = new DatabaseSync(path)
    opened.add(db)
    return {
      db, ...checkpoints(db, { ...setup, ...changes }),
      close() {
        db.close()
        opened.delete(db)
      },
    }
  }
}
function record(cell, storeKeys = [], kind = "idle", build = "v1") {
  const header = { build, session: { storeKeys, suspended: kind === "suspended" } }
  return { scope: cell.scope, revision: cell.revision, kind,
    bytes: new TextEncoder().encode(JSON.stringify({ header })) }
}
const saved = (cell, ticket) => ({ scope: cell.scope, revision: cell.revision, ticket })
const count = db => db.prepare("SELECT COUNT(*) AS n FROM ak_chunks").get().n

test("checkpoint tickets survive restart and have a single authenticated owner", t => {
  const connect = database(t)
  const first = connect()
  const a = first.session("a", "r")
  const bytes = Uint8Array.of(3, 4)
  const key = a.store.put(bytes)
  bytes[0] = 5
  const ticket = a.save(record(a, [key]))
  first.close()
  const second = connect()
  const input = saved(a, ticket)
  for (const rival of [
    second.session("b", "r"), second.session("a", "different"),
    connect({ namespace: "other" }).session("a", "r"),
    connect({ build: "v2" }).session("a", "r"),
    connect({ maxBytes: 2 }).session("a", "r"),
    connect({ maxBlobBytes: 1 }).session("a", "r"),
  ]) {
    assert.equal(rival.claim(saved(rival, ticket)), undefined)
    assert.throws(() => rival.store.get(key))
  }
  const owner = second.session("a", "r")
  assert.equal(owner.claim(input, AbortSignal.abort()), undefined)
  assert.equal(owner.claim({ ...input, ticket: "wrong" }), undefined)
  assert.deepEqual(owner.claim(input), record(a, [key]))
  assert.deepEqual([...owner.store.get(key)], [3, 4])
  const contender = connect().session("a", "r")
  assert.equal(contender.claim(input), undefined)
  assert.throws(() => contender.save(record(a)))
  assert.throws(() => contender.release())
  const replacement = owner.save(record(owner, [key]))
  assert.ok(contender.claim(saved(a, replacement)))
  assert.throws(() => owner.store.get(key))
  assert.throws(() => owner.save(record(owner)))
  assert.throws(() => owner.release())
  contender.release()
  assert.equal(count(second.db), 0)
})

test("checkpoint replacement rolls back missing chunks, oversize and unowned references", t => {
  const { db, session } = database(t)()
  const a = session("a", "r")
  const b = session("b", "r")
  const key = a.store.put(Uint8Array.of(1))
  const ticket = a.save(record(a, [key]))
  assert.throws(() => b.save(record(b, [key])))
  const next = a.store.put(new Uint8Array(8))
  assert.throws(() => a.store.put(Uint8Array.of(2)))
  assert.throws(() => a.save(record(a, [next, key])))
  assert.throws(() => a.save(record(a, [next, "missing"])))
  assert.throws(() => a.save({ ...record(a), kind: "suspended" }))
  assert.throws(() => a.save({ ...record(a), bytes: new Uint8Array(1025) }))
  assert.throws(() => a.save(record(a, [], "idle", "v2")))
  assert.equal(count(db), 1)
  const restored = session("a", "r")
  assert.ok(restored.claim(saved(a, ticket)))
  assert.equal(restored.store.get(key)[0], 1)
  db.prepare("UPDATE ak_chunks SET bytes = ?").run(Uint8Array.of(7))
  assert.throws(() => restored.store.get(key))
  restored.release()
})

test("release and replacement only collect chunks after the last reference goes away", t => {
  const connect = database(t)
  const { db, session } = connect()
  const a = session("a", "r")
  const b = session("b", "r")
  const key = a.store.put(Uint8Array.of(1))
  a.save(record(a, [key]))
  assert.equal(b.store.put(Uint8Array.of(1)), key)
  const ticket = b.save(record(b, [key], "suspended"))
  assert.equal(count(db), 1)
  a.save(record(a))
  assert.throws(() => a.store.get(key))
  a.release()
  const live = connect().session("b", "r")
  assert.equal(live.claim(saved(live, ticket)).kind, "suspended")
  assert.equal(live.store.get(key)[0], 1)
  live.release()
  assert.equal(count(db), 0)
  assert.throws(() => live.store.get(key))
})
