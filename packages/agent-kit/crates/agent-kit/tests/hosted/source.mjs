import { writeFileSync } from "node:fs"
import { definitionSource } from "./agent-kit.mjs"

const source = definitionSource({ root: import.meta.dirname, entry: "release.ts" })
writeFileSync("release.ts", `
  import { version } from "./version.ts"
  export default {
    name: "release", version,
    steps: [{ name: "build", kind: "code", arguments: { version } }],
  }
`)

const definitions = []
for (const version of ["1", "2"]) {
  writeFileSync("version.ts", `export const version: string = "${version}"`)
  const result = await source.rescan()
  if (result.state !== "loaded") throw new Error(result.state)
  definitions.push(result.value)
}
process.stdout.write(JSON.stringify(definitions))
