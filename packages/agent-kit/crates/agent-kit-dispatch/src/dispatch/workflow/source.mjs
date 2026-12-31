// One trusted workflow per worker. A fresh module cache belongs to each evaluation.
import { createHash } from "node:crypto"
import { closeSync, constants, fstatSync, lstatSync, openSync, readSync, realpathSync } from "node:fs"
import { registerHooks } from "node:module"
import { extname, isAbsolute, join, relative, resolve, sep } from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads"

const formats = new Map([
  [".ts", "module-typescript"], [".mts", "module-typescript"],
  [".js", "module"], [".mjs", "module"], [".json", "json"],
])

function requireValid(condition) {
  if (!condition) throw new Error("Invalid workflow source")
}

function local(root, path) {
  const name = relative(root, path)
  requireValid(name && !isAbsolute(name) && name !== ".." && !name.startsWith(".." + sep))
  return name
}

// Read a bounded regular file in a trusted tree. A missing dependency is a
// distinct observation, including when the workflow catches the import error.
function read(root, name, remaining) {
  let path = root
  let fd
  try {
    requireValid(lstatSync(root).isDirectory())
    for (const part of name.split(sep)) {
      path = join(path, part)
      const stat = lstatSync(path)
      requireValid(!stat.isSymbolicLink() && (stat.isDirectory() || stat.isFile()))
    }
    fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
    const stat = fstatSync(fd)
    const { size } = stat
    requireValid(stat.isFile() && size <= remaining)
    const source = Buffer.alloc(size)
    let offset = 0
    while (offset < size) {
      const count = readSync(fd, source, offset, size - offset)
      requireValid(count > 0)
      offset += count
    }
    requireValid(readSync(fd, Buffer.alloc(1)) === 0)
    return { source, digest: createHash("sha256").update(source).digest("hex") }
  } catch (error) {
    if (error.code === "ENOENT") return { digest: null }
    throw error
  } finally {
    if (fd !== undefined) closeSync(fd)
  }
}

function unchanged({ root, maxBytes }, previous) {
  let remaining = maxBytes
  for (const [name, digest] of previous) {
    const current = read(root, name, remaining)
    if (current.digest !== digest) return false
    remaining -= current.source?.length ?? 0
  }
  return true
}

async function evaluate({ root, entry, maxFiles, maxBytes, builtins, exportName }) {
  const observed = new Map()
  const sources = new Map()
  let invalid = false
  let changed = false
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (specifier.startsWith("node:") && builtins.includes(specifier)) return next(specifier)
      let name, url
      try {
        requireValid(/^(?:\.{1,2}\/|file:|\/)/.test(specifier))
        url = new URL(specifier, context.parentURL)
        requireValid(url.protocol === "file:" && !url.host)
        name = local(root, fileURLToPath(url))
        requireValid(formats.has(extname(name)))
        if (!sources.has(name)) {
          requireValid(observed.has(name) || observed.size < maxFiles)
          const { source, digest } = read(root, name, maxBytes)
          if (!observed.has(name)) observed.set(name, digest)
          else if (observed.get(name) !== digest) changed = true
          if (source) {
            maxBytes -= source.length
            sources.set(name, source)
          }
        }
      } catch (error) {
        invalid = true
        throw error
      }
      if (!sources.has(name)) {
        throw Object.assign(new Error("Missing workflow helper"), { code: "ERR_MODULE_NOT_FOUND" })
      }
      return { url: url.href, shortCircuit: true }
    },
    load(url, context, next) {
      if (url.startsWith("node:")) return next(url)
      const path = fileURLToPath(url)
      const source = sources.get(local(root, path))
      const format = formats.get(extname(path))
      const attributes = context.importAttributes ?? {}
      requireValid(source && (format === "json"
        ? attributes.type === "json" && Object.keys(attributes).length === 1
        : Object.keys(attributes).length === 0))
      return { format, source, shortCircuit: true }
    },
  })

  try {
    const module = await import(pathToFileURL(join(root, entry)).href)
    const value = module[exportName]
    requireValid(value !== undefined)
    return { state: "loaded", value, observed, changed, invalid }
  } catch {
    return { state: "failed", observed, changed, invalid }
  } finally {
    hooks.deregister()
  }
}

if (!isMainThread && workerData?.workflowSource === import.meta.url) {
  if (workerData.previous && unchanged(workerData, workerData.previous)) {
    parentPort.postMessage({ state: "unchanged" })
  } else {
    parentPort.postMessage(await evaluate(workerData))
  }
}

async function run(options, signal) {
  if (signal?.aborted) return { state: "cancelled" }
  const worker = new Worker(new URL(import.meta.url), {
    workerData: { ...options, workflowSource: import.meta.url },
    env: {}, execArgv: [], stdout: true, stderr: true,
  })
  worker.stdout.resume()
  worker.stderr.resume()
  const { promise, resolve: finish } = Promise.withResolvers()
  worker.once("message", finish)
  worker.once("error", () => finish({ state: "failed" }))
  worker.once("exit", () => finish({ state: "failed" }))
  const cancel = () => finish({ state: "cancelled" })
  const timeout = setTimeout(() => finish({ state: "timeout" }), options.timeoutMs)
  try {
    signal?.addEventListener("abort", cancel, { once: true })
    return await promise
  } finally {
    clearTimeout(timeout)
    signal?.removeEventListener("abort", cancel)
    await worker.terminate()
  }
}

// The host selects the entry, decides when to rescan, validates the export
// and controls the active deployment. Evaluation never updates a live run.
export function definitionSource({
  root, entry, maxFiles = 256, maxBytes = 4 * 1024 * 1024,
  timeoutMs = 10_000, builtins = [], exportName = "default",
}) {
  requireValid(isAbsolute(root) && entry && !isAbsolute(entry))
  requireValid([maxFiles, maxBytes, timeoutMs].every(n =>
    Number.isSafeInteger(n) && n > 0 && n <= 0x7fffffff))
  requireValid(Array.isArray(builtins) && typeof exportName === "string")
  try {
    root = realpathSync(root)
  } catch {
    throw new Error("Cannot open workflow directory")
  }
  entry = local(root, resolve(root, entry))
  const options = { root, entry, maxFiles, maxBytes, timeoutMs, builtins: [...builtins], exportName }
  let previous
  let pending = Promise.resolve()

  async function scan(request = {}) {
    try {
      const { signal, force } = request
      const result = await run({ ...options, previous: force ? undefined : previous }, signal)
      const { state, observed, invalid, changed, value } = result
      if (["unchanged", "cancelled", "timeout"].includes(state)) return { state }
      previous = invalid || changed ? undefined : observed
      if (state !== "loaded" || invalid) return { state: "failed" }
      return { state, value }
    } catch {
      return { state: "failed" }
    }
  }

  return {
    rescan(request) {
      const result = pending.then(() => scan(request))
      pending = result.then(() => {})
      return result
    },
  }
}
