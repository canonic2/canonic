import assert from "node:assert/strict"
import { randomUUID } from "node:crypto"
import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { definitionSource } from "../../agent-kit-dispatch/src/dispatch/workflow/source.mjs"

function fixture(t, source, options = {}) {
  const root = mkdtempSync(join(tmpdir(), "acme-workflow-"))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  function write(file, text) {
    writeFileSync(join(root, file), text)
  }
  write("release.ts", source)
  return { root, write, ...definitionSource({ root, entry: "release.ts", ...options }) }
}

test("a rescan queued during top-level await sees the helper the first load missed", async t => {
  const id = randomUUID()
  const channel = new BroadcastChannel(id)
  t.after(() => channel.close())
  const ready = new Promise(resolve => { channel.onmessage = resolve })
  const { rescan, write } = fixture(t, `
    import { version } from "./value.ts"
    if (version === 1) {
      const channel = new BroadcastChannel("${id}")
      await new Promise(resolve => {
        channel.onmessage = resolve
        channel.postMessage("loaded")
      })
      channel.close()
    }
    export default { name: "release", version }
  `)
  write("value.ts", "export const version: number = 1")
  const first = rescan()
  await Promise.race([ready, first.then(result => assert.fail(result.state))])
  write("value.ts", "export const version: number = 2")
  const second = rescan()
  channel.postMessage("continue")
  assert.deepEqual(await first, { state: "loaded", value: { name: "release", version: 1 } })
  assert.deepEqual(await second, { state: "loaded", value: { name: "release", version: 2 } })
  write("other.ts", "throw 0")
  assert.deepEqual(await rescan(), { state: "unchanged" })
})

test("a missing import that succeeds on retry still triggers the next evaluation", async t => {
  const { rescan } = fixture(t, `
    import { writeFile } from "node:fs/promises"
    let version
    try {
      version = (await import("./late.ts")).default
    } catch (error) {
      if (error.code !== "ERR_MODULE_NOT_FOUND") throw error
      await writeFile(new URL("./late.ts", import.meta.url), "export default 2")
      version = (await import("./late.ts")).default - 1
    }
    export default version
  `, { builtins: ["node:fs/promises"] })
  assert.deepEqual(await rescan(), { state: "loaded", value: 1 })
  assert.deepEqual(await rescan(), { state: "loaded", value: 2 })
  assert.deepEqual(await rescan(), { state: "unchanged" })
})

test("first import failure, helper creation, deletion and a changed entry invalidate once each", async t => {
  const { root, write, rescan } = fixture(t, 'export { default } from "./version.ts"')
  assert.deepEqual(await rescan(), { state: "failed" })
  assert.deepEqual(await rescan(), { state: "unchanged" })
  write("version.ts", "\ufeffexport default 'release' as string")
  assert.deepEqual(await rescan(), { state: "loaded", value: "release" })
  assert.deepEqual(await rescan(), { state: "unchanged" })
  rmSync(join(root, "version.ts"))
  assert.deepEqual(await rescan(), { state: "failed" })
  write("release.ts", "export default null")
  assert.deepEqual(await rescan(), { state: "loaded", value: null })
  write("version.ts", "throw 0")
  assert.deepEqual(await rescan(), { state: "unchanged" })
  assert.deepEqual(await rescan({ force: true }), { state: "loaded", value: null })
})

test("cycles, query aliases and caught JSON errors keep stable observations", async t => {
  const { rescan, write } = fixture(t, `
    import { version } from "./value.mjs"
    import { version as copy } from "./value.mjs?copy"
    export const name = "release"
    let valid = false
    try { await import("./details.json"); valid = true } catch {}
    const details = await import("./details.json", { with: { type: "json" } })
    export default [version(), copy(), valid, details.default]
  `)
  write("value.mjs", 'import { name } from "./release.ts"; export const version = () => name')
  write("details.json", "1")
  assert.deepEqual(await rescan(), { state: "loaded", value: ["release", "release", false, 1] })
  assert.deepEqual(await rescan(), { state: "unchanged" })
  write("details.json", "2")
  assert.deepEqual(await rescan(), { state: "loaded", value: ["release", "release", false, 2] })
})

test("limits and import rules hold even when the workflow catches the error", async t => {
  const caught = name => `try { await import("${name}") } catch {}; export default true`
  const { root, write, rescan } = fixture(t, caught("./value.ts"), { maxBytes: 120 })
  write("value.ts", " ".repeat(120))
  assert.deepEqual(await rescan(), { state: "failed" })
  write("value.ts", "export default 1")
  const one = definitionSource({ root, entry: "release.ts", maxFiles: 1 })
  assert.deepEqual(await one.rescan(), { state: "failed" })
  assert.deepEqual(await rescan(), { state: "loaded", value: true })
  for (const denied of ["../outside.mjs", "node:fs", "acme", "https://example.com"]) {
    write("release.ts", caught(denied))
    assert.deepEqual(await rescan(), { state: "failed" })
  }
  assert.throws(() => definitionSource({ root, entry: "../outside.mjs" }), /Invalid workflow/)
  if (process.platform !== "win32") {
    symlinkSync("value.ts", join(root, "linked.ts"))
    write("release.ts", caught("./linked.ts"))
    assert.deepEqual(await rescan(), { state: "failed" })
  }
})

test("cancellation, timeout and private failures never publish a partial export", async t => {
  const { root, write, rescan } = fixture(t, "while (true) {}")
  const bounded = definitionSource({ root, entry: "release.ts", timeoutMs: 100 })
  assert.deepEqual(await bounded.rescan(), { state: "timeout" })
  const controller = new AbortController()
  const pending = rescan({ signal: controller.signal })
  await Promise.resolve()
  controller.abort()
  assert.deepEqual(await pending, { state: "cancelled" })
  write("release.ts", 'throw new Error("private value")')
  assert.deepEqual(await rescan(), { state: "failed" })
  write("release.ts", 'export const workflow = { version: "2", steps: [] }')
  assert.deepEqual(await rescan(), { state: "failed" })
  const named = definitionSource({ root, entry: "release.ts", exportName: "workflow" })
  assert.deepEqual(await named.rescan(), { state: "loaded", value: { version: "2", steps: [] } })
})
