// Standalone adapter for a host-owned, private SQLite connection.
// Use one namespace per trust domain and one session handle per interpreter.
import { createHash, randomUUID } from "node:crypto"

const tag = value => createHash("sha256").update(value).digest("hex")
const name = value => typeof value === "string" && value.isWellFormed() &&
  value.trim() !== "" && !value.includes("\0")
const size = value => Number.isSafeInteger(value) && value > 0
function requireState(condition) {
  if (!condition) throw new Error("Code Mode checkpoint unavailable")
}

function transaction(db, action) {
  db.exec("BEGIN IMMEDIATE")
  try {
    const result = action()
    db.exec("COMMIT")
    return result
  } catch (error) {
    db.exec("ROLLBACK")
    throw error
  }
}

export function checkpoints(db, { namespace, build, CodeMode, maxBytes, maxBlobBytes }) {
  requireState(name(namespace) && name(build) && typeof CodeMode?.fromBytes === "function" &&
    size(maxBytes) && size(maxBlobBytes))
  db.exec(`
    CREATE TABLE IF NOT EXISTS ak_cells (
      domain TEXT, scope TEXT, revision TEXT, build TEXT, kind TEXT,
      generation TEXT, ticket TEXT, snapshot BLOB, PRIMARY KEY(domain, scope)
    );
    CREATE TABLE IF NOT EXISTS ak_chunks (
      domain TEXT, hash TEXT, bytes BLOB, PRIMARY KEY(domain, hash)
    );
    CREATE TABLE IF NOT EXISTS ak_cell_chunks (
      domain TEXT, scope TEXT, hash TEXT, PRIMARY KEY(domain, scope, hash)
    );
    CREATE INDEX IF NOT EXISTS ak_chunks_by_hash ON ak_cell_chunks(domain, hash);
  `)
  const query = sql => db.prepare(sql)
  const find = query("SELECT generation FROM ak_cells WHERE domain = ? AND scope = ?")
  const refs = query("SELECT hash FROM ak_cell_chunks WHERE domain = ? AND scope = ?")
  const chunk = query("SELECT bytes FROM ak_chunks WHERE domain = ? AND hash = ?")
  const remember = query("INSERT OR IGNORE INTO ak_chunks(domain, hash, bytes) VALUES (?, ?, ?)")
  const link = query("INSERT OR IGNORE INTO ak_cell_chunks(domain, scope, hash) VALUES (?, ?, ?)")
  const unlink = query("DELETE FROM ak_cell_chunks WHERE domain = ? AND scope = ? AND hash = ?")
  const prune = query(`DELETE FROM ak_chunks WHERE domain = ? AND hash = ?
    AND NOT EXISTS (SELECT 1 FROM ak_cell_chunks WHERE domain = ? AND hash = ?)`)
  function discard(scope, keep) {
    for (const { hash } of refs.all(namespace, scope)) {
      if (keep?.has(hash)) continue
      unlink.run(namespace, scope, hash)
      prune.run(namespace, hash, namespace, hash)
    }
  }
  function remove(scope) {
    discard(scope)
    query("DELETE FROM ak_cells WHERE domain = ? AND scope = ?").run(namespace, scope)
  }

  function session(scope, revision) {
    requireState(name(scope) && name(revision))
    let generation
    let closed = false
    const pending = new Map()
    let staged = 0
    const read = query(`SELECT bytes FROM ak_cells AS c
      JOIN ak_cell_chunks AS r USING(domain, scope) JOIN ak_chunks USING(domain, hash)
      WHERE c.domain = ? AND c.scope = ? AND c.generation = ? AND r.hash = ? AND length(bytes) <= ?`)
    const store = {
      put(bytes) {
        requireState(!closed && bytes instanceof Uint8Array && bytes.length <= maxBlobBytes)
        const copy = new Uint8Array(bytes)
        const hash = tag(copy)
        if (!pending.has(hash)) {
          requireState(staged + copy.length <= maxBlobBytes)
          pending.set(hash, copy)
          staged += copy.length
        }
        return hash
      },
      get(hash) {
        requireState(!closed && name(hash))
        const bytes = pending.get(hash) ??
          (generation && read.get(namespace, scope, generation, hash, maxBlobBytes)?.bytes)
        requireState(bytes && tag(bytes) === hash)
        return new Uint8Array(bytes)
      },
    }

    function save(record) {
      requireState(!closed && record.scope === scope && record.revision === revision &&
        ["idle", "suspended"].includes(record.kind) &&
        record.bytes instanceof Uint8Array && record.bytes.length <= maxBytes)
      const bytes = new Uint8Array(record.bytes)
      const { header } = CodeMode.fromBytes(bytes)
      requireState(header.build === build && Array.isArray(header.session?.storeKeys) &&
        (header.session.suspended === true) === (record.kind === "suspended"))
      const keys = new Set(header.session.storeKeys)
      const next = randomUUID()
      const ticket = randomUUID()
      transaction(db, () => {
        requireState(find.get(namespace, scope)?.generation === generation)
        let total = 0
        for (const hash of keys) {
          const data = store.get(hash)
          total += data.length
          requireState(total <= maxBlobBytes)
          if (pending.has(hash)) {
            remember.run(namespace, hash, data)
            requireState(tag(chunk.get(namespace, hash).bytes) === hash)
          }
          link.run(namespace, scope, hash)
        }
        discard(scope, keys)
        query(`INSERT OR REPLACE INTO ak_cells
          (domain, scope, revision, build, kind, generation, ticket, snapshot)
          VALUES (?, ?, ?, ?, ?, ?, ?, ?)`)
          .run(namespace, scope, revision, build, record.kind, next, tag(ticket), bytes)
      })
      generation = next
      pending.clear()
      staged = 0
      return ticket
    }

    function claim(input, signal) {
      if (closed || generation || pending.size || signal?.aborted || input.scope !== scope ||
        input.revision !== revision || !name(input.ticket)) return
      const next = randomUUID()
      const result = transaction(db, () => {
        const row = query(`SELECT kind, snapshot FROM ak_cells AS c WHERE domain = ? AND scope = ?
          AND revision = ? AND build = ? AND ticket = ? AND length(snapshot) <= ?
          AND (SELECT total(length(bytes)) FROM ak_cell_chunks AS r JOIN ak_chunks USING(domain, hash)
            WHERE r.domain = c.domain AND r.scope = c.scope) <= ?`)
          .get(namespace, scope, revision, build, tag(input.ticket), maxBytes, maxBlobBytes)
        if (!row) return
        query("UPDATE ak_cells SET ticket = NULL, generation = ? WHERE domain = ? AND scope = ?")
          .run(next, namespace, scope)
        return { scope, revision, kind: row.kind, bytes: row.snapshot }
      })
      if (result) generation = next
      return result
    }

    function release() {
      requireState(!closed && generation)
      transaction(db, () => {
        requireState(find.get(namespace, scope)?.generation === generation)
        remove(scope)
      })
      closed = true
      pending.clear()
    }
    return Object.freeze({ scope, revision, maxBytes, store, save, claim, release })
  }

  return Object.freeze({ session })
}
