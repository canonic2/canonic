import { readFileSync } from "node:fs"

console.log(JSON.stringify({ args: process.argv.slice(2) }))
console.log(JSON.stringify({ received: readFileSync(0, "utf8") }))
if (process.env.FIXTURE_DIAGNOSTIC) {
  process.stderr.write("diagnostic")
  process.exitCode = 6
}
