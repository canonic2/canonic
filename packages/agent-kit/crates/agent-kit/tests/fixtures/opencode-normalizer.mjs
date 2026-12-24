import { readFileSync } from "node:fs"

if (process.argv.length !== 3) process.exit(2)
const layer = JSON.parse(readFileSync(0, "utf8"))
if (layer.custom !== "private") process.exit(2)
process.stdout.write(JSON.stringify({
  type: "normalized", encoded: { snapshots: layer.snapshot }, diagnostics: [],
}))
if (process.argv[2] === "fail") process.exitCode = 1
