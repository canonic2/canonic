// Compare the published reader with Agent Kit over disposable memory
// snapshots. Keep large text and extracted bytes out of process output.
import { createHash } from "node:crypto"
import assert from "node:assert/strict"
import { mkdirSync, writeFileSync } from "node:fs"
import { basename, join } from "node:path"
import { make } from "@opencode/core/formatter/builtins"
import { modelTools } from "@opencode/core/tool/model-policy"
import { Effect } from "effect"
import { read } from "@opencode/core/tool/read-filesystem"

const digest = text => createHash("sha256").update(text).digest("base64")
function summary(value) {
  if (value.type === "directory") return { entries: value.entries, next: value.next ?? null }
  if (value.type !== "text") throw new Error("unexpected read type")
  const { content, lineCount, offset, next, oversized } = value
  return {
    offset, lineCount, hash: digest(content), next: next ?? null,
    large: oversized ? [oversized.line, oversized.bytes, digest(oversized.excerpt)] : null
  }
}

const { cases, visibility, projects } = JSON.parse(await Bun.stdin.text())
const results = []
for (const { page, blocks, directory } of cases) {
  const data = new TextEncoder().encode(blocks.map(([part, n]) => part.repeat(n)).join(""))
  const files = {
    read(_path, range) {
      if (directory) return Effect.fail({ _tag: "Environment.WrongKind", actual: "directory" })
      const bytes = range ? data.subarray(range.offset, range.offset + range.length) : data
      return Effect.succeed({ bytes, info: { size: data.length } })
    },
    list() {
      return Effect.succeed(directory.map(item => item.endsWith("/")
        ? { type: "directory", name: item.slice(0, -1) }
        : { type: "file", name: item }))
    }
  }
  const result = await Effect.runPromise(Effect.match(read(files, "/fixture", "sample", page), {
    onFailure: error => error._tag, onSuccess: summary
  }))
  results.push(result)
}
const offers = visibility.map(({ id, modelID, fullCodeMode }) => {
  const { hidden } = modelTools({ model: { id, modelID }, fullCodeMode, websearch: false })
  return ["read", "glob", "grep", "edit", "write", "patch"].filter(name => !hidden.has(name))
})
// Exercise real formatter selection. The directory contains only empty
// executable markers. All version probes use synthetic process results.
async function registry() {
  const bin = join(process.cwd(), "formatters")
  mkdirSync(bin)
  process.env.PATH = bin
  const entries = make({
    directory: process.cwd(), worktree: process.cwd(), bin,
    fs: {
      findUp: name => Effect.succeed([name]),
      readJson: () => Effect.succeed({
        devDependencies: { oxfmt: "1", prettier: "1" },
        require: { "laravel/pint": "1" },
      }),
      readFileString: () => Effect.succeed("[tool.ruff]"),
    },
    npm: { which: name => Effect.succeed(join(bin, basename(name))) },
    processes: {
      run: () => Effect.succeed({ exitCode: 0, stdout: Buffer.from("R language formatter") }),
    },
  })
  const rows = []
  for (const { name, environment, extensions, enabled } of entries) {
    if (!/^[a-z0-9-]+$/.test(name)) throw new Error("unexpected formatter")
    writeFileSync(join(bin, name), "", { flag: "wx", mode: 0o700 })
    const command = await Effect.runPromise(enabled)
    if (!command) throw new Error("unavailable synthetic formatter")
    const [program, ...args] = command
    const executable = program.startsWith(bin + "/") ? basename(program) : program
    rows.push({ name, extensions, environment: environment ?? {}, argv: [executable, ...args] })
  }
  return rows
}
// Reuse the registry's empty executables. No external command runs.
// Each index represents a particular file at its position in the walk.
async function discover(files) {
  const bin = join(process.cwd(), "formatters")
  let request
  const entries = make({
    directory: process.cwd(), worktree: process.cwd(), bin,
    fs: {
      findUp: name => Effect.succeed(files.flatMap(([key], i) => key === name ? [i] : [])),
      readJson: i => Effect.succeed(JSON.parse(files[i][1])),
      readFileString: i => Effect.succeed(files[i][1]),
    },
    npm: { which: name => Effect.sync(() => {
      request = name
      return join(bin, basename(name))
    }) },
    processes: { run: () => Effect.succeed({ exitCode: 1, stdout: Buffer.alloc(0) }) },
  })
  const selected = []
  for (const { name, enabled } of entries) {
    request = null
    if (await Effect.runPromise(enabled)) selected.push([name, request])
  }
  return selected
}

// Ask the installed resolver which command it wants to run. Dispatch
// only the approved help invocation to the selected offline binary.
async function checkProbe(bin, name, version) {
  const file = join(bin, name + "-" + version)
  const args = name === "air" ? ["--help"] : ["format", "--help"]
  const directory = process.cwd()
  const markers = join(directory, "formatters")
  let observation
  const entries = make({
    directory, worktree: directory, bin: markers,
    processes: { run: command => Effect.sync(() => {
      assert.equal(command.command, join(markers, name))
      assert.deepEqual(command.args, args)
      assert.equal(observation, undefined)
      const result = Bun.spawnSync([file, ...args], {
        cwd: directory, env: { ...process.env, UV_OFFLINE: "1" },
        stdin: "ignore", stdout: "pipe", stderr: "pipe", timeout: 5000,
      })
      assert.ok(!result.signalCode)
      const { exitCode, stdout } = result
      observation = { name, version, args, exitCode, first: stdout.toString("utf8").split("\n")[0] }
      return { exitCode, stdout }
    }) },
  })
  const entry = entries.find(item => item.name === name)
  const enabled = await Effect.runPromise(entry.enabled)
  assert.ok(observation)
  return { ...observation, enabled: !!enabled }
}

const formatters = await registry()
const selections = await Promise.all(projects.map(discover))
const probes = []
const bin = process.env.AGENT_KIT_LIVE_FORMATTERS
if (bin) {
  for (const [name, version] of [["air", "0.7.1"], ["air", "0.13.0"], ["uv", "0.7.21"], ["uv", "0.14.0"]]) {
    probes.push(await checkProbe(bin, name, version))
  }
}
console.log(JSON.stringify({ results, offers, formatters, projects: selections, probes }))
