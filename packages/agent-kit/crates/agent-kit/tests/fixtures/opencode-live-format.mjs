// Only the disposable text files from the native file tool scenario.
import { appendFileSync, readFileSync, writeFileSync } from "node:fs"
import { relative } from "node:path"

const [phase, path] = process.argv.slice(2)
const target = relative(process.cwd(), path)
if (phase !== process.env.ACME_PHASE || !["notes.txt", "nested/copy.txt", "result.txt"].includes(target)) {
  process.exit(2)
}
appendFileSync("attempts.log", phase + " " + target + "\n")
if (phase !== "format") process.exit(1)

// Flip the byte order mark. The caller should restore the original policy.
const source = readFileSync(path, "utf8")
const text = source.startsWith("\uFEFF") ? source.slice(1) : "\uFEFF" + source
writeFileSync(path, text + "formatted\n")
