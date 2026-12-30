// Synthetic formatter for the native file tool lifecycle.
import { readFileSync, writeFileSync } from "node:fs"
import { dirname } from "node:path"

const [mode, file] = process.argv.slice(2)
if (dirname(file) !== process.cwd() || process.env.ACME_MODE !== "format") process.exit(2)
if (mode === "reject") process.exit(1)
const input = readFileSync(file, "utf8")
writeFileSync(file, (mode === "mark" ? "\uFEFF" : "") + input.trim().toUpperCase() + "\n")
if (mode === "partial") process.exit(1)
