// Provision only on the ephemeral macOS runner. Never launch these
// executables outside the offline SDK case. GitHub's release metadata
// supplies the SHA-256 of each compressed archive.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdirSync, writeFileSync } from "node:fs"
import { join } from "node:path"

const releases = [
  ["posit-dev/air", "0.7.1", 3318363, "c8e50844e5d3afa41af5bf0de8b3611646b307f82aafa6dac159298c1d8c3328"],
  ["posit-dev/air", "0.13.0", 3332989, "43a063302643c49c2e0eb98162a4a3e9388be1113252ff647e817378c251354f"],
  ["astral-sh/uv", "0.7.21", 16614333, "c73af7a4e0bcea9b5b593a0c7e5c025ee78d8be3f7cd60bfeadc8614a16c92ef"],
  ["astral-sh/uv", "0.14.0", 14761448, "9f29a3f22aff771cb5695eb5e3f77e359177e6d09ea0278b0aa3928ec6b63fb1"],
]

export async function formatters(root) {
  const directory = join(root, "probes")
  mkdirSync(directory, { mode: 0o700 })
  for (const [repo, version, length, checksum] of releases) {
    const name = repo.split("/")[1]
    const url = "https://github.com/" + repo + "/releases/download/" + version +
      "/" + name + "-aarch64-apple-darwin.tar.gz"
    const reply = await fetch(url, { signal: AbortSignal.timeout(60_000) })
    assert.equal(reply.status, 200)
    assert.equal(Number(reply.headers.get("content-length")), length)
    const input = Buffer.from(await reply.arrayBuffer())
    assert.equal(input.length, length)
    assert.equal(createHash("sha256").update(input).digest("hex"), checksum)
    // Stream one known member to a new private file. No paths or
    // permissions from the archive are applied to the filesystem.
    const list = execFileSync("/usr/bin/tar", ["-tzf", "-"], { input, encoding: "utf8" })
    const matches = list.split("\n").filter(file =>
      file === name || file === name + "-aarch64-apple-darwin/" + name)
    assert.equal(matches.length, 1)
    const bytes = execFileSync("/usr/bin/tar", ["-xOzf", "-", matches[0]], {
      input, maxBuffer: 96 * 1024 * 1024,
    })
    assert.ok(bytes.length > 0)
    writeFileSync(join(directory, name + "-" + version), bytes, { flag: "wx", mode: 0o700 })
  }
  return directory
}
